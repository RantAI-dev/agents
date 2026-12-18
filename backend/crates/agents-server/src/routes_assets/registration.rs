//! Lazy registration of chat message images and persistence of per-turn asset selections.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, FieldError};
use agents_worker::assets::ASSET_NORMALIZE_JOB_KIND;
use agents_worker::queue::enqueue_job_in_tx;
use serde_json::json;
use uuid::Uuid;

use super::dto::{AssetSelection, invalid_selection};
use super::turn::default_label;
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::ChatAttachmentDto;

const SUPPORTED_IMAGE_MIMES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

fn selection_use(use_kind: &str) -> bool {
    matches!(use_kind, "place" | "reference_only")
}

/// Validates `assetSelections` before a turn starts. Returns the deduplicated selections in
/// request order, or `400` with JSON pointers for malformed/conflicting entries.
pub(crate) async fn validate_chat_selections(
    state: &AppState,
    principal: &Principal,
    chat_id: Uuid,
    selections: Option<&[AssetSelection]>,
) -> Result<Vec<AssetSelection>, ApiError> {
    let Some(selections) = selections else {
        return Ok(Vec::new());
    };
    if selections.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = tenant_tx(state, principal).await?;
    let chat_row: Option<(bool, Option<Uuid>)> = sqlx::query_as(
        "SELECT is_incognito, project_id FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL \
           AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(chat_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| super::dto::internal())?;
    let Some((is_incognito, project_id)) = chat_row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let deduped = validate_chat_selections_in_tx(
        &mut tx,
        principal,
        chat_id,
        is_incognito,
        project_id,
        selections,
    )
    .await?;
    tx.commit().await.map_err(|_| super::dto::internal())?;
    Ok(deduped)
}

/// Same selection validation inside an already-open tenant transaction.
pub(crate) async fn validate_chat_selections_in_tx(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat_id: Uuid,
    is_incognito: bool,
    project_id: Option<Uuid>,
    selections: &[AssetSelection],
) -> Result<Vec<AssetSelection>, ApiError> {
    let Some(selections) = selections.first().map(|_| selections) else {
        return Ok(Vec::new());
    };
    if is_incognito {
        return Err(ApiError::invalid(vec![FieldError::new(
            "assetSelections",
            "invalid_value",
            "Assets cannot be selected in an Incognito chat.",
        )]));
    }
    let mut seen: Vec<(Uuid, String)> = Vec::new();
    for (index, selection) in selections.iter().enumerate() {
        if !selection_use(selection.use_kind.as_str()) {
            return Err(invalid_selection(
                index,
                "invalid_value",
                "Use must be `place` or `reference_only`.",
            ));
        }
        if let Some((_, existing_use)) = seen
            .iter()
            .find(|(asset_id, _)| *asset_id == selection.asset_id)
        {
            if existing_use != &selection.use_kind {
                return Err(invalid_selection(
                    index,
                    "conflict",
                    "This asset was already selected with a different use.",
                ));
            }
            continue;
        }
        let asset: Option<(String, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT status, revoked_at FROM assets WHERE tenant_id = $1 AND id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(selection.asset_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        let Some((status, revoked_at)) = asset else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if revoked_at.is_some() || status == "revoked" {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let visible_chat: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
               SELECT 1 FROM asset_bindings b \
               WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.revoked_at IS NULL \
                 AND b.scope_kind = 'chat_message' AND b.chat_id = $3)",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(selection.asset_id)
        .bind(chat_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        let visible_project = if let Some(project_id) = project_id {
            let has_project_binding: bool = sqlx::query_scalar(
                "SELECT EXISTS( \
                   SELECT 1 FROM asset_bindings b \
                   WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.revoked_at IS NULL \
                     AND b.scope_kind = 'project' AND b.project_id = $3)",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(selection.asset_id)
            .bind(project_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| super::dto::internal())?;
            has_project_binding
                && crate::routes_workspace::project_access::evaluate_project_access(
                    tx,
                    principal.user_id,
                    project_id,
                )
                .await?
                .is_some_and(|access| access.can_view)
        } else {
            false
        };
        if !visible_chat && !visible_project {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if status == "failed" {
            return Err(ApiError::new(ErrorCode::UnsupportedMediaType)
                .message("This asset could not be verified for placement."));
        }
        if status != "ready" {
            return Err(
                ApiError::new(ErrorCode::Conflict).message("This asset is still being processed.")
            );
        }
        seen.push((selection.asset_id, selection.use_kind.clone()));
    }
    let mut deduped: Vec<AssetSelection> = Vec::with_capacity(seen.len());
    for selection in selections {
        if deduped
            .iter()
            .any(|existing| existing.asset_id == selection.asset_id)
        {
            continue;
        }
        deduped.push(selection.clone());
    }
    Ok(deduped)
}

/// Registers one binding per supported attached image on a committed user message and persists
/// this turn's explicit-selection bindings. Handles were prepared before the model ran; this
/// links those rows to the committed message so manual saves and version pins find them.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per committed turn fact needed to write bindings and link handles"
)]
pub(crate) async fn register_turn_assets(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat_id: Uuid,
    run_id: Uuid,
    user_message_id: Uuid,
    turn_message_id: Uuid,
    attachments: &[ChatAttachmentDto],
    selections: &[AssetSelection],
) -> Result<(), ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let user = principal.user_id.as_uuid();

    // Attachment-bound assets are discovered from the exact committed message relationship.
    for attachment in attachments {
        if attachment.kind != "image"
            || !SUPPORTED_IMAGE_MIMES.contains(&attachment.mime_type.as_str())
        {
            continue;
        }
        let Some(asset_id) =
            super::turn::ensure_chat_attachment_asset(tx, principal, attachment.id).await?
        else {
            continue;
        };
        sqlx::query(
            "INSERT INTO asset_bindings \
               (id, tenant_id, asset_id, scope_kind, chat_id, message_id, allowed_use, \
                created_by_user_id) \
             VALUES ($1, $2, $3, 'chat_message', $4, $5, 'place', $6) \
             ON CONFLICT (tenant_id, asset_id, message_id) \
               WHERE scope_kind = 'chat_message' AND revoked_at IS NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(asset_id)
        .bind(chat_id)
        .bind(user_message_id)
        .bind(user)
        .execute(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
    }

    for selection in selections {
        let asset_id = selection.asset_id;
        let use_kind = selection.use_kind.clone();
        // An explicit user choice becomes the chat-scoped binding choice for this asset.
        sqlx::query(
            "UPDATE asset_bindings SET allowed_use = $3, updated_at = now() \
             WHERE tenant_id = $1 AND asset_id = $2 AND scope_kind = 'chat_message' \
               AND chat_id = $4 AND revoked_at IS NULL",
        )
        .bind(tenant)
        .bind(asset_id)
        .bind(&use_kind)
        .bind(chat_id)
        .execute(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        sqlx::query(
            "INSERT INTO asset_bindings \
               (id, tenant_id, asset_id, scope_kind, chat_id, message_id, allowed_use, \
                created_by_user_id) \
             VALUES ($1, $2, $3, 'chat_message', $4, $5, $6, $7) \
             ON CONFLICT (tenant_id, asset_id, message_id) \
               WHERE scope_kind = 'chat_message' AND revoked_at IS NULL \
             DO UPDATE SET allowed_use = EXCLUDED.allowed_use, updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(asset_id)
        .bind(chat_id)
        .bind(user_message_id)
        .bind(&use_kind)
        .bind(user)
        .execute(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        sqlx::query(
            "UPDATE turn_assets SET allowed_use = $4, updated_at = now() \
             WHERE tenant_id = $1 AND run_id = $2 AND asset_id = $3 \
               AND actor_user_id = $5",
        )
        .bind(tenant)
        .bind(run_id)
        .bind(asset_id)
        .bind(&use_kind)
        .bind(user)
        .execute(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
    }
    sqlx::query(
        "UPDATE turn_assets SET message_id = $4, updated_at = now() \
         WHERE tenant_id = $1 AND run_id = $2 AND actor_user_id = $3 \
           AND message_id IS NULL",
    )
    .bind(tenant)
    .bind(run_id)
    .bind(user)
    .bind(turn_message_id)
    .execute(tx.conn())
    .await
    .map_err(|_| super::dto::internal())?;
    Ok(())
}

/// Registers one project-scoped asset and binding for an uploaded project image, enqueueing its
/// normalization job only when this creates a new asset row.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per immutable source fact needed to write the asset, binding and job"
)]
pub(crate) async fn register_project_file_asset(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    project_id: Uuid,
    file_id: Uuid,
    sha256: &str,
    mime: &str,
    byte_size: i64,
    filename: &str,
    uploaded_by: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO assets \
           (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
            source_sha256, source_mime, source_byte_size, label, role, status) \
         VALUES ($1, $2, $3, 'project', 'project_file', $4, $5, $6, $7, $8, 'other', 'pending') \
         ON CONFLICT (tenant_id, source_kind, source_id, source_revision) DO NOTHING \
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(uploaded_by)
    .bind(file_id)
    .bind(sha256)
    .bind(mime)
    .bind(byte_size)
    .bind(default_label(filename))
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| super::dto::internal())?;
    let asset_id = match inserted {
        Some(id) => id,
        None => {
            let existing: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM assets \
                 WHERE tenant_id = $1 AND source_kind = 'project_file' \
                   AND source_id = $2 AND source_revision = 1",
            )
            .bind(tenant)
            .bind(file_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| super::dto::internal())?;
            let Some(id) = existing else {
                return Ok(None);
            };
            id
        }
    };
    if inserted.is_some() {
        enqueue_job_in_tx(
            tx,
            principal.tenant_id,
            principal.user_id,
            ASSET_NORMALIZE_JOB_KIND,
            json!({ "assetId": asset_id }),
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    }
    sqlx::query(
        "INSERT INTO asset_bindings \
           (id, tenant_id, asset_id, scope_kind, project_id, allowed_use, created_by_user_id) \
         VALUES ($1, $2, $3, 'project', $4, 'place', $5) \
         ON CONFLICT (tenant_id, asset_id, project_id) \
           WHERE scope_kind = 'project' AND revoked_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(asset_id)
    .bind(project_id)
    .bind(uploaded_by)
    .execute(tx.conn())
    .await
    .map_err(|_| super::dto::internal())?;
    Ok(inserted)
}

const LAZY_PROJECT_IMAGE_BATCH: i64 = 32;

/// Registers a bounded batch of legacy project images for one project only. Called when a project
/// viewer opens the asset inventory; older rows are never reclassified by a tenant-wide scan.
///
/// # Errors
/// Returns `404` when the caller cannot view the project or `500` on database failures.
pub(crate) async fn lazily_register_project_images(
    state: &AppState,
    principal: &Principal,
    project_id: Uuid,
) -> Result<(), ApiError> {
    type CandidateRow = (Uuid, String, String, Uuid);
    let candidates = {
        let mut tx = tenant_tx(state, principal).await?;
        crate::routes_workspace::project_access::require_project_access(
            &mut tx,
            principal.user_id,
            project_id,
            agents_db::rbac::AccessLevel::View,
        )
        .await?;
        let rows: Vec<CandidateRow> = sqlx::query_as(
            "SELECT pf.id, pf.filename, pf.object_key, \
                    COALESCE(pf.uploaded_by_user_id, p.owner_user_id) \
             FROM project_files pf \
             JOIN projects p ON p.tenant_id = pf.tenant_id AND p.id = pf.project_id \
             WHERE pf.tenant_id = $1 AND pf.project_id = $2 AND p.deleted_at IS NULL \
               AND pf.content_type IN ('image/png', 'image/jpeg', 'image/webp') \
               AND NOT EXISTS ( \
                 SELECT 1 FROM assets a \
                 WHERE a.tenant_id = pf.tenant_id AND a.source_kind = 'project_file' \
                   AND a.source_id = pf.id AND a.source_revision = 1) \
             ORDER BY pf.created_at ASC, pf.id ASC LIMIT $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(project_id)
        .bind(LAZY_PROJECT_IMAGE_BATCH)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        tx.commit().await.map_err(|_| super::dto::internal())?;
        rows
    };
    if candidates.is_empty() {
        return Ok(());
    }
    let mut registered = Vec::new();
    for (file_id, filename, object_key, uploaded_by) in candidates {
        let Ok(bytes) = state.storage.get(&object_key).await else {
            continue;
        };
        let Ok(header) = agents_motion::image_normalize::inspect_image(&bytes) else {
            continue;
        };
        let Ok(byte_size) = i64::try_from(bytes.len()) else {
            continue;
        };
        registered.push((
            file_id,
            filename,
            header.format.mime().to_owned(),
            byte_size,
            agents_storage::sha256_hex(&bytes),
            uploaded_by,
        ));
    }
    if registered.is_empty() {
        return Ok(());
    }
    let mut tx = tenant_tx(state, principal).await?;
    crate::routes_workspace::project_access::require_project_access(
        &mut tx,
        principal.user_id,
        project_id,
        agents_db::rbac::AccessLevel::View,
    )
    .await?;
    for (file_id, filename, mime, byte_size, sha256, uploaded_by) in registered {
        register_project_file_asset(
            &mut tx,
            principal,
            project_id,
            file_id,
            &sha256,
            &mime,
            byte_size,
            &filename,
            uploaded_by,
        )
        .await?;
    }
    tx.commit().await.map_err(|_| super::dto::internal())?;
    Ok(())
}
