//! Authorized replacement-asset checks shared by proposal generation and acceptance.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::files::{MotionFileError, normalize_replacement_asset_op};
use super::proposal_validate::CandidateError;

pub async fn check_in_conn(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    op_values: &[Value],
) -> Result<Vec<Value>, CandidateError> {
    let mut out = Vec::with_capacity(op_values.len());
    for (index, op) in op_values.iter().enumerate() {
        if op.get("op").and_then(Value::as_str) != Some("replaceApprovedAsset") {
            out.push(op.clone());
            continue;
        }
        let Some(file_id) = op.get("fileId").and_then(Value::as_str) else {
            return Err(CandidateError {
                error_code: "motion_invalid",
                diagnostics: vec![format!("unknown_field \"fileId\" at /operations/{index}")],
            });
        };
        if Uuid::parse_str(file_id).is_err() {
            return Err(asset_unavailable());
        }
        match normalize_replacement_asset_op(conn, tenant_id, actor_user_id, op).await {
            Ok(normalized) => out.push(normalized),
            Err(MotionFileError::NotFound) => return Err(asset_unavailable()),
            Err(MotionFileError::Internal) => {
                return Err(CandidateError {
                    error_code: "internal",
                    diagnostics: vec!["The approved asset could not be checked.".to_owned()],
                });
            }
        }
    }
    Ok(out)
}

fn asset_unavailable() -> CandidateError {
    CandidateError {
        error_code: "conflict",
        diagnostics: vec![
            "asset_unsupported: the approved asset is not available in this workspace.".to_owned(),
        ],
    }
}

pub async fn check_approved_assets(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    op_values: &[Value],
) -> Result<Vec<Value>, CandidateError> {
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| CandidateError {
            error_code: "internal",
            diagnostics: vec!["The approved asset could not be checked.".to_owned()],
        })?;
    let checked = check_in_conn(tx.conn(), tenant.as_uuid(), user.as_uuid(), op_values).await;
    let _ = tx.commit().await;
    checked
}
