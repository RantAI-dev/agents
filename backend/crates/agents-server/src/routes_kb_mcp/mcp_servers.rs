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
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreateMcpServerRequest, McpApprovalDto, McpApprovalsPage, McpServerDto, McpServersPage,
    McpToolDto, UpdateMcpServerRequest,
};
use super::mcp_grants::{evaluate_mcp_access, require_mcp_access, visible_mcp_server_ids};
use super::mcp_live_cache;
use super::mcp_policy::{endpoint_allowed_by_policy, is_tenant_admin, load_mcp_policy};
use super::mcp_server_preferences::{UserPrefs, load_user_prefs, load_user_prefs_batch};
use super::mcp_skills::classify_catalog_tool;
use super::workspace_features::{WorkspaceFeature, require_member_feature};
use super::{grant_creator, invalid, not_found, valid_name, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

/// Upper bound for one server's `skill_md`: prompt budget, not a document store.
const MAX_SKILL_MD_BYTES: usize = 16_384;

const SERVER_COLUMNS: &str = "id, name, endpoint_url, credential_mode, is_enabled, created_at, \
     security_revision, catalog_generation, last_sync_at, last_sync_status, last_sync_error, \
     catalog_id, skill_md, is_global";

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
    skill_md: String,
    is_global: bool,
}

/// Everything about the caller that is the same for every server on a page.
#[derive(Debug, Clone, Copy)]
struct Viewer {
    is_tenant_admin: bool,
}

fn server_dto(
    row: ServerRow,
    tools: Vec<McpToolDto>,
    access: AccessLevels,
    viewer: Viewer,
    prefs: UserPrefs,
) -> McpServerDto {
    // A global integration is workspace property: only a tenant admin may reconfigure it. A
    // personal/individually-shared server stays under its owner's control.
    let can_admin_server = viewer.is_tenant_admin || (!row.is_global && access.can_manage_access);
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
        is_global: row.is_global,
        skill_md: row.skill_md,
        can_admin_server,
        user_enabled: prefs.enabled,
        user_disabled_tool_ids: prefs.disabled_tool_ids,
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

/// Rejects a global-configuration mutation by anyone who is not a tenant admin.
///
/// Members may still connect, sign in, sync, test, and set their own preferences; what they must
/// never do is change what the workspace has configured for everybody.
pub(super) async fn require_global_admin(
    tx: &mut TenantTx<'_>,
    user: UserId,
    server_id: Uuid,
) -> Result<(), ApiError> {
    let row = fetch_server(tx, server_id).await?;
    if row.is_global && !is_tenant_admin(tx, user).await? {
        return Err(ApiError::new(ErrorCode::PermissionDenied));
    }
    Ok(())
}

pub(super) const TOOL_COLUMNS: &str = "id, tool_name, description, schema_sha256, input_schema, pinned_params, \
     is_delegated_enabled, approval_policy, approved_schema_sha256, observed_schema_sha256, \
     catalog_state, last_seen_generation, annotations_json AS annotations, observed_input_schema, \
     capability_classification";

pub(crate) async fn tools_for(
    tx: &mut TenantTx<'_>,
    server: Uuid,
) -> Result<Vec<McpToolDto>, ApiError> {
    let sql = format!(
        "SELECT {TOOL_COLUMNS} FROM mcp_tools WHERE server_id = $1 ORDER BY tool_name, id",
    );
    sqlx::query_as(&sql)
        .bind(server)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())
}

/// Batch variant of [`tools_for`]: one query for every server on a page, instead of one query per
/// server.
async fn tools_for_servers(
    tx: &mut TenantTx<'_>,
    servers: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, Vec<McpToolDto>>, ApiError> {
    if servers.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    #[derive(Debug, sqlx::FromRow)]
    struct ToolRow {
        server_id: Uuid,
        #[sqlx(flatten)]
        tool: McpToolDto,
    }
    let sql = format!(
        "SELECT server_id, {TOOL_COLUMNS} FROM mcp_tools \
         WHERE server_id = ANY($1) ORDER BY server_id, tool_name, id",
    );
    let rows: Vec<ToolRow> = sqlx::query_as(&sql)
        .bind(servers)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
    let mut grouped: std::collections::HashMap<Uuid, Vec<McpToolDto>> =
        std::collections::HashMap::with_capacity(servers.len());
    for row in rows {
        grouped.entry(row.server_id).or_default().push(row.tool);
    }
    Ok(grouped)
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

/// Full DTO for one server inside an existing transaction: row, caller capabilities, personal
/// preferences, and tools.
pub(crate) async fn server_dto_by_id(
    tx: &mut TenantTx<'_>,
    user: UserId,
    id: Uuid,
) -> Result<McpServerDto, ApiError> {
    let row = fetch_server(tx, id).await?;
    let access = server_access(tx, user, id).await?;
    let tools = tools_for(tx, id).await?;
    let prefs = load_user_prefs(tx, user, id).await?;
    let viewer = Viewer {
        is_tenant_admin: is_tenant_admin(tx, user).await?,
    };
    Ok(server_dto(row, tools, access, viewer, prefs))
}

/// `None` means "leave the database default (`ask`) in place"; a present value must satisfy the
/// `mcp_tools.approval_policy` CHECK constraint so we return 400 instead of a raw DB error.
pub(super) fn valid_approval_policy(value: Option<&str>) -> bool {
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
pub(super) fn client_error(err: &agents_mcp::McpClientError) -> ApiError {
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
        let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
        let mut tools_by_server = tools_for_servers(&mut tx, &ids).await?;
        let mut prefs_by_server = load_user_prefs_batch(&mut tx, principal.user_id, &ids).await?;
        let viewer = Viewer {
            is_tenant_admin: is_tenant_admin(&mut tx, principal.user_id).await?,
        };
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let access = server_access(&mut tx, principal.user_id, row.id).await?;
            let tools = tools_by_server.remove(&row.id).unwrap_or_default();
            let prefs = prefs_by_server.remove(&row.id).unwrap_or(UserPrefs {
                enabled: true,
                disabled_tool_ids: Vec::new(),
            });
            data.push(server_dto(row, tools, access, viewer, prefs));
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
    responses((status = 201, body = McpServerDto), (status = 400), (status = 403), (status = 409))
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
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Tools).await?;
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
            // A server registered by hand is untrusted: the fail-safe classifier keeps it `unknown`
            // unless the caller explicitly asked for a policy.
            let (classification, _) =
                classify_catalog_tool(tool.tool_name.trim(), &json!({}), false);
            sqlx::query(
                "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, description,
                                        schema_sha256, input_schema, pinned_params,
                                        is_delegated_enabled, approval_policy,
                                        approved_schema_sha256, observed_schema_sha256,
                                        catalog_state, last_seen_generation,
                                        capability_classification)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $6, $6, 'active', 0, $11)",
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
            .bind(classification)
            .execute(tx.conn())
            .await
            .map_err(write_error)?;
        }
        let tools = tools_for(&mut tx, id).await?;
        let viewer = Viewer {
            is_tenant_admin: is_tenant_admin(&mut tx, principal.user_id).await?,
        };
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
                viewer,
                UserPrefs {
                    enabled: true,
                    disabled_tool_ids: Vec::new(),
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
    responses(
        (status = 200, body = McpServerDto),
        (status = 400), (status = 403), (status = 404)
    )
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
        if body.name.as_deref().is_some_and(|name| !valid_name(name))
            || body
                .skill_md
                .as_deref()
                .is_some_and(|skill| skill.len() > MAX_SKILL_MD_BYTES)
        {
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
        // Global configuration is admin-only; personal servers stay with their owner.
        require_global_admin(&mut tx, principal.user_id, id).await?;
        let sql = format!(
            "UPDATE mcp_servers SET name = COALESCE($2, name), is_enabled = COALESCE($3, is_enabled),
                    skill_md = COALESCE($4, skill_md)
             WHERE id = $1 RETURNING {SERVER_COLUMNS}",
        );
        let row: ServerRow = sqlx::query_as(&sql)
            .bind(id)
            .bind(body.name.as_deref().map(str::trim))
            .bind(body.is_enabled)
            .bind(body.skill_md.as_deref())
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
        let prefs = load_user_prefs(&mut tx, principal.user_id, id).await?;
        let viewer = Viewer {
            is_tenant_admin: is_tenant_admin(&mut tx, principal.user_id).await?,
        };
        tx.commit().await.map_err(|_| internal())?;
        mcp_live_cache::invalidate_server(principal.tenant_id.as_uuid(), id);
        Ok(Json(server_dto(row, tools, access, viewer, prefs)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/mcp/servers/{id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403), (status = 404))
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
        require_global_admin(&mut tx, principal.user_id, id).await?;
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
        mcp_live_cache::invalidate_server(principal.tenant_id.as_uuid(), id);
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
    responses((status = 200, body = McpServerDto), (status = 403), (status = 404), (status = 504), (status = 502))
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
pub(crate) async fn sync_server_tools_by_id(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    id: Uuid,
) -> Result<McpServerDto, ApiError> {
    let (endpoint_url, catalog_id, origins) = {
        let mut tx = tenant_tx(state, principal).await?;
        // Catalog sync is a page action any member may trigger on a workspace integration; it
        // refreshes the shared tool list rather than changing workspace policy.
        require_viewer_may_operate(&mut tx, principal.user_id, id).await?;
        let row: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT endpoint_url, catalog_id FROM mcp_servers WHERE id = $1")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        let policy = load_mcp_policy(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;
        let (endpoint_url, catalog_id) = row.ok_or_else(not_found)?;
        (endpoint_url, catalog_id, policy.allowed_origins)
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
    let is_trusted_catalog = catalog_id.is_some();

    // Network `tools/list` runs strictly OUTSIDE TenantTx with egress pinning.
    let client = agents_mcp::McpHttpClient::connect(
        &endpoint_url,
        Some(credential.headers),
        state.allow_loopback_mcp_for_tests,
    )
    .await
    .map_err(|err| client_error(&err))?;
    let listing = match client.list_tools().await {
        Ok(listing) => listing,
        Err(err) => {
            mark_sync_failed(state, principal, id, &err.to_string()).await;
            return Err(client_error(&err));
        }
    };
    client.close_session().await;
    let complete = listing.complete;
    let remote_tools = listing.tools;

    let mut tx = tenant_tx(state, principal).await?;
    require_viewer_may_operate(&mut tx, principal.user_id, id).await?;
    let tenant = principal.tenant_id.as_uuid();
    // An incomplete walk is reported as `partial`: the tools we did see were written, but pruning
    // was skipped, so an operator can tell "the vendor listed fewer tools" apart from "the vendor
    // answered with a truncated list".
    let generation: i64 = sqlx::query_scalar(
        "UPDATE mcp_servers SET catalog_generation = catalog_generation + 1, \
             last_sync_at = now(), last_sync_status = $2, last_sync_error = NULL \
         WHERE id = $1 RETURNING catalog_generation",
    )
    .bind(id)
    .bind(if complete { "ok" } else { "partial" })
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
        let agents_mcp::McpRemoteTool {
            name,
            description,
            input_schema,
            annotations,
        } = remote;
        let schema = input_schema.unwrap_or_else(|| json!({}));
        let new_hash = agents_mcp::compute_schema_hash(&schema);
        let annotations = serde_json::to_value(&annotations).unwrap_or_else(|_| json!({}));
        let (classification, default_policy) =
            classify_catalog_tool(&name, &annotations, is_trusted_catalog);
        if let Some(found) = existing.iter().find(|row| row.tool_name == name) {
            let tool_id = found.id;
            let approved = &found.approved_schema_sha256;
            if *approved == new_hash {
                sqlx::query(
                    "UPDATE mcp_tools SET description = $2, observed_schema_sha256 = $3, \
                             input_schema = $4, observed_input_schema = $4, \
                             annotations_json = $6, catalog_state = 'active', \
                             last_seen_generation = $5, updated_at = now(), \
                             capability_classification = CASE \
                               WHEN $7::boolean AND capability_classification = 'unknown' \
                                 THEN $8 ELSE capability_classification END, \
                             approval_policy = CASE \
                               WHEN $7::boolean AND capability_classification = 'unknown' \
                                    AND $8 = 'read_only' AND approval_policy = 'ask' \
                                 THEN 'automatic' ELSE approval_policy END \
                         WHERE id = $1",
                )
                .bind(tool_id)
                .bind(description.unwrap_or_else(|| String::from("MCP tool")))
                .bind(&new_hash)
                .bind(&schema)
                .bind(generation)
                .bind(&annotations)
                .bind(is_trusted_catalog)
                .bind(classification)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            } else {
                // Drift: the APPROVED pin and schema stay frozen until an editor re-approves, so
                // nothing silently widens. Only the observation and the state move.
                sqlx::query(
                    "UPDATE mcp_tools SET observed_schema_sha256 = $2, catalog_state = 'drift', \
                             is_delegated_enabled = false, last_seen_generation = $3, \
                             observed_input_schema = $4, annotations_json = $5, updated_at = now(), \
                             capability_classification = CASE \
                               WHEN $6::boolean AND capability_classification = 'unknown' \
                                 THEN $7 ELSE capability_classification END, \
                             approval_policy = CASE \
                               WHEN $6::boolean AND capability_classification = 'unknown' \
                                    AND $7 = 'read_only' AND approval_policy = 'ask' \
                                 THEN 'automatic' ELSE approval_policy END \
                         WHERE id = $1",
                )
                .bind(tool_id)
                .bind(&new_hash)
                .bind(generation)
                .bind(&schema)
                .bind(&annotations)
                .bind(is_trusted_catalog)
                .bind(classification)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            }
        } else {
            sqlx::query(
                "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, description, \
                                            schema_sha256, input_schema, observed_input_schema, \
                                            pinned_params, is_delegated_enabled, approval_policy, \
                                            approved_schema_sha256, observed_schema_sha256, \
                                            annotations_json, catalog_state, last_seen_generation, \
                                            capability_classification) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $7, '{}'::jsonb, false, $10, $6, $6, \
                             $9, 'active', $8, $11)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(id)
            .bind(name.trim())
            .bind(description.unwrap_or_default())
            .bind(&new_hash)
            .bind(&schema)
            .bind(generation)
            .bind(&annotations)
            .bind(default_policy)
            .bind(classification)
            .execute(tx.conn())
            .await
            .map_err(write_error)?;
        }
    }
    // Pruning is only safe on a COMPLETE walk: a truncated `tools/list` (page ceiling, repeated
    // cursor, or a page without `tools`) is not evidence that anything was removed.
    if complete {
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
    }
    mcp_live_cache::invalidate_server(tenant, id);

    let dto = server_dto_by_id(&mut tx, principal.user_id, id).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(dto)
}

/// A member may refresh or test a workspace integration even though they may not reconfigure it;
/// a personal server still requires the Edit grant.
pub(super) async fn require_viewer_may_operate(
    tx: &mut TenantTx<'_>,
    user: UserId,
    server_id: Uuid,
) -> Result<(), ApiError> {
    let Some(access) = evaluate_mcp_access(tx, user, server_id).await? else {
        return Err(not_found());
    };
    if access.can_edit {
        return Ok(());
    }
    let is_global: bool = sqlx::query_scalar("SELECT is_global FROM mcp_servers WHERE id = $1")
        .bind(server_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .unwrap_or(false);
    if access.can_view && is_global {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::PermissionDenied))
    }
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_servers, create_server))
        .routes(routes!(update_server, delete_server))
        .routes(routes!(sync_server_tools))
        .routes(routes!(list_approvals))
}
