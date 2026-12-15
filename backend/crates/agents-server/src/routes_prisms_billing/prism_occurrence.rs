//! Durable `chat_prism_occurrences` writes for answer artifacts: replay rows, recorded conflicts,
//! and the deliberate overwrite that turns a conflict row into a saved one.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode};
use agents_mcp::jcs::sha256_hex;
use agents_sandbox::artifact_tags::ParsedArtifact;
use uuid::Uuid;

use super::prism_save::{SaveOutcome, SavedArtifact};

fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

/// Records which Prism version an answer artifact saved, or turns a recorded conflict row into
/// the saved occurrence after a deliberate overwrite.
pub(super) async fn write_occurrence(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    message_id: Uuid,
    ordinal: i32,
    overwrite_conflict: bool,
    saved: SavedArtifact,
) -> Result<SaveOutcome, ApiError> {
    if overwrite_conflict {
        let updated = sqlx::query(
            "UPDATE chat_prism_occurrences SET slug = $5, prism_id = $6, version = $7, \
                content_sha256 = $8, outcome = 'saved', base_version = $9, \
                actor_user_id = $10, repair_status = NULL, repair_claimed_at = NULL, \
                repaired_from_version = NULL \
             WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4 \
               AND outcome = 'conflict'",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat)
        .bind(message_id.to_string())
        .bind(ordinal)
        .bind(&saved.binding_key)
        .bind(saved.prism_id)
        .bind(saved.version)
        .bind(&saved.sha256)
        .bind(saved.base_version)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if updated.rows_affected() != 1 {
            return Err(internal());
        }
        return Ok(SaveOutcome::Saved(saved));
    }
    insert_occurrence(tx, principal, chat, message_id, ordinal, saved).await
}

async fn insert_occurrence(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    message_id: Uuid,
    ordinal: i32,
    saved: SavedArtifact,
) -> Result<SaveOutcome, ApiError> {
    let inserted = sqlx::query(
        "INSERT INTO chat_prism_occurrences \
           (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
            outcome, base_version, actor_user_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'saved', $9, $10) \
         ON CONFLICT (tenant_id, chat_id, message_id, ordinal) DO NOTHING",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(chat)
    .bind(message_id.to_string())
    .bind(ordinal)
    .bind(&saved.binding_key)
    .bind(saved.prism_id)
    .bind(saved.version)
    .bind(&saved.sha256)
    .bind(saved.base_version)
    .bind(principal.user_id.as_uuid())
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    if inserted.rows_affected() == 0 {
        // Someone committed this occurrence between the replay check and here (the advisory
        // lock makes that a same-transaction race only): theirs is the stored answer.
        let stored: Option<(Uuid, i32, String, String, Option<i32>)> = sqlx::query_as(
            "SELECT prism_id, version, slug, content_sha256, base_version \
             FROM chat_prism_occurrences \
             WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat)
        .bind(message_id.to_string())
        .bind(ordinal)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some((prism_id, version, slug, stored_sha, base_version)) = stored {
            return Ok(SaveOutcome::Saved(SavedArtifact {
                binding_key: slug,
                prism_id,
                version,
                latest_version: version,
                kind: saved.kind.clone(),
                sha256: stored_sha,
                ordinal,
                base_version,
                created_new: false,
            }));
        }
        return Err(internal());
    }
    Ok(SaveOutcome::Saved(saved))
}

/// Records a conflict the turn's save lost to, so the browser's later save cannot silently
/// overwrite the newer version. An existing row is kept (a replay already decided this occurrence).
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per stored occurrence column"
)]
pub(crate) async fn record_conflict(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    message_id: Uuid,
    artifact: &ParsedArtifact,
    binding_key: &str,
    prism_id: Uuid,
    latest_version: i32,
    base_version: Option<i32>,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO chat_prism_occurrences \
           (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
            outcome, base_version, actor_user_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'conflict', $9, $10) \
         ON CONFLICT (tenant_id, chat_id, message_id, ordinal) DO NOTHING",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(chat)
    .bind(message_id.to_string())
    .bind(artifact.ordinal)
    .bind(binding_key)
    .bind(prism_id)
    .bind(latest_version)
    .bind(sha256_hex(&artifact.body))
    .bind(base_version)
    .bind(principal.user_id.as_uuid())
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}
