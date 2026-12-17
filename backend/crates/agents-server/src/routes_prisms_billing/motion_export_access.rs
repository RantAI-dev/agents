//! Shared export admission access checks: audio grants and reservation quota (re-audit N02/N07).

use agents_kernel::{ApiError, ErrorCode, UserId};
use agents_worker::motion::{MotionFileError, MotionFileUse, authorize_file_for_actor};
use sqlx::PgConnection;
use uuid::Uuid;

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

pub(super) async fn reserve_export_quota(
    conn: &mut PgConnection,
    tenant: Uuid,
    requester: UserId,
    reservation_owner: Option<Uuid>,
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
    let editor_active: i64 = match reservation_owner {
        Some(owner) if owner != requester.as_uuid() => sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_exports \
             WHERE tenant_id = $1 AND requester_user_id IN ($2, $3) \
               AND status IN ('queued', 'running')",
        )
        .bind(tenant)
        .bind(requester.as_uuid())
        .bind(owner)
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| internal())?,
        _ => sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_exports \
             WHERE tenant_id = $1 AND requester_user_id = $2 \
               AND status IN ('queued', 'running')",
        )
        .bind(tenant)
        .bind(requester.as_uuid())
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| internal())?,
    };
    if editor_active >= ACTIVE_EDITOR_EXPORTS {
        return Err(ApiError::new(ErrorCode::RateLimited)
            .message("You already have an active export. Wait for it to finish or cancel it.")
            .retry_after(QUOTA_RETRY_AFTER_SECS));
    }
    Ok(())
}
