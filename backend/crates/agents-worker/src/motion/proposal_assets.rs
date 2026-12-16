//! Authorized replacement-asset existence checks shared by proposal generation and acceptance.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::proposal_validate::CandidateError;

pub async fn check_in_conn(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    op_values: &[Value],
) -> Result<(), CandidateError> {
    for (index, op) in op_values.iter().enumerate() {
        if op.get("op").and_then(Value::as_str) != Some("replaceApprovedAsset") {
            continue;
        }
        let Some(file_id) = op.get("fileId").and_then(Value::as_str) else {
            return Err(CandidateError {
                error_code: "motion_invalid",
                diagnostics: vec![format!("unknown_field \"fileId\" at /operations/{index}")],
            });
        };
        let available = match Uuid::parse_str(file_id) {
            Ok(file_uuid) => {
                let exists: Option<bool> = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM chat_attachments \
                     WHERE tenant_id = $1 AND id = $2)",
                )
                .bind(tenant_id)
                .bind(file_uuid)
                .fetch_one(&mut *conn)
                .await
                .map_err(|_| CandidateError {
                    error_code: "internal",
                    diagnostics: vec!["The approved asset could not be checked.".to_owned()],
                })?;
                exists.unwrap_or(false)
            }
            Err(_) => false,
        };
        if !available {
            return Err(CandidateError {
                error_code: "conflict",
                diagnostics: vec![
                    "asset_unsupported: the approved asset is not available in this workspace."
                        .to_owned(),
                ],
            });
        }
    }
    Ok(())
}

pub async fn check_approved_assets(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    op_values: &[Value],
) -> Result<(), CandidateError> {
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| CandidateError {
            error_code: "internal",
            diagnostics: vec!["The approved asset could not be checked.".to_owned()],
        })?;
    let checked = check_in_conn(tx.conn(), tenant.as_uuid(), op_values).await;
    let _ = tx.commit().await;
    checked
}
