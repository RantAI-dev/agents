//! Direct inspector overrides for Motion versions: the same allowlist validator and version
//! guard as proposals, applied to "Save version" without a model call.

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::Operation;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::prism_comment_motion::packaged_fonts;
use super::prism_save_helpers::motion_max_schema;
use agents_worker::motion::{ProposalFlags, check_operation_shapes};

fn motion_invalid(code: &str, path: &str) -> ApiError {
    ApiError::new(ErrorCode::MotionInvalid).details(json!({ "code": code, "path": path }))
}

fn diagnostic_details(diagnostics: &[String]) -> Option<(String, String)> {
    let first = diagnostics.first()?;
    let (code, path) = first.split_once(" at ").unwrap_or((first.as_str(), ""));
    let code = code
        .split_whitespace()
        .next()
        .unwrap_or("unknown_operation");
    Some((code.trim().to_owned(), path.trim().to_owned()))
}

#[allow(
    clippy::too_many_arguments,
    reason = "direct overrides need the tenant transaction plus the base scene identity and approved list"
)]
pub(crate) async fn resolve_direct_operations(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    base_version: i32,
    base_body: &str,
    operations: &[Value],
    approved_operations: &[String],
) -> Result<String, ApiError> {
    if base_version <= 0 {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    for name in approved_operations {
        if !matches!(
            name.as_str(),
            "replaceApprovedAsset" | "setShotDuration" | "setParent"
        ) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
    }
    let flags = ProposalFlags {
        allow_duration_change: approved_operations
            .iter()
            .any(|name| name == "setShotDuration"),
        allow_asset_replacement: approved_operations
            .iter()
            .any(|name| name == "replaceApprovedAsset"),
        allow_reparenting: approved_operations.iter().any(|name| name == "setParent"),
    };
    if let Err(error) = check_operation_shapes(operations, flags) {
        if error.error_code == "conflict" {
            return Err(ApiError::new(ErrorCode::ApprovalRequired));
        }
        let (code, path) = diagnostic_details(&error.diagnostics)
            .unwrap_or_else(|| ("unknown_operation".to_owned(), "/operations/0".to_owned()));
        return Err(motion_invalid(&code, &path));
    }
    for value in operations {
        if value.get("op").and_then(Value::as_str) != Some("replaceApprovedAsset") {
            continue;
        }
        let Some(file_id) = value.get("fileId").and_then(Value::as_str) else {
            return Err(motion_invalid("unknown_field", "/operations"));
        };
        let Ok(file_uuid) = Uuid::parse_str(file_id) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest)
                .message("The replacement asset is not available in this workspace."));
        };
        let exists: Option<bool> = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chat_attachments WHERE tenant_id = $1 AND id = $2)",
        )
        .bind(tenant_id)
        .bind(file_uuid)
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if !exists.unwrap_or(false) {
            return Err(ApiError::new(ErrorCode::InvalidRequest)
                .message("The replacement asset is not available in this workspace."));
        }
    }
    let base_scene = agents_prism::validate_scene(
        base_body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: motion_max_schema(),
        },
    )
    .map_err(|err| motion_invalid(err.code(), err.path()))?;
    let op_structs: Vec<Operation> = operations
        .iter()
        .map(|value| {
            serde_json::from_value::<Operation>(value.clone())
                .map_err(|_| motion_invalid("unknown_field", "/operations"))
        })
        .collect::<Result<_, _>>()?;
    let applied = agents_motion::apply_operations(&base_scene, &op_structs, packaged_fonts())
        .map_err(|err| motion_invalid(err.code(), err.path()))?;
    serde_json::to_string(&applied.scene).map_err(|_| ApiError::new(ErrorCode::Internal))
}
