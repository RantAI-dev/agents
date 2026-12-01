//! Per-user MCP activation preferences: which visible servers and tools a person actually wants in
//! their own chat turns.
//!
//! The workspace owns the server (credentials, catalog entry, admin policy). This module owns only
//! the caller's own switch, which can disable — never enable — what the workspace already allows.
//! A preference is therefore a pure narrowing, and every read is scoped to `principal.user_id` as
//! well as the tenant, so one member's opt-out can never affect another's tool list.

use std::collections::HashMap;

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::McpServerDto;
use super::invalid;
use super::mcp_grants::require_mcp_access;
use super::mcp_servers::server_dto_by_id;
use super::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

/// Upper bound on one preference row's disable list: a UI selection, not a client-side index.
const MAX_DISABLED_TOOLS: usize = 500;

#[derive(Debug, Clone)]
pub(super) struct UserPrefs {
    pub enabled: bool,
    pub disabled_tool_ids: Vec<Uuid>,
}

/// The caller's preference for one server, defaulting to "enabled, nothing disabled".
pub(super) async fn load_user_prefs(
    tx: &mut TenantTx<'_>,
    user: UserId,
    server_id: Uuid,
) -> Result<UserPrefs, ApiError> {
    let row: Option<(bool, Vec<Uuid>)> = sqlx::query_as(
        "SELECT is_enabled, disabled_tool_ids FROM user_mcp_preferences \
         WHERE tenant_id = $1 AND user_id = $2 AND server_id = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user.as_uuid())
    .bind(server_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map_or_else(
        || UserPrefs {
            enabled: true,
            disabled_tool_ids: Vec::new(),
        },
        |(enabled, disabled_tool_ids)| UserPrefs {
            enabled,
            disabled_tool_ids,
        },
    ))
}

/// Batch variant: one query for a whole page of servers instead of one per row.
pub(super) async fn load_user_prefs_batch(
    tx: &mut TenantTx<'_>,
    user: UserId,
    server_ids: &[Uuid],
) -> Result<HashMap<Uuid, UserPrefs>, ApiError> {
    if server_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, bool, Vec<Uuid>)> = sqlx::query_as(
        "SELECT server_id, is_enabled, disabled_tool_ids FROM user_mcp_preferences \
         WHERE tenant_id = $1 AND user_id = $2 AND server_id = ANY($3)",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user.as_uuid())
    .bind(server_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .map(|(server_id, enabled, disabled_tool_ids)| {
            (
                server_id,
                UserPrefs {
                    enabled,
                    disabled_tool_ids,
                },
            )
        })
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateMyMcpPreferencesRequest {
    #[serde(default)]
    pub is_enabled: Option<bool>,
    #[serde(default)]
    pub disabled_tool_ids: Option<Vec<Uuid>>,
}

#[utoipa::path(
    put, path = "/v1/mcp/servers/{id}/my-preferences", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateMyMcpPreferencesRequest,
    responses(
        (status = 200, body = McpServerDto),
        (status = 400), (status = 401), (status = 403), (status = 404)
    )
)]
async fn update_my_preferences(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateMyMcpPreferencesRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body
            .disabled_tool_ids
            .as_ref()
            .is_some_and(|ids| ids.len() > MAX_DISABLED_TOOLS)
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        // Managing one's own activation is a page action, so the Tools gate applies to members.
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Tools).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        if let Some(ids) = body.disabled_tool_ids.as_ref()
            && !ids.is_empty()
        {
            let server_ids: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM mcp_tools WHERE server_id = $1")
                    .bind(id)
                    .fetch_all(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            if ids.iter().any(|tool_id| !server_ids.contains(tool_id)) {
                return Err(invalid());
            }
        }
        sqlx::query(
            "INSERT INTO user_mcp_preferences \
               (tenant_id, user_id, server_id, is_enabled, disabled_tool_ids, updated_at) \
             VALUES ($1, $2, $3, COALESCE($4, true), COALESCE($5, '{}'::uuid[]), now()) \
             ON CONFLICT (tenant_id, user_id, server_id) DO UPDATE SET \
               is_enabled = COALESCE($4, user_mcp_preferences.is_enabled), \
               disabled_tool_ids = COALESCE($5, user_mcp_preferences.disabled_tool_ids), \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(id)
        .bind(body.is_enabled)
        .bind(body.disabled_tool_ids.as_deref())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        let dto = server_dto_by_id(&mut tx, principal.user_id, id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(update_my_preferences))
}
