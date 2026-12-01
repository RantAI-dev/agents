//! MCP tool review: per-tool approval policy, schema re-approval, capability classification, and
//! the live connection test.
//!
//! Split out of `mcp_servers.rs` so each file stays one cohesive responsibility: that module owns
//! server configuration, catalog sync, and approvals; this one owns what an operator does to ONE
//! tool after a sync.

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::McpToolDto;
use super::mcp_grants::require_mcp_access;
use super::mcp_live_cache;
use super::mcp_policy::{endpoint_allowed_by_policy, load_mcp_policy};
use super::mcp_servers::{
    TOOL_COLUMNS, client_error, require_global_admin, require_viewer_may_operate,
    valid_approval_policy,
};
use super::{invalid, not_found};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateMcpToolRequest {
    #[serde(default)]
    pub approval_policy: Option<String>,
    #[serde(default)]
    pub is_delegated_enabled: Option<bool>,
    #[serde(default)]
    pub pinned_params: Option<serde_json::Value>,
    #[serde(default)]
    pub approve_observed_schema: Option<bool>,
    /// Admin-owned capability label. The write floor requires approval for every value except an
    /// explicit `read_only`, so this is the only way to let a tool run without a prompt.
    #[serde(default)]
    pub capability_classification: Option<String>,
}

/// The only values the `mcp_tools.capability_classification` CHECK constraint accepts.
fn valid_capability_classification(value: Option<&str>) -> bool {
    value.is_none_or(|value| matches!(value, "read_only" | "write" | "destructive" | "unknown"))
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpTestResponse {
    pub ok: bool,
    pub status: String,
    pub latency_ms: u64,
    pub tool_count: i64,
    pub session_supported: bool,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[utoipa::path(
    patch, path = "/v1/mcp/servers/{id}/tools/{tool_id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("tool_id" = Uuid, Path)),
    request_body = UpdateMcpToolRequest,
    responses((status = 200, body = McpToolDto), (status = 400), (status = 403), (status = 404))
)]
async fn update_tool(
    State(state): State<AppState>,
    Path((id, tool_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateMcpToolRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if !valid_approval_policy(body.approval_policy.as_deref())
            || !valid_capability_classification(body.capability_classification.as_deref())
            || body
                .pinned_params
                .as_ref()
                .is_some_and(|params| !params.is_object())
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        if body.is_delegated_enabled.is_some()
            || body.approve_observed_schema == Some(true)
            || body.capability_classification.is_some()
        {
            require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        }
        // Tool policy on a workspace integration is global configuration: tenant-admin only.
        require_global_admin(&mut tx, principal.user_id, id).await?;
        let updated = if body.approve_observed_schema == Some(true) {
            // Re-pinning is the one action that may move the approved hash. It also bumps the
            // server's security revision so pending consent rows for the old schema go stale.
            let approved = sqlx::query(
                "UPDATE mcp_tools SET approved_schema_sha256 = observed_schema_sha256, \
                     schema_sha256 = observed_schema_sha256, \
                     input_schema = COALESCE(observed_input_schema, input_schema), \
                     catalog_state = 'active', \
                     approval_policy = COALESCE($3, approval_policy), \
                     is_delegated_enabled = COALESCE($4, is_delegated_enabled), \
                     pinned_params = COALESCE($5, pinned_params), \
                     capability_classification = COALESCE($6, capability_classification), \
                     updated_at = now() \
                 WHERE id = $1 AND server_id = $2 \
                 RETURNING id",
            )
            .bind(tool_id)
            .bind(id)
            .bind(body.approval_policy.as_deref())
            .bind(body.is_delegated_enabled)
            .bind(body.pinned_params.as_ref())
            .bind(body.capability_classification.as_deref())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            if approved.is_none() {
                return Err(not_found());
            }
            sqlx::query(
                "UPDATE mcp_servers SET security_revision = security_revision + 1 WHERE id = $1",
            )
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            true
        } else {
            let updated = sqlx::query(
                "UPDATE mcp_tools SET approval_policy = COALESCE($3, approval_policy), \
                     is_delegated_enabled = COALESCE($4, is_delegated_enabled), \
                     pinned_params = COALESCE($5, pinned_params), \
                     capability_classification = COALESCE($6, capability_classification), \
                     updated_at = now() \
                 WHERE id = $1 AND server_id = $2",
            )
            .bind(tool_id)
            .bind(id)
            .bind(body.approval_policy.as_deref())
            .bind(body.is_delegated_enabled)
            .bind(body.pinned_params.as_ref())
            .bind(body.capability_classification.as_deref())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            if updated.rows_affected() == 0 {
                return Err(not_found());
            }
            false
        };
        let _ = updated;
        let sql = format!("SELECT {TOOL_COLUMNS} FROM mcp_tools WHERE id = $1 AND server_id = $2");
        let tool: McpToolDto = sqlx::query_as(&sql)
            .bind(tool_id)
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        mcp_live_cache::invalidate_server(principal.tenant_id.as_uuid(), id);
        Ok(Json(tool).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/test", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = McpTestResponse),
        (status = 400), (status = 404), (status = 502), (status = 504)
    )
)]
async fn test_server(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (endpoint_url, origins) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_viewer_may_operate(&mut tx, principal.user_id, id).await?;
            let url: Option<String> =
                sqlx::query_scalar("SELECT endpoint_url FROM mcp_servers WHERE id = $1")
                    .bind(id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            let policy = load_mcp_policy(&mut tx).await?;
            tx.commit().await.map_err(|_| internal())?;
            (url.ok_or_else(not_found)?, policy.allowed_origins)
        };
        if !endpoint_allowed_by_policy(&endpoint_url, &origins) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let credential =
            super::mcp_connections::resolve_mcp_credentials(&state, &principal, id).await?;
        let started = std::time::Instant::now();
        let client = agents_mcp::McpHttpClient::connect(
            &endpoint_url,
            Some(credential.headers),
            state.allow_loopback_mcp_for_tests,
        )
        .await
        .map_err(|err| client_error(&err))?;
        let session_supported = client
            .initialize()
            .await
            .map_err(|err| client_error(&err))?;
        let listing = client
            .list_tools()
            .await
            .map_err(|err| client_error(&err))?;
        client.close_session().await;
        let tools = listing.tools;
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(Json(McpTestResponse {
            ok: true,
            status: "ok".to_owned(),
            latency_ms,
            tool_count: i64::try_from(tools.len()).unwrap_or(i64::MAX),
            session_supported,
            reason_code: None,
            message: None,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(update_tool))
        .routes(routes!(test_server))
}
