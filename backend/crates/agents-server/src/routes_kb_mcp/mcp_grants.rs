//! Unified L5 access evaluation for MCP servers, sharing/grants, and tenant MCP governance.
//!
//! Mirrors `kb_grants::evaluate_kb_access` so a standard workspace member (someone with an active
//! membership but **no** `role_assignments` row) can view and use an MCP server that was shared
//! with them directly, through an org unit, or tenant-wide. Without this evaluator those members
//! saw an empty Tools list even though `resource_grants` said otherwise.

use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

#[derive(Debug, Clone, Copy)]
pub(crate) struct McpAccess {
    pub owner_user_id: Option<Uuid>,
    pub can_view: bool,
    pub can_edit: bool,
    pub can_manage_access: bool,
}

fn mcp_authz_req(
    user_id: UserId,
    server_id: Uuid,
    permission: &str,
    level: AccessLevel,
) -> AuthzRequest {
    AuthzRequest {
        user_id,
        feature_key: "mcp".to_owned(),
        permission: format!("mcp_server.{permission}"),
        resource_kind: "mcp_server".to_owned(),
        resource_id: server_id,
        required_level: level,
        target_org_unit_id: None,
    }
}

/// Evaluates effective MCP server capabilities (`View`, `Edit`, `Admin`) for `user_id`.
/// Returns `Ok(None)` when the server is missing or invisible to the caller.
pub(crate) async fn evaluate_mcp_access(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    server_id: Uuid,
) -> Result<Option<McpAccess>, ApiError> {
    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT owner_user_id FROM mcp_servers WHERE id = $1")
            .bind(server_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    let Some(owner_user_id) = owner else {
        return Ok(None);
    };
    if owner_user_id == Some(user_id.as_uuid()) {
        return Ok(Some(McpAccess {
            owner_user_id,
            can_view: true,
            can_edit: true,
            can_manage_access: true,
        }));
    }
    let tenant_uuid = tx.tenant_id().as_uuid();
    let has_role_assignments: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM role_assignments WHERE tenant_id = $1 AND user_id = $2)",
    )
    .bind(tenant_uuid)
    .bind(user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;

    if has_role_assignments {
        let allowed = |decision: AuthzDecision| matches!(decision, AuthzDecision::Allow);
        let can_view = allowed(
            RbacStore::authorize(
                tx,
                &mcp_authz_req(user_id, server_id, "view", AccessLevel::View),
            )
            .await
            .map_err(|_| internal())?,
        );
        if !can_view {
            return Ok(None);
        }
        let can_edit = allowed(
            RbacStore::authorize(
                tx,
                &mcp_authz_req(user_id, server_id, "edit", AccessLevel::Edit),
            )
            .await
            .map_err(|_| internal())?,
        );
        let can_manage_access = allowed(
            RbacStore::authorize(
                tx,
                &mcp_authz_req(user_id, server_id, "admin", AccessLevel::Admin),
            )
            .await
            .map_err(|_| internal())?,
        );
        return Ok(Some(McpAccess {
            owner_user_id,
            can_view,
            can_edit,
            can_manage_access,
        }));
    }

    // Standard workspace member: active membership + L5 `resource_grants` (user / org ancestor /
    // tenant). This is the only path a member without custom roles can ever see a shared server.
    let active_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
          WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
    )
    .bind(tenant_uuid)
    .bind(user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if !active_member {
        return Ok(None);
    }
    let user_units = OrgUnitStore::user_org_unit_ancestors(tx, user_id)
        .await
        .map_err(|_| internal())?;
    let levels: Vec<String> = sqlx::query_scalar(
        "SELECT access_level FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'mcp_server' AND resource_id = $2 \
           AND ((principal_kind = 'user' AND principal_id = $3) \
                OR principal_kind = 'tenant' \
                OR (principal_kind = 'org_unit' AND principal_id = ANY($4)))",
    )
    .bind(tenant_uuid)
    .bind(server_id)
    .bind(user_id.as_uuid())
    .bind(user_units)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if levels.is_empty() {
        return Ok(None);
    }
    let can_edit = levels
        .iter()
        .any(|level| matches!(level.as_str(), "edit" | "admin"));
    let can_manage_access = levels.iter().any(|level| level == "admin");
    Ok(Some(McpAccess {
        owner_user_id,
        can_view: true,
        can_edit,
        can_manage_access,
    }))
}

/// Requires at least `required` access; hides invisible servers behind `404` and reports `403`
/// only when the caller may read the server but not perform the requested action.
pub(crate) async fn require_mcp_access(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    server_id: Uuid,
    required: AccessLevel,
) -> Result<McpAccess, ApiError> {
    let Some(access) = evaluate_mcp_access(tx, user_id, server_id).await? else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let ok = match required {
        AccessLevel::View => access.can_view,
        AccessLevel::Edit => access.can_edit,
        AccessLevel::Admin => access.can_manage_access,
    };
    if !ok {
        return Err(ApiError::new(if access.can_view {
            ErrorCode::PermissionDenied
        } else {
            ErrorCode::NotFound
        }));
    }
    Ok(access)
}

/// Every MCP server the caller can view. Used by `GET /v1/mcp/servers` and tool resolution.
pub(crate) async fn visible_mcp_server_ids(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<Vec<Uuid>, ApiError> {
    let candidates: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM mcp_servers ORDER BY id DESC LIMIT 500")
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
    let mut visible = Vec::with_capacity(candidates.len());
    for id in candidates {
        if evaluate_mcp_access(tx, user_id, id)
            .await?
            .is_some_and(|access| access.can_view)
        {
            visible.push(id);
        }
    }
    Ok(visible)
}

/// Effective tenant MCP governance policy. A missing row means the safe defaults below.
#[derive(Debug, Clone)]
pub(crate) struct McpPolicy {
    pub allow_personal_servers: bool,
    pub require_approval_for_writes: bool,
    pub allow_shared_delegation: bool,
    pub allowed_origins: Vec<String>,
    /// Built-in catalog entries an admin switched off for the whole tenant.
    pub disabled_catalog_ids: Vec<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub updated_by: Option<Uuid>,
}

impl Default for McpPolicy {
    fn default() -> Self {
        Self {
            allow_personal_servers: true,
            require_approval_for_writes: true,
            allow_shared_delegation: false,
            allowed_origins: Vec::new(),
            disabled_catalog_ids: Vec::new(),
            updated_at: None,
            updated_by: None,
        }
    }
}

pub(crate) async fn load_mcp_policy(tx: &mut TenantTx<'_>) -> Result<McpPolicy, ApiError> {
    type Row = (
        bool,
        bool,
        bool,
        Vec<String>,
        Vec<String>,
        Option<Uuid>,
        DateTime<Utc>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT allow_personal_servers, require_approval_for_writes, allow_shared_delegation, \
                allowed_origins, disabled_catalog_ids, updated_by, updated_at \
         FROM tenant_mcp_policies WHERE tenant_id = $1",
    )
    .bind(tx.tenant_id().as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(match row {
        Some((
            allow_personal_servers,
            require_approval_for_writes,
            allow_shared_delegation,
            allowed_origins,
            disabled_catalog_ids,
            updated_by,
            updated_at,
        )) => McpPolicy {
            allow_personal_servers,
            require_approval_for_writes,
            allow_shared_delegation,
            allowed_origins,
            disabled_catalog_ids,
            updated_at: Some(updated_at),
            updated_by,
        },
        None => McpPolicy::default(),
    })
}

/// Returns the lowercased `scheme://authority` origin of an endpoint, if it has one.
#[must_use]
pub(crate) fn endpoint_origin(endpoint: &str) -> Option<String> {
    let uri = endpoint.trim().parse::<Uri>().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let authority = uri.authority()?.as_str().to_ascii_lowercase();
    Some(format!("{scheme}://{authority}"))
}

/// Empty allowlist = any public origin is allowed; otherwise the endpoint origin must match.
#[must_use]
pub(crate) fn endpoint_allowed_by_policy(endpoint: &str, allowed_origins: &[String]) -> bool {
    if allowed_origins.is_empty() {
        return true;
    }
    let Some(origin) = endpoint_origin(endpoint) else {
        return false;
    };
    allowed_origins.iter().any(|allowed| {
        let normalized = allowed.trim().trim_end_matches('/').to_ascii_lowercase();
        !normalized.is_empty() && normalized == origin
    })
}

pub(crate) async fn is_tenant_admin(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<bool, ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role_slug FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if matches!(role.as_deref(), Some("owner" | "admin")) {
        return Ok(true);
    }
    let capabilities = RbacStore::compute_capabilities(tx, user_id)
        .await
        .map_err(|_| internal())?;
    Ok(capabilities.permissions.iter().any(|permission| {
        matches!(
            permission.as_str(),
            "tenant.admin" | "mcp.admin" | "mcp.write" | "sso.write" | "users.manage"
        )
    }))
}

// -----------------------------------------------------------------------------
// DTOs (kept here: `dto.rs` is already large and these belong to this feature)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpShareDirectoryEntryDto {
    pub kind: String,
    pub id: Uuid,
    pub label: String,
    #[serde(default)]
    pub secondary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpShareDirectoryResponse {
    pub data: Vec<McpShareDirectoryEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpGrantDto {
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub access_level: String,
    pub label: String,
    #[serde(default)]
    pub email: Option<String>,
    pub is_owner: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpGrantsResponse {
    pub owner_user_id: Option<Uuid>,
    pub tenant_id: Uuid,
    pub data: Vec<McpGrantDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpsertMcpGrantRequest {
    pub principal_kind: String,
    #[serde(default)]
    pub principal_id: Option<Uuid>,
    #[serde(default)]
    pub email: Option<String>,
    pub access_level: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpPolicyDto {
    pub allow_personal_servers: bool,
    pub require_approval_for_writes: bool,
    pub allow_shared_delegation: bool,
    pub allowed_origins: Vec<String>,
    #[serde(default)]
    pub disabled_catalog_ids: Vec<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub updated_by: Option<Uuid>,
    pub can_manage_policy: bool,
}

impl McpPolicyDto {
    fn from_policy(policy: McpPolicy, can_manage_policy: bool) -> Self {
        Self {
            allow_personal_servers: policy.allow_personal_servers,
            require_approval_for_writes: policy.require_approval_for_writes,
            allow_shared_delegation: policy.allow_shared_delegation,
            allowed_origins: policy.allowed_origins,
            disabled_catalog_ids: policy.disabled_catalog_ids,
            updated_at: policy.updated_at.map(format_iso_utc),
            updated_by: policy.updated_by,
            can_manage_policy,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateMcpPolicyRequest {
    #[serde(default)]
    pub allow_personal_servers: Option<bool>,
    #[serde(default)]
    pub require_approval_for_writes: Option<bool>,
    #[serde(default)]
    pub allow_shared_delegation: Option<bool>,
    #[serde(default)]
    pub allowed_origins: Option<Vec<String>>,
    #[serde(default)]
    pub disabled_catalog_ids: Option<Vec<String>>,
}

fn parse_level(value: &str) -> Option<AccessLevel> {
    match value {
        "view" => Some(AccessLevel::View),
        "edit" => Some(AccessLevel::Edit),
        "admin" => Some(AccessLevel::Admin),
        _ => None,
    }
}

fn parse_principal_kind(value: &str) -> Option<PrincipalKind> {
    match value {
        "user" => Some(PrincipalKind::User),
        "org_unit" => Some(PrincipalKind::OrgUnit),
        "tenant" => Some(PrincipalKind::Tenant),
        _ => None,
    }
}

fn valid_origin(value: &str) -> bool {
    let trimmed = value.trim().trim_end_matches('/');
    endpoint_origin(trimmed).is_some_and(|origin| {
        origin.starts_with("https://") && trimmed.eq_ignore_ascii_case(&origin)
    })
}

// -----------------------------------------------------------------------------
// Handlers
// -----------------------------------------------------------------------------

#[utoipa::path(
    get, path = "/v1/mcp/servers/{id}/share-directory", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpShareDirectoryResponse), (status = 401), (status = 403), (status = 404))
)]
async fn list_mcp_share_directory(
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
        let tenant_uuid = principal.tenant_id.as_uuid();
        let users: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT u.id, u.display_name, u.email FROM users u \
             JOIN tenant_memberships tm ON tm.user_id = u.id \
             WHERE tm.tenant_id = $1 AND tm.status = 'active' \
             ORDER BY u.display_name ASC, u.email ASC LIMIT 200",
        )
        .bind(tenant_uuid)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let units: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM org_units WHERE tenant_id = $1 ORDER BY name ASC LIMIT 200",
        )
        .bind(tenant_uuid)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let mut data = Vec::with_capacity(users.len().saturating_add(units.len()));
        for (uid, display_name, email) in users {
            let label = if display_name.trim().is_empty() {
                email.clone()
            } else {
                display_name
            };
            data.push(McpShareDirectoryEntryDto {
                kind: "user".to_owned(),
                id: uid,
                label,
                secondary: Some(email),
            });
        }
        for (unit_id, name) in units {
            data.push(McpShareDirectoryEntryDto {
                kind: "org_unit".to_owned(),
                id: unit_id,
                label: name,
                secondary: Some("Group".to_owned()),
            });
        }
        Ok(Json(McpShareDirectoryResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/mcp/servers/{id}/grants", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpGrantsResponse), (status = 401), (status = 404))
)]
async fn list_mcp_grants(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access = require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let tenant_uuid = principal.tenant_id.as_uuid();
        type GrantJoinRow = (
            String,
            Uuid,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<GrantJoinRow> = sqlx::query_as(
            "SELECT g.principal_kind, g.principal_id, g.access_level, \
                    u.display_name, u.email, ou.name \
             FROM resource_grants g \
             LEFT JOIN users u ON g.principal_kind = 'user' AND u.id = g.principal_id \
             LEFT JOIN org_units ou ON g.principal_kind = 'org_unit' \
               AND ou.tenant_id = g.tenant_id AND ou.id = g.principal_id \
             WHERE g.tenant_id = $1 AND g.resource_kind = 'mcp_server' AND g.resource_id = $2 \
             ORDER BY CASE g.principal_kind WHEN 'user' THEN 0 WHEN 'org_unit' THEN 1 ELSE 2 END, \
                      g.created_at ASC",
        )
        .bind(tenant_uuid)
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let mut data = Vec::with_capacity(rows.len().saturating_add(1));
        let mut has_owner = false;
        for (kind, pid, level, user_name, user_email, unit_name) in rows {
            let is_owner = kind == "user" && Some(pid) == access.owner_user_id;
            if is_owner {
                has_owner = true;
            }
            let label = match kind.as_str() {
                "user" => user_name
                    .filter(|value| !value.trim().is_empty())
                    .or_else(|| user_email.clone())
                    .unwrap_or_else(|| "Workspace member".to_owned()),
                "org_unit" => unit_name.unwrap_or_else(|| "Group".to_owned()),
                _ => "Everyone in workspace".to_owned(),
            };
            data.push(McpGrantDto {
                principal_kind: kind,
                principal_id: pid,
                access_level: level,
                label,
                email: user_email,
                is_owner,
            });
        }
        if !has_owner && let Some(owner_id) = access.owner_user_id {
            let owner: Option<(String, String)> =
                sqlx::query_as("SELECT display_name, email FROM users WHERE id = $1")
                    .bind(owner_id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            if let Some((name, email)) = owner {
                data.insert(
                    0,
                    McpGrantDto {
                        principal_kind: "user".to_owned(),
                        principal_id: owner_id,
                        access_level: "admin".to_owned(),
                        label: if name.trim().is_empty() {
                            email.clone()
                        } else {
                            name
                        },
                        email: Some(email),
                        is_owner: true,
                    },
                );
            }
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpGrantsResponse {
            owner_user_id: access.owner_user_id,
            tenant_id: tenant_uuid,
            data,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/grants", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertMcpGrantRequest,
    responses((status = 200, body = McpGrantDto), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn upsert_mcp_grant(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertMcpGrantRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let Some(kind) = parse_principal_kind(&body.principal_kind) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let Some(level) = parse_level(&body.access_level) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let access = require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        let tenant_uuid = principal.tenant_id.as_uuid();

        let (target_id, label, email_out) = match kind {
            PrincipalKind::Tenant => (tenant_uuid, "Everyone in workspace".to_owned(), None),
            PrincipalKind::OrgUnit => {
                let unit_id = body
                    .principal_id
                    .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
                let name: Option<String> = sqlx::query_scalar(
                    "SELECT name FROM org_units WHERE tenant_id = $1 AND id = $2",
                )
                .bind(tenant_uuid)
                .bind(unit_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
                let Some(name) = name else {
                    return Err(ApiError::new(ErrorCode::NotFound));
                };
                (unit_id, name, None)
            }
            PrincipalKind::User => {
                let row: Option<(Uuid, String, String)> = if let Some(uid) = body.principal_id {
                    sqlx::query_as(
                        "SELECT u.id, u.display_name, u.email FROM users u \
                         JOIN tenant_memberships tm ON tm.user_id = u.id \
                         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND u.id = $2",
                    )
                    .bind(tenant_uuid)
                    .bind(uid)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?
                } else if let Some(email) = body.email.as_deref().map(str::trim)
                    && !email.is_empty()
                {
                    sqlx::query_as(
                        "SELECT u.id, u.display_name, u.email FROM users u \
                         JOIN tenant_memberships tm ON tm.user_id = u.id \
                         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND lower(u.email) = lower($2)",
                    )
                    .bind(tenant_uuid)
                    .bind(email)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?
                } else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                };
                let Some((uid, name, email)) = row else {
                    return Err(ApiError::new(ErrorCode::NotFound));
                };
                let label = if name.trim().is_empty() {
                    email.clone()
                } else {
                    name
                };
                (uid, label, Some(email))
            }
        };

        RbacStore::upsert_resource_grant(&mut tx, "mcp_server", id, kind, target_id, level)
            .await
            .map_err(|_| internal())?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.grant.upserted".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({
                    "principalKind": body.principal_kind,
                    "principalId": target_id,
                    "accessLevel": body.access_level,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(Json(McpGrantDto {
            principal_kind: body.principal_kind,
            principal_id: target_id,
            access_level: body.access_level,
            label,
            email: email_out,
            is_owner: matches!(kind, PrincipalKind::User)
                && Some(target_id) == access.owner_user_id,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/mcp/servers/{id}/grants/{principal_id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("principal_id" = Uuid, Path)),
    responses((status = 204), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn delete_mcp_grant(
    State(state): State<AppState>,
    Path((id, principal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access = require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        // Revoking the owner would orphan the server: nobody could administer it again.
        if Some(principal_id) == access.owner_user_id {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let deleted = sqlx::query(
            "DELETE FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'mcp_server' \
               AND resource_id = $2 AND principal_id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if deleted == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.grant.deleted".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({ "principalId": principal_id }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/mcp/policy", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = McpPolicyDto), (status = 401))
)]
async fn get_workspace_policy(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let policy = load_mcp_policy(&mut tx).await?;
        let can_manage = is_tenant_admin(&mut tx, principal.user_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpPolicyDto::from_policy(policy, can_manage)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/mcp-policy", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = McpPolicyDto), (status = 401), (status = 403))
)]
async fn get_admin_policy(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let policy = load_mcp_policy(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpPolicyDto::from_policy(policy, true)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/admin/mcp-policy", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UpdateMcpPolicyRequest,
    responses((status = 200, body = McpPolicyDto), (status = 400), (status = 401), (status = 403))
)]
async fn update_admin_policy(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateMcpPolicyRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if let Some(origins) = &body.allowed_origins
            && (origins.len() > 50 || origins.iter().any(|origin| !valid_origin(origin)))
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let current = load_mcp_policy(&mut tx).await?;
        let origins = body
            .allowed_origins
            .unwrap_or(current.allowed_origins)
            .into_iter()
            .map(|origin| origin.trim().trim_end_matches('/').to_ascii_lowercase())
            .collect::<Vec<_>>();
        let disabled_catalog_ids = body
            .disabled_catalog_ids
            .unwrap_or(current.disabled_catalog_ids)
            .into_iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>();
        sqlx::query(
            "INSERT INTO tenant_mcp_policies \
               (tenant_id, allow_personal_servers, require_approval_for_writes, \
                allow_shared_delegation, allowed_origins, disabled_catalog_ids, updated_by, \
                updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               allow_personal_servers = EXCLUDED.allow_personal_servers, \
               require_approval_for_writes = EXCLUDED.require_approval_for_writes, \
               allow_shared_delegation = EXCLUDED.allow_shared_delegation, \
               allowed_origins = EXCLUDED.allowed_origins, \
               disabled_catalog_ids = EXCLUDED.disabled_catalog_ids, \
               updated_by = EXCLUDED.updated_by, \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(
            body.allow_personal_servers
                .unwrap_or(current.allow_personal_servers),
        )
        .bind(
            body.require_approval_for_writes
                .unwrap_or(current.require_approval_for_writes),
        )
        .bind(
            body.allow_shared_delegation
                .unwrap_or(current.allow_shared_delegation),
        )
        .bind(&origins)
        .bind(&disabled_catalog_ids)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.policy.updated".to_owned(),
                resource_kind: "tenant".to_owned(),
                resource_id: Some(principal.tenant_id.as_uuid()),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({
                    "allowedOrigins": origins,
                    "disabledCatalogIds": disabled_catalog_ids,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let policy = load_mcp_policy(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpPolicyDto::from_policy(policy, true)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_workspace_policy))
        .routes(routes!(list_mcp_share_directory))
        .routes(routes!(list_mcp_grants, upsert_mcp_grant))
        .routes(routes!(delete_mcp_grant))
        .routes(routes!(get_admin_policy, update_admin_policy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_allowlist_is_strict_when_non_empty() {
        let allowed = vec!["https://allowed.example".to_owned()];
        assert!(endpoint_allowed_by_policy(
            "https://allowed.example/mcp",
            &allowed
        ));
        assert!(endpoint_allowed_by_policy(
            "https://ALLOWED.example/mcp",
            &allowed
        ));
        assert!(!endpoint_allowed_by_policy(
            "https://evil.example/mcp",
            &allowed
        ));
        assert!(!endpoint_allowed_by_policy(
            "https://allowed.example.evil.com/mcp",
            &allowed
        ));
    }

    #[test]
    fn empty_allowlist_accepts_any_public_origin() {
        assert!(endpoint_allowed_by_policy("https://any.example/mcp", &[]));
    }

    #[test]
    fn policy_origins_require_https() {
        assert!(valid_origin("https://allowed.example"));
        assert!(!valid_origin("http://allowed.example"));
        assert!(!valid_origin("https://allowed.example/path"));
    }
}
