//! Authorized replacement-asset existence checks shared by proposal generation and acceptance.

use agents_auth::sessions::ActorRef;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::motion_proposal_validate::CandidateError;
use super::shared::tenant_tx_for_actor;
use crate::AppState;

pub(crate) async fn check_in_conn(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    op_values: &[Value],
) -> Result<(), CandidateError> {
    for op in op_values {
        if op.get("op").and_then(Value::as_str) != Some("replaceApprovedAsset") {
            continue;
        }
        let Some(file_id) = op.get("fileId").and_then(Value::as_str) else {
            return Err(CandidateError {
                error_code: "motion_invalid",
                diagnostics: vec!["unknown_field at /operations".to_owned()],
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

pub(crate) async fn check_approved_assets(
    state: &AppState,
    actor: ActorRef,
    op_values: &[Value],
) -> Result<(), CandidateError> {
    let mut tx = tenant_tx_for_actor(state, &actor)
        .await
        .map_err(|_| CandidateError {
            error_code: "internal",
            diagnostics: vec!["The approved asset could not be checked.".to_owned()],
        })?;
    let checked = check_in_conn(tx.conn(), actor.tenant_id.as_uuid(), op_values).await;
    let _ = tx.commit().await;
    checked
}
