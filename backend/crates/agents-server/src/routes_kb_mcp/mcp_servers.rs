//! Tenant MCP server configuration, catalog sync (pruning + drift), tool review, test connection,
//! and caller-scoped approvals.

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreateMcpServerRequest, McpApprovalDto, McpApprovalsPage, McpServerDto, McpServersPage,
    McpToolDto, UpdateMcpServerRequest,
};
use super::mcp_grants::{
    endpoint_allowed_by_policy, evaluate_mcp_access, load_mcp_policy, require_mcp_access,
    visible_mcp_server_ids,
};
use super::{grant_creator, invalid, not_found, valid_name, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

const SERVER_COLUMNS: &str = "id, name, endpoint_url, credential_mode, is_enabled, created_at, \
     security_revision, catalog_generation, last_sync_at, last_sync_status, last_sync_error, \
     catalog_id";

#[derive(Debug, Clone, sqlx::FromRow)]
struct ServerRow {
    id: Uuid,
    name: String,
    endpoint_url: String,
    credential_mode: String,
    is_enabled: bool,
    created_at: DateTime<Utc>,
    security_revision: i64,
    catalog_generation: i64,
    last_sync_at: Option<DateTime<Utc>>,
    last_sync_status: Option<String>,
    last_sync_error: Option<String>,
    catalog_id: Option<String>,
}

fn server_dto(row: ServerRow, tools: Vec<McpToolDto>, access: AccessLevels) -> McpServerDto {
    McpServerDto {
        id: row.id,
        name: row.name,
        endpoint_url: row.endpoint_url,
        credential_mode: row.credential_mode,
        is_enabled: row.is_enabled,
        tools,
        created_at: format_iso_utc(row.created_at),
        owned_by_me: access.owned_by_me,
        security_revision: row.security_revision,
        catalog_generation: row.catalog_generation,
        last_sync_at: row.last_sync_at.map(format_iso_utc),
        last_sync_status: row.last_sync_status,
        last_sync_error: row.last_sync_error,
        catalog_id: row.catalog_id,
        can_edit: access.can_edit,
        can_manage_access: access.can_manage_access,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct AccessLevels {
    owned_by_me: bool,
    can_edit: bool,
    can_manage_access: bool,
}

async fn server_access(
    tx: &mut TenantTx<'_>,
    user: UserId,
    server_id: Uuid,
) -> Result<AccessLevels, ApiError> {
    let Some(access) = evaluate_mcp_access(tx, user, server_id).await? else {
        return Err(not_found());
    };
    Ok(AccessLevels {
        owned_by_me: access.owner_user_id == Some(user.as_uuid()),
        can_edit: access.can_edit,
        can_manage_access: access.can_manage_access,
    })
}

const TOOL_COLUMNS: &str = "id, tool_name, description, schema_sha256, input_schema, pinned_params, \
     is_delegated_enabled, approval_policy, approved_schema_sha256, observed_schema_sha256, \
     catalog_state, last_seen_generation";

async fn tools_for(tx: &mut TenantTx<'_>, server: Uuid) -> Result<Vec<McpToolDto>, ApiError> {
    let sql = format!(
        "SELECT {TOOL_COLUMNS} FROM mcp_tools WHERE server_id = $1 ORDER BY tool_name, id",
    );
    sqlx::query_as(&sql)
        .bind(server)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())
}

async fn fetch_server(tx: &mut TenantTx<'_>, id: Uuid) -> Result<ServerRow, ApiError> {
    let sql = format!("SELECT {SERVER_COLUMNS} FROM mcp_servers WHERE id = $1");
    sqlx::query_as(&sql)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)
}

/// Full DTO for one server inside an existing transaction: row, caller capabilities, and tools.
pub(super) async fn server_dto_by_id(
    tx: &mut TenantTx<'_>,
    user: UserId,
    id: Uuid,
) -> Result<McpServerDto, ApiError> {
    let row = fetch_server(tx, id).await?;
    let access = server_access(tx, user, id).await?;
    let tools = tools_for(tx, id).await?;
    Ok(server_dto(row, tools, access))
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

/// Maps a hardened client failure onto the HTTP contract: timeout `504`, upstream protocol /
/// status / size `502`, invalid configuration `400`. Never a raw `500`.
fn client_error(err: &agents_mcp::McpClientError) -> ApiError {
    match err {
        agents_mcp::McpClientError::Timeout => ApiError::new(ErrorCode::Timeout),
        agents_mcp::McpClientError::InvalidConfig(_)
        | agents_mcp::McpClientError::InvalidHeader(_) => ApiError::new(ErrorCode::InvalidRequest),
        _ => ApiError::new(ErrorCode::UpstreamFailed),
    }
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
        let visible = visible_mcp_server_ids(&mut tx, principal.user_id).await?;
        let limit = page_limit(query.limit);
        let sql = format!(
            "SELECT {SERVER_COLUMNS} FROM mcp_servers
             WHERE id = ANY($1) AND ($2::uuid IS NULL OR id < $2) ORDER BY id DESC LIMIT $3",
        );
        let rows: Vec<ServerRow> = sqlx::query_as(&sql)
            .bind(&visible)
            .bind(query.cursor)
            .bind(limit)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.id, limit);
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let access = server_access(&mut tx, principal.user_id, row.id).await?;
            let tools = tools_for(&mut tx, row.id).await?;
            data.push(server_dto(row, tools, access));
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
        let policy = load_mcp_policy(&mut tx).await?;
        if body.credential_mode == "personal" && !policy.allow_personal_servers {
            return Err(invalid());
        }
        if !endpoint_allowed_by_policy(&body.endpoint_url, &policy.allowed_origins) {
            return Err(invalid());
        }
        let id = Uuid::now_v7();
        let tenant = principal.tenant_id.as_uuid();
        let sql = format!(
            "INSERT INTO mcp_servers (id, tenant_id, name, endpoint_url, credential_mode, owner_user_id)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING {SERVER_COLUMNS}",
        );
        let row: ServerRow = sqlx::query_as(&sql)
            .bind(id)
            .bind(tenant)
            .bind(body.name.trim())
            .bind(&body.endpoint_url)
            .bind(&body.credential_mode)
            .bind(principal.user_id.as_uuid())
            .fetch_one(tx.conn())
            .await
            .map_err(write_error)?;
        grant_creator(&mut tx, principal.user_id, "mcp_server", id).await?;
        if tools
            .iter()
            .any(|tool| tool.is_delegated_enabled == Some(true))
        {
            require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        }
        for tool in tools {
            let schema = tool.input_schema.unwrap_or_else(|| json!({}));
            let hash = agents_mcp::compute_schema_hash(&schema);
            sqlx::query(
                "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, description,
                                        schema_sha256, input_schema, pinned_params,
                                        is_delegated_enabled, approval_policy,
                                        approved_schema_sha256, observed_schema_sha256,
                                        catalog_state, last_seen_generation)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $6, $6, 'active', 0)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(id)
            .bind(tool.tool_name.trim())
            .bind(tool.description.unwrap_or_default())
            .bind(&hash)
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
        Ok((
            StatusCode::CREATED,
            Json(server_dto(
                row,
                tools,
                AccessLevels {
                    owned_by_me: true,
                    can_edit: true,
                    can_manage_access: true,
                },
            )),
        )
            .into_response())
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
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        if !updates.is_empty() {
            require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        }
        let sql = format!(
            "UPDATE mcp_servers SET name = COALESCE($2, name), is_enabled = COALESCE($3, is_enabled)
             WHERE id = $1 RETURNING {SERVER_COLUMNS}",
        );
        let row: ServerRow = sqlx::query_as(&sql)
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
        let access = server_access(&mut tx, principal.user_id, id).await?;
        let tools = tools_for(&mut tx, id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(server_dto(row, tools, access)).into_response())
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
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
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

async fn mark_sync_failed(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    id: Uuid,
    message: &str,
) {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE mcp_servers SET last_sync_at = now(), last_sync_status = 'error', \
             last_sync_error = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(message)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/sync", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpServerDto), (status = 404), (status = 504), (status = 502))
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
        Ok(Json(sync_server_tools_by_id(&state, &principal, id).await?).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// Live `tools/list` sync for one server, reusable outside the HTTP handler: the OAuth callback and
/// catalog connect both populate tools immediately so the browser lands on a ready Tools view.
pub(super) async fn sync_server_tools_by_id(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    id: Uuid,
) -> Result<McpServerDto, ApiError> {
    let (endpoint_url, origins) = {
        let mut tx = tenant_tx(state, principal).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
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
    let credential = super::mcp_connections::resolve_mcp_credentials(state, principal, id)
        .await
        .map_err(|err| {
            if err.code == ErrorCode::NotFound {
                not_found()
            } else {
                err
            }
        })?;
    if credential.auth_kind == "oauth2" && credential.status == "needs_reauth" {
        return Err(ApiError::new(ErrorCode::PermissionDenied));
    }

    // Network `tools/list` runs strictly OUTSIDE TenantTx with egress pinning.
    let client = agents_mcp::McpHttpClient::connect(
        &endpoint_url,
        Some(credential.headers),
        state.allow_loopback_mcp_for_tests,
    )
    .await
    .map_err(|err| client_error(&err))?;
    let remote_tools = match client.list_tools().await {
        Ok(tools) => tools,
        Err(err) => {
            mark_sync_failed(state, principal, id, &err.to_string()).await;
            return Err(client_error(&err));
        }
    };

    let mut tx = tenant_tx(state, principal).await?;
    require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
    let tenant = principal.tenant_id.as_uuid();
    let generation: i64 = sqlx::query_scalar(
        "UPDATE mcp_servers SET catalog_generation = catalog_generation + 1, \
             last_sync_at = now(), last_sync_status = 'ok', last_sync_error = NULL \
         WHERE id = $1 RETURNING catalog_generation",
    )
    .bind(id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;

    #[derive(Debug, sqlx::FromRow)]
    struct ExistingToolRow {
        tool_name: String,
        id: Uuid,
        approved_schema_sha256: String,
    }
    let existing: Vec<ExistingToolRow> = sqlx::query_as(
        "SELECT tool_name, id, approved_schema_sha256 \
             FROM mcp_tools WHERE server_id = $1",
    )
    .bind(id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    for remote in remote_tools {
        let schema = remote.input_schema.unwrap_or_else(|| json!({}));
        let new_hash = agents_mcp::compute_schema_hash(&schema);
        if let Some(found) = existing.iter().find(|row| row.tool_name == remote.name) {
            let tool_id = found.id;
            let approved = &found.approved_schema_sha256;
            if *approved == new_hash {
                sqlx::query(
                    "UPDATE mcp_tools SET description = $2, observed_schema_sha256 = $3, \
                             input_schema = $4, catalog_state = 'active', \
                             last_seen_generation = $5, updated_at = now() \
                         WHERE id = $1",
                )
                .bind(tool_id)
                .bind(
                    remote
                        .description
                        .unwrap_or_else(|| String::from("MCP tool")),
                )
                .bind(&new_hash)
                .bind(&schema)
                .bind(generation)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            } else {
                // Drift: preserve the *approved* pin and schema until an editor re-approves.
                // Only the observed hash and catalog state move, so nothing silently widens.
                sqlx::query(
                    "UPDATE mcp_tools SET observed_schema_sha256 = $2, catalog_state = 'drift', \
                             is_delegated_enabled = false, last_seen_generation = $3, \
                             input_schema = $4, updated_at = now() \
                         WHERE id = $1",
                )
                .bind(tool_id)
                .bind(&new_hash)
                .bind(generation)
                .bind(&schema)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            }
        } else {
            sqlx::query(
                "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, description, \
                                            schema_sha256, input_schema, pinned_params, \
                                            is_delegated_enabled, approval_policy, \
                                            approved_schema_sha256, observed_schema_sha256, \
                                            catalog_state, last_seen_generation) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, '{}'::jsonb, false, 'ask', $6, $6, \
                             'active', $8)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(id)
            .bind(remote.name.trim())
            .bind(remote.description.unwrap_or_default())
            .bind(&new_hash)
            .bind(&schema)
            .bind(generation)
            .execute(tx.conn())
            .await
            .map_err(write_error)?;
        }
    }
    sqlx::query(
        "UPDATE mcp_tools SET catalog_state = 'removed', is_delegated_enabled = false, \
                 updated_at = now() \
             WHERE server_id = $1 AND last_seen_generation <> $2 AND catalog_state <> 'removed'",
    )
    .bind(id)
    .bind(generation)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;

    let row = fetch_server(&mut tx, id).await?;
    let access = server_access(&mut tx, principal.user_id, id).await?;
    let tools = tools_for(&mut tx, id).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(server_dto(row, tools, access))
}

// -----------------------------------------------------------------------------
// Tool review, schema re-approval, and live connection test
// -----------------------------------------------------------------------------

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
            || body
                .pinned_params
                .as_ref()
                .is_some_and(|params| !params.is_object())
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        if body.is_delegated_enabled.is_some() || body.approve_observed_schema == Some(true) {
            require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        }
        let updated = if body.approve_observed_schema == Some(true) {
            // Re-pinning is the one action that may move the approved hash. It also bumps the
            // server's security revision so pending consent rows for the old schema go stale.
            let approved = sqlx::query(
                "UPDATE mcp_tools SET approved_schema_sha256 = observed_schema_sha256, \
                     schema_sha256 = observed_schema_sha256, catalog_state = 'active', \
                     approval_policy = COALESCE($3, approval_policy), \
                     is_delegated_enabled = COALESCE($4, is_delegated_enabled), \
                     pinned_params = COALESCE($5, pinned_params), updated_at = now() \
                 WHERE id = $1 AND server_id = $2 \
                 RETURNING id",
            )
            .bind(tool_id)
            .bind(id)
            .bind(body.approval_policy.as_deref())
            .bind(body.is_delegated_enabled)
            .bind(body.pinned_params.as_ref())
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
                     pinned_params = COALESCE($5, pinned_params), updated_at = now() \
                 WHERE id = $1 AND server_id = $2",
            )
            .bind(tool_id)
            .bind(id)
            .bind(body.approval_policy.as_deref())
            .bind(body.is_delegated_enabled)
            .bind(body.pinned_params.as_ref())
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
            require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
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
        let tools = client
            .list_tools()
            .await
            .map_err(|err| client_error(&err))?;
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
        .routes(routes!(list_servers, create_server))
        .routes(routes!(update_server, delete_server))
        .routes(routes!(sync_server_tools))
        .routes(routes!(list_approvals))
        .routes(routes!(update_tool))
        .routes(routes!(test_server))
}
