//! Live requester access checks shared by export input loading and terminal publication
//! (re-audit N02). Unauthorized or cancelled work must fail before reading inputs or publishing.

use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::UserId;

use super::export_claim::MotionExportClaim;
use crate::WorkerError;

/// Confirms the job still has a live request for its requester and that the requester currently
/// holds edit access on the Prism. Callers must invoke this before reading version inputs.
///
/// # Errors
/// Returns a database error when the request or RBAC lookup fails.
pub(crate) async fn requester_may_access_export(
    tx: &mut TenantTx<'_>,
    claim: &MotionExportClaim,
) -> Result<bool, WorkerError> {
    let tenant_uuid = claim.tenant_id.as_uuid();
    let request_live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM prism_motion_export_requests \
         WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3 \
           AND cancelled_at IS NULL)",
    )
    .bind(tenant_uuid)
    .bind(claim.id)
    .bind(claim.requester_user_id)
    .fetch_one(tx.conn())
    .await?;
    if !request_live {
        return Ok(false);
    }
    let authz = AuthzRequest {
        user_id: UserId::from_uuid(claim.requester_user_id),
        feature_key: "prisms".to_owned(),
        permission: "prism.edit".to_owned(),
        resource_kind: "prism".to_owned(),
        resource_id: claim.prism_id,
        required_level: AccessLevel::Edit,
        target_org_unit_id: None,
    };
    RbacStore::authorize_allowed(tx, &authz)
        .await
        .map_err(WorkerError::Db)
}
