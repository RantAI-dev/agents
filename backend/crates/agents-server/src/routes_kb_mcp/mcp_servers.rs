//! Tenant MCP server configuration and caller-scoped approvals.

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreateMcpServerRequest, McpApprovalDto, McpApprovalsPage, McpServerDto, McpServersPage,
    McpToolDto, UpdateMcpServerRequest,
};
use super::{grant_creator, invalid, not_found, valid_name, visible_resource_ids, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

type ServerRow = (Uuid, String, String, String, bool, DateTime<Utc>);

fn server_dto(
    (id, name, endpoint_url, credential_mode, is_enabled, created_at): ServerRow,
    tools: Vec<McpToolDto>,
    owned_by_me: bool,
) -> McpServerDto {
    McpServerDto {
        id,
        name,
        endpoint_url,
        credential_mode,
        is_enabled,
        tools,
        created_at: format_iso_utc(created_at),
        owned_by_me,
    }
}

async fn server_owned_by(
    tx: &mut TenantTx<'_>,
    user: UserId,
    server_id: Uuid,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM resource_grants g
            WHERE g.resource_kind = 'mcp_server'
              AND g.resource_id = $1
              AND g.principal_kind = 'user'
              AND g.principal_id = $2
              AND g.access_level = 'admin'
        )",
    )
    .bind(server_id)
    .bind(user.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}

const SERVER_COLUMNS: &str = "id, name, endpoint_url, credential_mode, is_enabled, created_at";

async fn tools_for(tx: &mut TenantTx<'_>, server: Uuid) -> Result<Vec<McpToolDto>, ApiError> {
    sqlx::query_as(
        "SELECT id, tool_name, description, schema_sha256, input_schema, pinned_params,
                is_delegated_enabled, approval_policy
         FROM mcp_tools WHERE server_id = $1 ORDER BY tool_name, id",
    )
    .bind(server)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())
}

async fn require_server(
    tx: &mut TenantTx<'_>,
    user: UserId,
    id: Uuid,
    action: &str,
    level: AccessLevel,
) -> Result<(), ApiError> {
    let req = resource_request(user, "mcp", "mcp_server", id, action, level);
    authorize(tx, &req, ErrorCode::NotFound).await
}

/// `None` means "leave the database default (`ask`) in place"; a present value must satisfy the
/// `mcp_tools.approval_policy` CHECK constraint so we return 400 instead of a raw DB error.
fn valid_approval_policy(value: Option<&str>) -> bool {
    value.is_none_or(|value| matches!(value, "automatic" | "ask" | "disabled"))
}

fn valid_endpoint(value: &str, allow_loopback_for_tests: bool) -> bool {
    value.parse::<Uri>().is_ok_and(|uri| {
        let scheme_ok = matches!(uri.scheme_str(), Some("https"))
            || (allow_loopback_for_tests && matches!(uri.scheme_str(), Some("http")));
        scheme_ok
            && uri.authority().is_some_and(|authority| {
                if authority.as_str().contains('@') {
                    return false;
                }
                let raw_host = authority.host().trim_matches(['[', ']']);
                if raw_host.is_empty() {
                    return false;
                }
                if allow_loopback_for_tests && matches!(raw_host, "127.0.0.1" | "::1") {
                    return true;
                }
                let lower = raw_host.to_ascii_lowercase();
                if lower == "localhost"
                    || lower.ends_with(".localhost")
                    || lower.ends_with(".local")
                    || lower.ends_with(".internal")
                {
                    return false;
                }
                match raw_host.parse::<std::net::IpAddr>() {
                    Ok(ip) => agents_egress::net::is_public(ip),
                    Err(_) => true,
                }
            })
    })
}

#[utoipa::path(
    get, path = "/v1/mcp/servers", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = McpServersPage))
)]
async fn list_servers(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let visible =
            visible_resource_ids(&mut tx, principal.user_id, "mcp", "mcp_server", &[]).await?;
        let limit = page_limit(query.limit);
        let rows: Vec<ServerRow> = sqlx::query_as(&format!(
            "SELECT {SERVER_COLUMNS} FROM mcp_servers
             WHERE id = ANY($1) AND ($2::uuid IS NULL OR id < $2) ORDER BY id DESC LIMIT $3",
        ))
        .bind(visible)
        .bind(query.cursor)
        .bind(limit)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.0, limit);
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let owned = server_owned_by(&mut tx, principal.user_id, row.0).await?;
            let tools = tools_for(&mut tx, row.0).await?;
            data.push(server_dto(row, tools, owned));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpServersPage { data, next_cursor }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/servers", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateMcpServerRequest,
    responses((status = 201, body = McpServerDto), (status = 400), (status = 409))
)]
async fn create_server(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateMcpServerRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tools = body.tools.unwrap_or_default();
        if !valid_name(&body.name)
            || !valid_endpoint(&body.endpoint_url, state.allow_loopback_mcp_for_tests)
            || !matches!(
                body.credential_mode.as_str(),
                "personal" | "shared_individual" | "tenant_service"
            )
            || tools.iter().any(|tool| {
                !valid_name(&tool.tool_name)
                    || tool
                        .input_schema
                        .as_ref()
                        .is_some_and(|schema| !schema.is_object())
                    || tool
                        .pinned_params
                        .as_ref()
                        .is_some_and(|params| !params.is_object())
                    || !valid_approval_policy(tool.approval_policy.as_deref())
            })
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let id = Uuid::now_v7();
        let tenant = principal.tenant_id.as_uuid();
        let row: ServerRow = sqlx::query_as(&format!(
            "INSERT INTO mcp_servers (id, tenant_id, name, endpoint_url, credential_mode)
             VALUES ($1, $2, $3, $4, $5) RETURNING {SERVER_COLUMNS}",
        ))
        .bind(id)
        .bind(tenant)
        .bind(body.name.trim())
        .bind(body.endpoint_url)
        .bind(body.credential_mode)
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        grant_creator(&mut tx, principal.user_id, "mcp_server", id).await?;
        if tools
            .iter()
            .any(|tool| tool.is_delegated_enabled == Some(true))
        {
            require_server(
                &mut tx,
                principal.user_id,
                id,
                "delegate",
                AccessLevel::Admin,
            )
            .await?;
        }
        for tool in tools {
            let schema = tool.input_schema.unwrap_or_else(|| json!({}));
            sqlx::query(
                "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, description,
                                        schema_sha256, input_schema, pinned_params,
                                        is_delegated_enabled, approval_policy)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(id)
            .bind(tool.tool_name.trim())
            .bind(tool.description.unwrap_or_default())
            .bind(agents_mcp::compute_schema_hash(&schema))
            .bind(&schema)
            .bind(tool.pinned_params.unwrap_or_else(|| json!({})))
            .bind(tool.is_delegated_enabled.unwrap_or(false))
            .bind(tool.approval_policy.as_deref().unwrap_or("ask"))
            .execute(tx.conn())
            .await
            .map_err(write_error)?;
        }
        let tools = tools_for(&mut tx, id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(server_dto(row, tools, true))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/mcp/servers/{id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateMcpServerRequest,
    responses((status = 200, body = McpServerDto), (status = 400), (status = 404))
)]
async fn update_server(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateMcpServerRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.name.as_deref().is_some_and(|name| !valid_name(name)) {
            return Err(invalid());
        }
        let updates = body.tool_updates.unwrap_or_default();
        if updates
            .iter()
            .any(|tool| !valid_approval_policy(tool.approval_policy.as_deref()))
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_server(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
        if !updates.is_empty() {
            require_server(
                &mut tx,
                principal.user_id,
                id,
                "delegate",
                AccessLevel::Admin,
            )
            .await?;
        }
        let row: ServerRow = sqlx::query_as(&format!(
            "UPDATE mcp_servers SET name = COALESCE($2, name), is_enabled = COALESCE($3, is_enabled)
             WHERE id = $1 RETURNING {SERVER_COLUMNS}",
        ))
        .bind(id)
        .bind(body.name.as_deref().map(str::trim))
        .bind(body.is_enabled)
        .fetch_optional(tx.conn())
        .await
        .map_err(write_error)?
        .ok_or_else(not_found)?;
        for tool in updates {
            let updated = sqlx::query(
                "UPDATE mcp_tools SET is_delegated_enabled = COALESCE($3, is_delegated_enabled),
                                      approval_policy = COALESCE($4, approval_policy),
                                      updated_at = now()
                 WHERE server_id = $1 AND id = $2",
            )
            .bind(id)
            .bind(tool.tool_id)
            .bind(tool.is_delegated_enabled)
            .bind(tool.approval_policy.as_deref())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            if updated.rows_affected() == 0 {
                return Err(not_found());
            }
        }
        let owned = server_owned_by(&mut tx, principal.user_id, id).await?;
        let tools = tools_for(&mut tx, id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(server_dto(row, tools, owned)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/mcp/servers/{id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404))
)]
async fn delete_server(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_server(&mut tx, principal.user_id, id, "delete", AccessLevel::Admin).await?;
        let deleted = sqlx::query("DELETE FROM mcp_servers WHERE id = $1")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(not_found());
        }
        sqlx::query(
            "DELETE FROM resource_grants WHERE resource_kind = 'mcp_server' AND resource_id = $1",
        )
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/mcp/approvals", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = McpApprovalsPage))
)]
async fn list_approvals(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let result: ApiResult =
        async {
            let principal = authenticate(&state, &method, &uri, &headers).await?;
            let mut tx = tenant_tx(&state, &principal).await?;
            let limit = page_limit(query.limit);
            type ApprovalRow = (
                Uuid,
                Uuid,
                String,
                i32,
                DateTime<Utc>,
                Option<DateTime<Utc>>,
                DateTime<Utc>,
            );
            let rows: Vec<ApprovalRow> = sqlx::query_as(
            "SELECT id, server_id, tool_name, resource_version, expires_at, consumed_at, created_at
             FROM mcp_approvals WHERE actor_user_id = $1 AND ($2::uuid IS NULL OR id < $2)
             ORDER BY id DESC LIMIT $3",
        )
        .bind(principal.user_id.as_uuid()).bind(query.cursor).bind(limit)
        .fetch_all(tx.conn()).await.map_err(|_| internal())?;
            let next_cursor = next_cursor(&rows, |row| row.0, limit);
            let data = rows
                .into_iter()
                .map(
                    |(
                        approval_id,
                        server_id,
                        tool_name,
                        resource_version,
                        expires,
                        consumed,
                        created,
                    )| {
                        McpApprovalDto {
                            approval_id,
                            server_id,
                            tool_name,
                            resource_version,
                            expires_at_unix: expires.timestamp(),
                            consumed_at: consumed.map(format_iso_utc),
                            created_at: format_iso_utc(created),
                        }
                    },
                )
                .collect();
            tx.commit().await.map_err(|_| internal())?;
            Ok(Json(McpApprovalsPage { data, next_cursor }).into_response())
        }
        .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/sync", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpServerDto), (status = 404), (status = 502))
)]
async fn sync_server_tools(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let endpoint_url: String = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_server(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
            let url: String =
                sqlx::query_scalar("SELECT endpoint_url FROM mcp_servers WHERE id = $1")
                    .bind(id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?
                    .ok_or_else(not_found)?;
            tx.commit().await.map_err(|_| internal())?;
            url
        };

        // Network tools/list call runs strictly OUTSIDE TenantTx with egress pinning.
        let client = agents_mcp::McpHttpClient::connect(
            &endpoint_url,
            None,
            state.allow_loopback_mcp_for_tests,
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let remote_tools = client
            .list_tools()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let mut tx = tenant_tx(&state, &principal).await?;
        require_server(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
        let tenant = principal.tenant_id.as_uuid();
        let existing = tools_for(&mut tx, id).await?;
        for remote in remote_tools {
            let schema = remote.input_schema.unwrap_or_else(|| json!({}));
            let new_hash = agents_mcp::compute_schema_hash(&schema);
            if let Some(cur) = existing.iter().find(|t| t.tool_name == remote.name) {
                let drifted = cur.schema_sha256 != new_hash;
                let next_delegated = if drifted {
                    false
                } else {
                    cur.is_delegated_enabled
                };
                sqlx::query(
                    "UPDATE mcp_tools \
                     SET description = $2, schema_sha256 = $3, input_schema = $4, \
                         is_delegated_enabled = $5, updated_at = now() \
                     WHERE id = $1",
                )
                .bind(cur.id)
                .bind(
                    remote
                        .description
                        .unwrap_or_else(|| cur.description.clone()),
                )
                .bind(&new_hash)
                .bind(&schema)
                .bind(next_delegated)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            } else {
                sqlx::query(
                    "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, description, \
                                            schema_sha256, input_schema, pinned_params, \
                                            is_delegated_enabled, approval_policy) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, '{}'::jsonb, false, 'ask')",
                )
                .bind(Uuid::now_v7())
                .bind(tenant)
                .bind(id)
                .bind(remote.name.trim())
                .bind(remote.description.unwrap_or_default())
                .bind(&new_hash)
                .bind(&schema)
                .execute(tx.conn())
                .await
                .map_err(write_error)?;
            }
        }
        let row: ServerRow = sqlx::query_as(&format!(
            "SELECT {SERVER_COLUMNS} FROM mcp_servers WHERE id = $1"
        ))
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let owned = server_owned_by(&mut tx, principal.user_id, id).await?;
        let tools = tools_for(&mut tx, id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(server_dto(row, tools, owned)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_servers, create_server))
        .routes(routes!(update_server, delete_server))
        .routes(routes!(sync_server_tools))
        .routes(routes!(list_approvals))
}
