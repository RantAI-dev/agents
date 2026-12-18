//! Lazy registration of chat message images and persistence of per-turn asset selections.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, FieldError};
use agents_worker::assets::ASSET_NORMALIZE_JOB_KIND;
use agents_worker::queue::enqueue_job_in_tx;
use serde_json::json;
use uuid::Uuid;

use super::dto::{AssetSelection, invalid_selection};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::ChatAttachmentDto;
use crate::routes_workspace::prism_turn::PrismEditTarget;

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
                    &mut tx,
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
    tx.commit().await.map_err(|_| super::dto::internal())?;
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

fn default_label(filename: &str) -> String {
    let base = filename.rsplit('/').next().unwrap_or(filename);
    let stem = base.rsplit_once('.').map_or(base, |(before, _)| before);
    let cleaned: String = stem
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    if cleaned.is_empty() {
        "Image".to_owned()
    } else {
        cleaned
    }
}

/// Registers one asset and binding per supported attached image on a committed user message,
/// then persists this turn's explicit selections as `turn_assets` rows. Runs inside the turn
/// transaction so a rolled-back message leaves no asset behind. Incognito turns never reach here.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per committed turn fact needed to write bindings and selections"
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
    base_handle_offset: u32,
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
        let source: Option<(String, String, i64, String, bool)> = sqlx::query_as(
            "SELECT sha256, mime_type, byte_size, filename, is_incognito \
             FROM chat_attachments \
             WHERE tenant_id = $1 AND id = $2 AND user_id = $3 \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(tenant)
        .bind(attachment.id)
        .bind(user)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        let Some((sha256, mime, byte_size, filename, is_incognito)) = source else {
            continue;
        };
        if is_incognito {
            continue;
        }
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO assets \
               (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                source_sha256, source_mime, source_byte_size, label, role, status) \
             VALUES ($1, $2, $3, 'chat', 'chat_attachment', $4, $5, $6, $7, $8, 'other', 'pending') \
             ON CONFLICT (tenant_id, source_kind, source_id, source_revision) DO NOTHING \
             RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(user)
        .bind(attachment.id)
        .bind(&sha256)
        .bind(&mime)
        .bind(byte_size)
        .bind(default_label(&filename))
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
        let asset_id = match inserted {
            Some(id) => id,
            None => {
                let existing: Option<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM assets \
                     WHERE tenant_id = $1 AND source_kind = 'chat_attachment' \
                       AND source_id = $2 AND source_revision = 1",
                )
                .bind(tenant)
                .bind(attachment.id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| super::dto::internal())?;
                let Some(id) = existing else {
                    continue;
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

    // Explicit selections get monotonic handles above any seeded base-version handles.
    let mut next_handle = base_handle_offset.saturating_add(1);
    for selection in selections {
        let asset_id = selection.asset_id;
        let use_kind = selection.use_kind.clone();
        type SelectionAssetRow = (
            Option<chrono::DateTime<chrono::Utc>>,
            String,
            String,
            i64,
            String,
        );
        let Some((revoked_at, status, source_sha256, revision, origin_kind)): Option<
            SelectionAssetRow,
        > = sqlx::query_as(
            "SELECT revoked_at, status, source_sha256, source_revision::bigint, origin_kind \
             FROM assets WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(asset_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if revoked_at.is_some() || status == "revoked" {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let handle = format!("asset:a{next_handle}");
        next_handle = next_handle.saturating_add(1);
        let audience = if origin_kind == "project" {
            "project"
        } else {
            "chat"
        };
        sqlx::query(
            "INSERT INTO turn_assets \
               (id, tenant_id, chat_id, run_id, actor_user_id, message_id, handle, asset_id, \
                asset_sha256, asset_revision, allowed_use, audience) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             ON CONFLICT (tenant_id, run_id, handle) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(chat_id)
        .bind(run_id)
        .bind(user)
        .bind(turn_message_id)
        .bind(&handle)
        .bind(asset_id)
        .bind(&source_sha256)
        .bind(i32::try_from(revision).unwrap_or(1))
        .bind(&use_kind)
        .bind(audience)
        .execute(tx.conn())
        .await
        .map_err(|_| super::dto::internal())?;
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
    }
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

/// Maximum numeric stem of any base-version pin for the edit target, so new handles never collide.
pub(crate) async fn base_handle_max(
    tx: &mut TenantTx<'_>,
    edit: Option<&PrismEditTarget>,
) -> Result<u32, ApiError> {
    let Some(edit) = edit else {
        return Ok(0);
    };
    let handles: Vec<String> = sqlx::query_scalar(
        "SELECT handle FROM prism_version_assets \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND handle LIKE 'asset:a%'",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(edit.prism_id)
    .bind(edit.chosen_version)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| super::dto::internal())?;
    Ok(handles
        .iter()
        .filter_map(|handle| handle.strip_prefix("asset:a"))
        .filter_map(|number| number.parse::<u32>().ok())
        .max()
        .unwrap_or(0))
}
