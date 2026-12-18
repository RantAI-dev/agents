//! Studio can return to the viewer's own conversation. A grant never shares chat history.

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode};
use sqlx::types::Json;
use uuid::Uuid;

use crate::routes_workspace::common::internal;
use crate::routes_workspace::run_store;

pub(super) async fn linked_chat(
    tx: &mut TenantTx<'_>,
    viewer: Uuid,
    prism: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT s.id FROM chat_sessions s
         JOIN (
            SELECT tenant_id, chat_id FROM chat_prism_bindings WHERE prism_id = $2
            UNION ALL
            SELECT tenant_id, chat_id FROM chat_prism_occurrences WHERE prism_id = $2
            UNION ALL
            SELECT tenant_id, chat_id FROM prism_motion_storyboards WHERE created_prism_id = $2
            UNION ALL
            SELECT p.tenant_id, m.session_id FROM prism_motion_proposals p
            JOIN chat_messages m ON m.tenant_id = p.tenant_id AND m.id = p.id
            WHERE p.prism_id = $2 AND p.owner_user_id = $1 AND m.role = 'tool' AND m.status = 'active'
         ) links ON links.tenant_id = s.tenant_id AND links.chat_id = s.id
         WHERE s.user_id = $1 AND s.deleted_at IS NULL AND NOT s.is_incognito
           AND (s.expires_at IS NULL OR s.expires_at > now())
         ORDER BY s.updated_at DESC, s.id DESC LIMIT 1",
    )
    .bind(viewer)
    .bind(prism)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

// Lock in the same order as a normal turn, before touching the Prism.
pub(super) async fn lock_chat(
    tx: &mut TenantTx<'_>,
    user: Uuid,
    chat: Uuid,
) -> Result<(), ApiError> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM chat_sessions WHERE id = $1 AND user_id = $2
         AND deleted_at IS NULL AND NOT is_incognito AND (expires_at IS NULL OR expires_at > now())
         FOR UPDATE",
    )
    .bind(chat)
    .bind(user)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?
    .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    Ok(())
}

// The tool message shares the proposal's UUID. Neither note bodies nor the private instruction
// belong in replay, memory, or a general-purpose chat model's input.
pub(super) async fn record_preview(
    tx: &mut TenantTx<'_>,
    chat: Uuid,
    proposal: Uuid,
    version: i32,
    count: usize,
) -> Result<(), ApiError> {
    if run_store::active(tx, chat).await?.is_some() {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    let noun = if count == 1 { "note" } else { "notes" };
    let text = format!("Preview edits from {count} selected {noun} on v{version}.");
    sqlx::query(
        "WITH target AS (
            UPDATE chat_sessions SET updated_at = now() WHERE id = $1 RETURNING id, tenant_id
         )
         INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, exclude_from_memory)
         SELECT $2, tenant_id, id,
           (SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1),
           'tool', $3, true FROM target",
    )
    .bind(chat)
    .bind(proposal)
    .bind(Json(text))
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}
