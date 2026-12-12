//! The Tool Playground preview: one dry run of exactly what dispatch would do.
//!
//! The preview shares the dispatch policy ladder (`mcp_policy`), the same argument preparation and
//! schema validation (`mcp_execute`), and the same consent gate, so "the playground said it works"
//! and "chat executed it" can never disagree. `status` makes the outcome explicit, which is what
//! stops a blocked call from ever being reported as `executed: true`.

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::mcp_grants::require_mcp_access;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::ApiResult;
use crate::routes_workspace::mcp_dispatch::{
    AuthorizedMcpTool, McpDispatchOutcome, dispatch_mcp_tool_for_origin,
};
use crate::routes_workspace::mcp_execute::prepare_arguments;

/// Dispatch error codes that describe a policy refusal, not a vendor failure.
const BLOCKED_CODES: &[&str] = &[
    "mcp_server_disabled",
    "mcp_integration_disabled",
    "mcp_origin_blocked",
    "mcp_tool_disabled",
    "mcp_delegation_not_authorized",
    "mcp_schema_drift_detected",
    "mcp_tool_not_found",
    "mcp_access_revoked",
];

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpPreviewRequest {
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub execute: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpPreviewResponse {
    pub valid: bool,
    /// `valid`, `validation_failed`, `blocked`, `executed`, or `remote_error`.
    pub status: String,
    pub prepared_args: Value,
    pub schema_hash: String,
    pub approval_required: bool,
    pub effective_credential_mode: String,
    pub executed: bool,
    #[serde(default)]
    pub output: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

impl McpPreviewResponse {
    fn new(status: &str, valid: bool, schema_hash: String, credential_mode: String) -> Self {
        Self {
            valid,
            status: status.to_owned(),
            prepared_args: json!({}),
            schema_hash,
            approval_required: false,
            effective_credential_mode: credential_mode,
            executed: false,
            output: None,
            error: None,
        }
    }

    fn blocked(code: &str, message: &str, schema_hash: String, credential_mode: String) -> Self {
        let mut response = Self::new("blocked", false, schema_hash, credential_mode);
        response.error = Some(format!("{code}: {message}"));
        response
    }
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/tools/{tool_id}/preview", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("tool_id" = Uuid, Path)),
    request_body = McpPreviewRequest,
    responses((status = 200, body = McpPreviewResponse), (status = 400), (status = 401), (status = 404))
)]
async fn preview_tool(
    State(state): State<AppState>,
    Path((server_id, tool_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<McpPreviewRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let live = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_mcp_access(&mut tx, principal.user_id, server_id, AccessLevel::View).await?;
            let loaded = crate::routes_kb_mcp::mcp_policy::load_live_tool_state(
                &mut tx,
                principal.user_id,
                server_id,
                tool_id,
            )
            .await?;
            tx.commit()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            let Some(live) = loaded else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            live
        };
        let credential_mode = live.credential_mode.clone();
        let approved_hash = live.approved_schema_sha256.clone();
        let observed_hash = live.observed_schema_sha256.clone();

        // The SAME policy ladder dispatch applies, so a disabled server, a disabled catalog
        // integration, a blocked origin, a revoked delegation, or drift is reported here too.
        if let Some(refusal) = crate::routes_kb_mcp::mcp_policy::evaluate_dispatch_policy(&live) {
            return Ok(Json(McpPreviewResponse::blocked(
                refusal.code,
                &refusal.message,
                approved_hash,
                credential_mode,
            ))
            .into_response());
        }

        let args = if body.args.is_null() {
            json!({})
        } else {
            body.args.clone()
        };
        let approval_required = live.requires_approval(false);
        let prepared = match prepare_arguments(&live, &args) {
            Ok(value) => value,
            Err(err) => {
                let mut response = McpPreviewResponse::new(
                    "validation_failed",
                    false,
                    approved_hash,
                    credential_mode,
                );
                response.approval_required = approval_required;
                response.error = Some(err.to_string());
                return Ok(Json(response).into_response());
            }
        };
        // The prepared arguments are redacted exactly like the consent preview: a server-pinned
        // secret (an admin-configured API key, a tenant id that is really a token) must never be
        // echoed to whoever is looking at the playground.
        let redacted = super::mcp_invocations::redact_args_preview(&prepared);
        if body.execute != Some(true) {
            let mut response =
                McpPreviewResponse::new("valid", true, approved_hash, credential_mode);
            response.prepared_args = redacted;
            response.approval_required = approval_required;
            return Ok(Json(response).into_response());
        }

        let tool = AuthorizedMcpTool {
            tool_id,
            server_id,
            server_name: live.server_name.clone(),
            alias_name: live.tool_name.clone(),
            tool_name: live.tool_name.clone(),
            description: live.description.clone(),
            input_schema: live.input_schema.clone(),
            policy_override: None,
            agent: None,
        };
        let origin = Uuid::now_v7().to_string();
        match dispatch_mcp_tool_for_origin(
            &state,
            &principal,
            &tool,
            &prepared,
            "playground",
            &origin,
            false,
        )
        .await
        {
            McpDispatchOutcome::Executed {
                ok,
                summary,
                payload,
            } => {
                let code = payload
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let status = if ok {
                    "executed"
                } else if code
                    .as_deref()
                    .is_some_and(|code| BLOCKED_CODES.contains(&code))
                {
                    "blocked"
                } else {
                    "remote_error"
                };
                let mut response =
                    McpPreviewResponse::new(status, ok, observed_hash, credential_mode);
                response.prepared_args = redacted;
                response.executed = ok;
                response.output = Some(if ok {
                    payload
                } else {
                    json!({ "summary": summary, "detail": payload })
                });
                response.error = code.map(|code| format!("{code}: {summary}"));
                Ok(Json(response).into_response())
            }
            McpDispatchOutcome::ApprovalRequired {
                summary,
                approval_request,
                ..
            } => {
                let mut response =
                    McpPreviewResponse::new("valid", true, approved_hash, credential_mode);
                response.prepared_args = redacted;
                response.approval_required = true;
                response.output = Some(json!({
                    "summary": summary,
                    "approvalRequest": approval_request,
                }));
                Ok(Json(response).into_response())
            }
        }
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(preview_tool))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_codes_never_report_execution() {
        let response = McpPreviewResponse::blocked(
            "mcp_server_disabled",
            "server is off",
            "hash".to_owned(),
            "personal".to_owned(),
        );
        assert_eq!(response.status, "blocked");
        assert!(!response.valid);
        assert!(!response.executed);
        assert!(
            response
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("mcp_server_disabled:"))
        );
    }

    #[test]
    fn blocked_code_registry_covers_every_policy_refusal() {
        for code in [
            "mcp_server_disabled",
            "mcp_integration_disabled",
            "mcp_origin_blocked",
            "mcp_tool_disabled",
            "mcp_delegation_not_authorized",
            "mcp_schema_drift_detected",
        ] {
            assert!(BLOCKED_CODES.contains(&code), "{code} must be blocked");
        }
    }
}
