//! Vertical routes for Email/SSO Auth, SCIM 2.0, and Admin Governance (Slice P2-A).
//!
//! Every tenant-scoped read and write runs inside `&mut TenantTx`, so FORCE RLS isolates a
//! tenant even when a caller supplies another tenant's identifier. Authentication delegates to
//! `crate::routes::authenticate`, which enforces strict Cookie/Bearer precedence and Origin CSRF.

use agents_auth::csrf::{COOKIE_NAME, DEV_COOKIE_NAME};
use agents_auth::password::verify_password;
use agents_auth::sessions::{Principal, SessionService};
use agents_core::authz::AuthzDecision;
use agents_core::enterprise_auth::{ScimAction, ScimPatchRequest, validate_scim_patch};
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, RbacStore};
use agents_db::{DbError, DbPool, TenantTx};
use agents_kernel::{ApiError, ErrorCode, FieldError, SessionId, TenantId, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;
use crate::routes::authenticate;

/// 30 days, the lifetime of a `__Host-` cookie session.
const COOKIE_MAX_AGE: u64 = 2_592_000;

// ---------------------------------------------------------------------------
// Wire types. Every type crossing HTTP uses camelCase and rejects unknown fields.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LoginRequest {
    email: String,
    password: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LoginResponse {
    user_id: UserId,
    tenant_id: TenantId,
    display_name: String,
    session_id: SessionId,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OkResponse {
    ok: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SsoDiscoverRequest {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    domain: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SsoDiscoveryResponse {
    mode: String,
    provider_id: Option<Uuid>,
    issuer_url: Option<String>,
    client_id: Option<String>,
    start_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdminUserRow {
    user_id: UserId,
    email: String,
    display_name: String,
    role_slug: String,
    status: String,
    authz_epoch: i32,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RoleRow {
    id: Uuid,
    slug: String,
    name: String,
    permissions: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRoleRequest {
    slug: String,
    name: String,
    permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OrgUnitRow {
    id: Uuid,
    name: String,
    parent_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateOrgUnitRequest {
    name: String,
    parent_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListResponse<T> {
    data: Vec<T>,
    next_cursor: Option<String>,
}

impl<T> ListResponse<T> {
    fn of(data: Vec<T>) -> Self {
        Self {
            data,
            next_cursor: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Shared guards, audit helper, and cookie header builder.
// ---------------------------------------------------------------------------

/// Authenticates a request and returns a cloned pool handle for the session mutations that follow.
async fn authenticated(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<(Principal, DbPool), ApiError> {
    let principal = authenticate(state, method, uri, headers).await?;
    let pool = state
        .db
        .clone()
        .ok_or_else(|| ApiError::new(ErrorCode::Unavailable))?;
    Ok((principal, pool))
}

/// Opens a tenant transaction and passes the 5-layer authorization gate for a tenant-level
/// admin action. Both deny variants map to 403: there is no existence leak on a tenant resource.
async fn admin_tx<'a>(
    pool: &'a DbPool,
    principal: &Principal,
    feature_key: &str,
    permission: &str,
) -> Result<TenantTx<'a>, ApiError> {
    let mut tx = pool
        .begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let decision = RbacStore::authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: feature_key.to_owned(),
            permission: permission.to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: principal.tenant_id.as_uuid(),
            required_level: AccessLevel::Admin,
            target_org_unit_id: None,
        },
    )
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    match decision {
        AuthzDecision::Allow => Ok(tx),
        AuthzDecision::DenyForbidden | AuthzDecision::DenyNotFound => {
            Err(ApiError::new(ErrorCode::PermissionDenied))
        }
    }
}

/// Appends one opaque audit event in its own tenant transaction.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the fixed AuditStore::record input plus the tenant and caller identity"
)]
async fn append_audit(
    pool: &DbPool,
    tenant_id: TenantId,
    actor: UserId,
    action: &str,
    resource_kind: &str,
    resource_id: Option<Uuid>,
    req_id: &str,
) -> Result<(), ApiError> {
    let mut tx = pool
        .begin_tenant(tenant_id, Some(actor))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    AuditStore::record(
        &mut tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: action.to_owned(),
            resource_kind: resource_kind.to_owned(),
            resource_id,
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: req_id.to_owned(),
            metadata: serde_json::json!({}),
        },
    )
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

fn cookie_headers(token: Option<&str>, dev_insecure_cookie: bool) -> Result<HeaderMap, ApiError> {
    let value = if dev_insecure_cookie {
        match token {
            Some(token) => format!(
                "{DEV_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={COOKIE_MAX_AGE}"
            ),
            None => format!("{DEV_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"),
        }
    } else {
        match token {
            Some(token) => format!(
                "{COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={COOKIE_MAX_AGE}"
            ),
            None => format!("{COOKIE_NAME}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"),
        }
    };
    let mut headers = HeaderMap::new();
    let header_value =
        HeaderValue::from_str(&value).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    headers.insert(header::SET_COOKIE, header_value);
    Ok(headers)
}

// ---------------------------------------------------------------------------
// Email / SSO authentication.
// ---------------------------------------------------------------------------

/// Fixed Argon2id dummy hash evaluated on email/hash misses so login timing does not enumerate users.
const DUMMY_ARGON2_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRmb3JkdW1teQ$7k2y3k4m5n6p7q8r9s0t1u2v3w4x5y6z7a8b9c0d1e2";

#[utoipa::path(
    post,
    path = "/v1/auth/login",
    tag = "auth",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Cookie session issued for an active tenant member", body = LoginResponse),
        (status = 401, description = "Invalid email or password")
    )
)]
async fn login(State(state): State<AppState>, Json(body): Json<LoginRequest>) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let row = match pool.lookup_user_for_signin(&body.email).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            let _ = verify_password(&body.password, DUMMY_ARGON2_HASH).await;
            return ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id);
        }
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some(stored_hash) = row.password_hash.as_deref() else {
        let _ = verify_password(&body.password, DUMMY_ARGON2_HASH).await;
        return ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id);
    };
    // verify_password already offloads Argon2id to spawn_blocking behind a permit semaphore.
    let valid = match verify_password(&body.password, stored_hash).await {
        Ok(valid) => valid,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if !valid {
        return ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id);
    }
    // A tenant that requires enterprise SSO must never accept a password session, even when the
    // user's password is correct. The policy is checked only after verification so a wrong password
    // cannot be used to probe another tenant's sign-in policy.
    match pool.lookup_tenant_auth_policy(row.default_tenant_id).await {
        Ok((true, _)) => {
            return ApiError::new(ErrorCode::PermissionDenied)
                .message("This workspace requires enterprise single sign-on.")
                .into_response(&req_id);
        }
        Ok((false, _)) => {}
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }

    let (session_id, cookie) =
        match SessionService::issue_cookie_session(pool, row.default_tenant_id, row.user_id, "web")
            .await
        {
            Ok(issued) => issued,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
    if append_audit(
        pool,
        row.default_tenant_id,
        row.user_id,
        "auth.login",
        "session",
        Some(session_id.as_uuid()),
        &req_id,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    // Auto-claim any pending Prism email invites addressed to this user's email.
    crate::routes_prisms_billing::prism_grants::claim_pending_prism_invites(
        pool,
        row.default_tenant_id,
        row.user_id,
        &body.email,
    )
    .await;
    let headers = match cookie_headers(Some(&cookie), state.dev_insecure_cookie) {
        Ok(headers) => headers,
        Err(error) => return error.into_response(&req_id),
    };
    (
        StatusCode::OK,
        headers,
        Json(LoginResponse {
            user_id: row.user_id,
            tenant_id: row.default_tenant_id,
            display_name: row.display_name,
            session_id,
        }),
    )
        .into_response()
}

#[utoipa::path(
    post,
    path = "/v1/auth/logout",
    tag = "auth",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Session family revoked and cookie cleared", body = OkResponse),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "CSRF origin rejected for a cookie mutation")
    )
)]
async fn logout(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let mut tx = match pool
        .begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
    {
        Ok(tx) => tx,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let now: DateTime<Utc> = Utc::now();
    if sqlx::query(
        "UPDATE user_sessions \
         SET family_revoked_at = COALESCE(family_revoked_at, $1), updated_at = $1 \
         WHERE tenant_id = $2 AND id = $3",
    )
    .bind(now)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.session_id.as_uuid())
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if AuditStore::record(
        &mut tx,
        &AuditRecordInput {
            actor_user_id: Some(principal.user_id),
            action: "auth.logout".to_owned(),
            resource_kind: "session".to_owned(),
            resource_id: Some(principal.session_id.as_uuid()),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: req_id.clone(),
            metadata: serde_json::json!({}),
        },
    )
    .await
    .is_err()
        || tx.commit().await.is_err()
        || pool
            .revoke_session_lookups(principal.session_id)
            .await
            .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    let headers = match cookie_headers(None, state.dev_insecure_cookie) {
        Ok(headers) => headers,
        Err(error) => return error.into_response(&req_id),
    };
    (StatusCode::OK, headers, Json(OkResponse { ok: true })).into_response()
}

#[utoipa::path(
    post,
    path = "/v1/auth/sso/discover",
    tag = "auth",
    request_body = SsoDiscoverRequest,
    responses(
        (status = 200, description = "Verified IdP route or password fallback", body = SsoDiscoveryResponse)
    )
)]
async fn discover_sso(
    State(state): State<AppState>,
    Json(body): Json<SsoDiscoverRequest>,
) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let domain = discovery_domain(&body);
    let route = match domain.as_deref() {
        Some(domain) => match pool.lookup_verified_idp_by_domain(domain).await {
            Ok(route) => route,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        },
        None => None,
    };
    // `saml` is not implemented yet: only an OIDC provider may be advertised, and the start path
    // always names the domain so the browser never has to send the full work email again.
    let discovery = match (route, domain) {
        (Some(route), Some(domain)) if route.kind == "oidc" => SsoDiscoveryResponse {
            mode: "oidc".to_owned(),
            provider_id: Some(route.provider_id),
            issuer_url: Some(route.issuer_url),
            client_id: Some(route.client_id),
            start_path: Some(format!("/v1/auth/sso/start?domain={domain}")),
        },
        _ => SsoDiscoveryResponse {
            mode: "password".to_owned(),
            provider_id: None,
            issuer_url: None,
            client_id: None,
            start_path: None,
        },
    };
    Json(discovery).into_response()
}

/// Accepts a full work email or a bare domain and returns a normalized lowercase domain.
fn discovery_domain(body: &SsoDiscoverRequest) -> Option<String> {
    let raw = body
        .domain
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or(body.email.as_deref())?;
    let trimmed = raw.trim().trim_start_matches('@');
    let domain = trimmed
        .rsplit_once('@')
        .map_or(trimmed, |(_, domain)| domain)
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let valid = domain.len() >= 3
        && domain.len() <= 253
        && domain
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.'));
    valid.then_some(domain)
}

// ---------------------------------------------------------------------------
// Admin governance: users, roles, and org units.
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/admin/users",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Tenant-isolated membership and identity rows", body = ListResponse<AdminUserRow>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required")
    )
)]
async fn list_admin_users(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let mut tx = match admin_tx(&pool, &principal, "admin", "users.read").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let rows: Vec<(Uuid, String, String, String, String, i32)> = match sqlx::query_as(
        "SELECT m.user_id, u.email, u.display_name, m.role_slug, m.status, m.authz_epoch \
         FROM tenant_memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.tenant_id = $1 ORDER BY m.created_at, m.id",
    )
    .bind(principal.tenant_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    {
        Ok(rows) => rows,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    let data = rows
        .into_iter()
        .map(
            |(user_id, email, display_name, role_slug, status, authz_epoch)| AdminUserRow {
                user_id: UserId::from_uuid(user_id),
                email,
                display_name,
                role_slug,
                status,
                authz_epoch,
            },
        )
        .collect();
    Json(ListResponse::of(data)).into_response()
}

#[utoipa::path(
    post,
    path = "/v1/admin/users/{id}/offboard",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "User UUID to offboard from the caller's tenant")),
    responses(
        (status = 200, description = "Membership offboarded and every session family revoked", body = OkResponse),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required"),
        (status = 404, description = "User is not a member of this tenant")
    )
)]
async fn offboard_admin_user(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let mut tx = match admin_tx(&pool, &principal, "admin", "users.write").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let member = match sqlx::query_scalar::<_, Uuid>(
        "SELECT user_id FROM tenant_memberships WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(member) => member,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if member.is_none() {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }

    // Marks the membership offboarded, bumps authz_epoch, revokes all session families, and
    // purges every pre-tenant lookup so the target's live tokens stop working immediately.
    let target = UserId::from_uuid(id);
    if SessionService::offboard_user(&pool, principal.tenant_id, target)
        .await
        .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if append_audit(
        &pool,
        principal.tenant_id,
        principal.user_id,
        "admin.user.offboard",
        "user",
        Some(id),
        &req_id,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    Json(OkResponse { ok: true }).into_response()
}

#[utoipa::path(
    get,
    path = "/v1/admin/roles",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Tenant-isolated custom roles", body = ListResponse<RoleRow>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required")
    )
)]
async fn list_admin_roles(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let mut tx = match admin_tx(&pool, &principal, "admin", "roles.read").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let rows: Vec<(Uuid, String, String, Vec<String>)> = match sqlx::query_as(
        "SELECT id, slug, name, permissions FROM org_roles \
         WHERE tenant_id = $1 ORDER BY created_at, id",
    )
    .bind(principal.tenant_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    {
        Ok(rows) => rows,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    let data = rows
        .into_iter()
        .map(|(id, slug, name, permissions)| RoleRow {
            id,
            slug,
            name,
            permissions,
        })
        .collect();
    Json(ListResponse::of(data)).into_response()
}

#[utoipa::path(
    post,
    path = "/v1/admin/roles",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateRoleRequest,
    responses(
        (status = 201, description = "Custom role created", body = RoleRow),
        (status = 400, description = "Invalid role fields", body = agents_kernel::api_error::ApiErrorEnvelope),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required"),
        (status = 409, description = "Role slug already exists in this tenant")
    )
)]
async fn create_admin_role(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateRoleRequest>,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let slug = body.slug.trim();
    let name = body.name.trim();
    let mut errors = Vec::new();
    if slug.is_empty() || slug.len() > 64 {
        errors.push(FieldError::new(
            "slug",
            "invalid_value",
            "The role slug must contain 1 to 64 characters.",
        ));
    }
    if name.is_empty() || name.len() > 120 {
        errors.push(FieldError::new(
            "name",
            "invalid_value",
            "The role name must contain 1 to 120 characters.",
        ));
    }
    if !errors.is_empty() {
        return ApiError::invalid(errors).into_response(&req_id);
    }
    let mut tx = match admin_tx(&pool, &principal, "admin", "roles.write").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let id = match RbacStore::create_role(&mut tx, slug, name, &body.permissions).await {
        Ok(id) => id,
        Err(DbError::Sqlx(error)) if is_unique_violation(&error) => {
            return ApiError::new(ErrorCode::Conflict).into_response(&req_id);
        }
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    (
        StatusCode::CREATED,
        Json(RoleRow {
            id,
            slug: slug.to_owned(),
            name: name.to_owned(),
            permissions: body.permissions,
        }),
    )
        .into_response()
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.is_unique_violation())
}

fn is_fk_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.is_foreign_key_violation())
}

#[utoipa::path(
    get,
    path = "/v1/admin/org-units",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Tenant-isolated organization units", body = ListResponse<OrgUnitRow>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required")
    )
)]
async fn list_admin_org_units(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let mut tx = match admin_tx(&pool, &principal, "admin", "org_units.read").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let rows: Vec<(Uuid, String, Option<Uuid>)> = match sqlx::query_as(
        "SELECT id, name, parent_id FROM org_units WHERE tenant_id = $1 ORDER BY created_at, id",
    )
    .bind(principal.tenant_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    {
        Ok(rows) => rows,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    let data = rows
        .into_iter()
        .map(|(id, name, parent_id)| OrgUnitRow {
            id,
            name,
            parent_id,
        })
        .collect();
    Json(ListResponse::of(data)).into_response()
}

#[utoipa::path(
    post,
    path = "/v1/admin/org-units",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateOrgUnitRequest,
    responses(
        (status = 201, description = "Organization unit created with its closure edges", body = OrgUnitRow),
        (status = 400, description = "Invalid unit fields or unknown parent", body = agents_kernel::api_error::ApiErrorEnvelope),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required")
    )
)]
async fn create_admin_org_unit(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateOrgUnitRequest>,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let name = body.name.trim();
    if name.is_empty() || name.len() > 120 {
        return ApiError::invalid(vec![FieldError::new(
            "name",
            "invalid_value",
            "The unit name must contain 1 to 120 characters.",
        )])
        .into_response(&req_id);
    }
    let mut tx = match admin_tx(&pool, &principal, "admin", "org_units.write").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let id = match OrgUnitStore::create_org_unit(&mut tx, body.parent_id, name).await {
        Ok(id) => id,
        Err(DbError::Sqlx(error)) if is_fk_violation(&error) => {
            return ApiError::invalid(vec![FieldError::new(
                "parentId",
                "not_found",
                "The parent organization unit does not exist in this tenant.",
            )])
            .into_response(&req_id);
        }
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    (
        StatusCode::CREATED,
        Json(OrgUnitRow {
            id,
            name: name.to_owned(),
            parent_id: body.parent_id,
        }),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// SCIM 2.0.
// ---------------------------------------------------------------------------

#[utoipa::path(
    patch,
    path = "/v1/scim/v2/Users/{id}",
    tag = "scim",
    security(("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "SCIM user UUID inside the caller's tenant")),
    responses(
        (status = 200, description = "SCIM PATCH applied; active=false immediately offboards the user", body = OkResponse),
        (status = 400, description = "SCIM PATCH failed validation", body = agents_kernel::api_error::ApiErrorEnvelope),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Admin permission required"),
        (status = 404, description = "User is not a member of this tenant")
    )
)]
async fn scim_patch_user(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let req_id = request_id::current();
    let (principal, pool) = match authenticated(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(error) => return error.into_response(&req_id),
    };
    let mut tx = match admin_tx(&pool, &principal, "scim", "scim.write").await {
        Ok(tx) => tx,
        Err(error) => return error.into_response(&req_id),
    };
    let member = match sqlx::query_scalar::<_, Uuid>(
        "SELECT user_id FROM tenant_memberships WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(member) => member,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if member.is_none() {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }

    let action = match validate_scim_patch(ScimPatchRequest {
        token_tenant_id: principal.tenant_id,
        target_tenant_id: principal.tenant_id,
        body: &body,
    }) {
        Ok(action) => action,
        Err(field_error) => return ApiError::invalid(vec![field_error]).into_response(&req_id),
    };
    if matches!(action, ScimAction::Offboard { .. }) {
        let target = UserId::from_uuid(id);
        if SessionService::offboard_user(&pool, principal.tenant_id, target)
            .await
            .is_err()
        {
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
        if append_audit(
            &pool,
            principal.tenant_id,
            principal.user_id,
            "scim.user.offboard",
            "user",
            Some(id),
            &req_id,
        )
        .await
        .is_err()
        {
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
    }
    Json(OkResponse { ok: true }).into_response()
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(login))
        .routes(routes!(logout))
        .routes(routes!(discover_sso))
        .routes(routes!(list_admin_users))
        .routes(routes!(offboard_admin_user))
        .routes(routes!(list_admin_roles))
        .routes(routes!(create_admin_role))
        .routes(routes!(list_admin_org_units))
        .routes(routes!(create_admin_org_unit))
        .routes(routes!(scim_patch_user))
}
