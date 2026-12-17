//! Shared export admission access checks: audio grants, requester reservation and regeneration
//! ownership transfer (re-audit N02/N07).

use agents_kernel::{ApiError, ErrorCode, UserId};
use agents_worker::motion::{
    FrozenExportAudio, MotionFileError, MotionFileUse, authorize_file_for_actor,
    verify_export_audio_grant,
};
use sqlx::PgConnection;
use uuid::Uuid;

use super::motion_exports::ExportRow;
use crate::routes_workspace::common::internal;

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

const ACTIVE_TENANT_EXPORTS: i64 = 2;
const ACTIVE_EDITOR_EXPORTS: i64 = 1;
const QUOTA_RETRY_AFTER_SECS: u64 = 30;

pub(super) fn declared_hex(raw: &str) -> Option<String> {
    let body = raw.strip_prefix("sha256:").unwrap_or(raw);
    (body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| body.to_ascii_lowercase())
}

pub(super) struct ResolvedAudio {
    pub(super) config: String,
    pub(super) object_key: String,
    pub(super) mime: String,
    pub(super) byte_size: i64,
    pub(super) sha256: Option<String>,
    pub(super) file_id: Uuid,
    pub(super) source_kind: String,
    pub(super) authorized_user_id: UserId,
}

fn file_error(err: MotionFileError) -> ApiError {
    match err {
        MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
        MotionFileError::Internal => internal(),
    }
}

pub(super) async fn resolve_audio(
    conn: &mut PgConnection,
    tenant: Uuid,
    requester: UserId,
    file_id: Uuid,
) -> Result<ResolvedAudio, ApiError> {
    let file = authorize_file_for_actor(
        conn,
        tenant,
        requester.as_uuid(),
        file_id,
        MotionFileUse::Audio,
    )
    .await
    .map_err(file_error)?;
    if file.byte_size <= 0 {
        return Err(invalid());
    }
    let hex = file.stored_sha256.as_deref().and_then(declared_hex);
    let config = hex.as_ref().map_or_else(
        || format!("object:{}:{}", file.object_key, file.byte_size),
        |hash| format!("sha256:{hash}"),
    );
    Ok(ResolvedAudio {
        config,
        object_key: file.object_key,
        mime: file.mime,
        byte_size: file.byte_size,
        sha256: hex,
        file_id,
        source_kind: file.source_kind.to_owned(),
        authorized_user_id: requester,
    })
}

pub(super) async fn verify_frozen_audio_row(
    conn: &mut PgConnection,
    tenant: Uuid,
    row: &ExportRow,
) -> Result<(), MotionFileError> {
    if row.audio_config == "none" {
        return Ok(());
    }
    let (
        Some(file_id),
        Some(source_kind),
        Some(authorized_user_id),
        Some(object_key),
        Some(mime),
        Some(byte_size),
    ) = (
        row.audio_file_id,
        row.audio_source_kind.as_deref(),
        row.audio_authorized_user_id,
        row.audio_object_key.as_deref(),
        row.audio_mime.as_deref(),
        row.audio_byte_size,
    )
    else {
        return Err(MotionFileError::NotFound);
    };
    let frozen = FrozenExportAudio {
        file_id,
        source_kind,
        authorized_user_id,
        config: &row.audio_config,
        object_key,
        mime,
        byte_size,
        sha256: row.audio_sha256.as_deref(),
    };
    verify_export_audio_grant(conn, tenant, &frozen).await
}

/// Requeues a succeeded job for a new requester under the already-held row lock and quota
/// reservation. Ownership, request id and verified audio authorization move together with the
/// queued regeneration so stale cancellation, edit or audio rights cannot govern it.
///
/// # Errors
/// Returns not found when the row is no longer succeeded; internal for database failures.
#[allow(
    clippy::too_many_arguments,
    reason = "one parameter per immutable export field reassigned atomically on regeneration"
)]
pub(super) async fn requeue_export_for_requester(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    export_id: Uuid,
    requester: UserId,
    req_id: &str,
    audio: Option<&ResolvedAudio>,
) -> Result<(), ApiError> {
    let updated = sqlx::query(
        "UPDATE prism_motion_exports \
         SET requester_user_id = $4, request_id = $5, \
             audio_object_key = $6, audio_mime = $7, audio_byte_size = $8, audio_sha256 = $9, \
             audio_file_id = $10, audio_source_kind = $11, audio_authorized_user_id = $12, \
             status = 'queued', stage = NULL, cancel_requested = false, attempts = 0, \
             completed_frames = 0, lease_token = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
             run_after = now(), error_code = NULL, error_reason = NULL, verification_json = NULL, \
             output_object_key = NULL, output_sha256 = NULL, output_bytes = NULL, \
             output_duration_ms = NULL, expires_at = NULL, output_expired_at = now(), \
             completed_at = NULL, cache_generation = cache_generation + 1, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND status = 'succeeded'",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(export_id)
    .bind(requester.as_uuid())
    .bind(req_id)
    .bind(audio.map(|value| value.object_key.as_str()))
    .bind(audio.map(|value| value.mime.as_str()))
    .bind(audio.map(|value| value.byte_size))
    .bind(audio.and_then(|value| value.sha256.as_deref()))
    .bind(audio.map(|value| value.file_id))
    .bind(audio.map(|value| value.source_kind.as_str()))
    .bind(audio.map(|value| value.authorized_user_id.as_uuid()))
    .execute(conn)
    .await
    .map_err(|_| internal())?;
    if updated.rows_affected() != 1 {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    Ok(())
}

pub(super) async fn reserve_export_quota(
    conn: &mut PgConnection,
    tenant: Uuid,
    requester: UserId,
) -> Result<(), ApiError> {
    let quota_lock = format!("motion-export-quota:{tenant}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(&quota_lock)
        .execute(&mut *conn)
        .await
        .map_err(|_| internal())?;
    let tenant_active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_exports \
         WHERE tenant_id = $1 AND status IN ('queued', 'running')",
    )
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| internal())?;
    if tenant_active >= ACTIVE_TENANT_EXPORTS {
        return Err(ApiError::new(ErrorCode::RateLimited)
            .message("The workspace already has two active exports. Try again when one finishes.")
            .retry_after(QUOTA_RETRY_AFTER_SECS));
    }
    let editor_active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_exports \
         WHERE tenant_id = $1 AND requester_user_id = $2 \
           AND status IN ('queued', 'running')",
    )
    .bind(tenant)
    .bind(requester.as_uuid())
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| internal())?;
    if editor_active >= ACTIVE_EDITOR_EXPORTS {
        return Err(ApiError::new(ErrorCode::RateLimited)
            .message("You already have an active export. Wait for it to finish or cancel it.")
            .retry_after(QUOTA_RETRY_AFTER_SECS));
    }
    Ok(())
}
