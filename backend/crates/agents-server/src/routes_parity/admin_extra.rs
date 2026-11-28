//! Admin-only invite, live five-layer access check, and SSO identity-provider CRUD.

use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_db::{DbPool, TenantTx};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    AccessCheckRequest, AccessCheckResponse, CreateIdentityProviderRequest, IdentityProviderDto,
    IdentityProvidersPage, InviteUserRequest, InvitedUserDto,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::authenticate;
use crate::routes_workspace::common::ApiResult;

type ProviderRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Vec<String>,
    Option<String>,
    Option<String>,
    bool,
    DateTime<Utc>,
);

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

/// Opens a tenant transaction and passes the caller's own admin gate. Both deny variants become
/// 403: this is a tenant-level action, so there is no resource existence to hide.
async fn admin_tx<'a>(
    pool: &'a DbPool,
    principal: &Principal,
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
            feature_key: "admin".to_owned(),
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

fn provider_dto(row: ProviderRow) -> IdentityProviderDto {
    let (
        id,
        kind,
        display_name,
        issuer_url,
        client_id,
        verified_domains,
        pending_domain,
        dns_txt_token,
        is_enabled,
        created_at,
    ) = row;
    IdentityProviderDto {
        id,
        kind,
        display_name,
        issuer_url,
        client_id,
        verified_domains,
        pending_domain,
        dns_txt_token,
        is_enabled,
        created_at: format_iso_utc(created_at),
    }
}

#[utoipa::path(
    post, path = "/v1/admin/users/invite", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = InviteUserRequest,
    responses(
        (status = 201, body = InvitedUserDto),
        (status = 400, description = "Invalid email, display name, or role"),
        (status = 401), (status = 403)
    )
)]
async fn invite_user(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<InviteUserRequest>,
) -> Response {
    let result: ApiResult = async {
        let req_id = request_id::current();
        let (principal, pool) = authenticated(&state, &method, &uri, &headers).await?;
        let email = body.email.trim();
        let display_name = body.display_name.trim();
        let role_slug = body.role_slug.as_deref().unwrap_or("member").trim();
        if email.is_empty()
            || email.len() > 254
            || !email.contains('@')
            || email.chars().any(char::is_whitespace)
            || display_name.is_empty()
            || display_name.chars().count() > 120
            || role_slug.is_empty()
            || role_slug.chars().count() > 64
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = admin_tx(&pool, &principal, "users.write").await?;
        type InviteRow = (Uuid, String, String, String, String);
        let row: InviteRow = sqlx::query_as(
            "SELECT out_user_id, out_email, out_display_name, out_role_slug, out_status \
             FROM invite_tenant_member($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(email)
        .bind(display_name)
        .bind(role_slug)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "admin.user.invited".to_owned(),
                resource_kind: "user".to_owned(),
                resource_id: Some(row.0),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({ "roleSlug": role_slug }),
            },
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok((
            StatusCode::CREATED,
            Json(InvitedUserDto {
                user_id: row.0,
                email: row.1,
                display_name: row.2,
                role_slug: row.3,
                status: row.4,
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/access-check", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = AccessCheckRequest,
    responses(
        (status = 200, body = AccessCheckResponse),
        (status = 400, description = "Invalid required level"),
        (status = 401), (status = 403)
    )
)]
async fn access_check(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<AccessCheckRequest>,
) -> Response {
    let result: ApiResult = async {
        let (principal, pool) = authenticated(&state, &method, &uri, &headers).await?;
        let required_level = match body.required_level.as_str() {
            "view" => AccessLevel::View,
            "edit" => AccessLevel::Edit,
            "admin" => AccessLevel::Admin,
            _ => return Err(ApiError::new(ErrorCode::InvalidRequest)),
        };
        let mut tx = admin_tx(&pool, &principal, "access.check").await?;
        let decision = RbacStore::authorize(
            &mut tx,
            &AuthzRequest {
                user_id: agents_kernel::UserId::from_uuid(body.user_id),
                feature_key: body.feature_key,
                permission: body.permission,
                resource_kind: body.resource_kind,
                resource_id: body.resource_id,
                required_level,
                target_org_unit_id: body.target_org_unit_id,
            },
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let (decision, allowed) = match decision {
            AuthzDecision::Allow => ("allow", true),
            AuthzDecision::DenyForbidden => ("deny_forbidden", false),
            AuthzDecision::DenyNotFound => ("deny_not_found", false),
        };
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(AccessCheckResponse {
            decision: decision.to_owned(),
            allowed,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/sso", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = IdentityProvidersPage), (status = 401), (status = 403))
)]
async fn list_sso(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let (principal, pool) = authenticated(&state, &method, &uri, &headers).await?;
        let mut tx = admin_tx(&pool, &principal, "sso.read").await?;
        // client_secret_envelope is deliberately never selected or returned.
        let rows: Vec<ProviderRow> = sqlx::query_as(
            "SELECT id, kind, display_name, issuer_url, client_id, verified_domains, \
                    pending_domain, dns_txt_token, is_enabled, created_at \
             FROM identity_providers ORDER BY created_at DESC, id DESC",
        )
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(IdentityProvidersPage {
            data: rows.into_iter().map(provider_dto).collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/sso", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateIdentityProviderRequest,
    responses(
        (status = 201, body = IdentityProviderDto),
        (status = 400, description = "Invalid provider fields or non-HTTPS issuer"),
        (status = 401), (status = 403)
    )
)]
async fn create_sso(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateIdentityProviderRequest>,
) -> Response {
    let result: ApiResult = async {
        let (principal, pool) = authenticated(&state, &method, &uri, &headers).await?;
        let display_name = body.display_name.trim();
        let issuer_url = body.issuer_url.trim();
        let client_id = body.client_id.trim();
        let https_issuer = issuer_url.starts_with("https://")
            && issuer_url
                .parse::<Uri>()
                .is_ok_and(|uri| uri.scheme_str() == Some("https"));
        if !matches!(body.kind.as_str(), "oidc" | "saml")
            || display_name.is_empty()
            || display_name.chars().count() > 200
            || !https_issuer
            || client_id.is_empty()
            || client_id.chars().count() > 500
            || body.pending_domain.as_deref().is_some_and(|domain| {
                domain.trim().is_empty()
                    || domain.chars().count() > 253
                    || domain.chars().any(char::is_whitespace)
            })
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = admin_tx(&pool, &principal, "sso.write").await?;
        let id = Uuid::now_v7();
        let dns_txt_token = format!("rantai-verify={}", Uuid::now_v7());
        sqlx::query(
            "INSERT INTO identity_providers \
                (id, tenant_id, kind, display_name, issuer_url, client_id, pending_domain, \
                 dns_txt_token, is_enabled) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, false)",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(&body.kind)
        .bind(display_name)
        .bind(issuer_url)
        .bind(client_id)
        .bind(body.pending_domain.as_deref().map(str::trim))
        .bind(&dns_txt_token)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let row = provider_dto((
            id,
            body.kind,
            display_name.to_owned(),
            issuer_url.to_owned(),
            client_id.to_owned(),
            Vec::new(),
            body.pending_domain.map(|domain| domain.trim().to_owned()),
            Some(dns_txt_token),
            false,
            Utc::now(),
        ));
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok((StatusCode::CREATED, Json(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(invite_user))
        .routes(routes!(access_check))
        .routes(routes!(list_sso, create_sso))
}
