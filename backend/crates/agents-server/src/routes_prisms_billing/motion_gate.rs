//! Effective Motion pilot capability switches shared by server routes and `/v1/me`.

use agents_kernel::{ApiError, ErrorCode, TenantId};
use agents_worker::motion::{MotionCapability, MotionSwitches};
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) fn effective_switches(tenant_id: TenantId) -> MotionSwitches {
    MotionSwitches::from_env(tenant_id.as_uuid())
}

pub(crate) fn require_motion_capability(
    capability: MotionCapability,
    tenant_id: TenantId,
) -> Result<(), ApiError> {
    if effective_switches(tenant_id).is_enabled(capability) {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::MotionDisabled))
    }
}

pub(crate) async fn require_motion_review_if_motion(
    conn: &mut PgConnection,
    tenant_id: TenantId,
    prism_id: Uuid,
) -> Result<(), ApiError> {
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id.as_uuid())
    .bind(prism_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if kind.as_deref() == Some("motion") {
        require_motion_capability(MotionCapability::Review, tenant_id)?;
    }
    Ok(())
}
