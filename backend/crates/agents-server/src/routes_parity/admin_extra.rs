//! Admin-only invite, live five-layer access check, and SSO identity-provider CRUD.

use agents_auth::oidc::{dns_txt_record_matches, generate_dns_txt_token};
use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_db::{DbPool, TenantTx};
use agents_kernel::{ApiError, ErrorCode, FieldError, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use utoipa::ToSchema;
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
        // SAML is not implemented: only OIDC providers may be created, so the API never advertises
        // a sign-in mode it cannot complete.
        if body.kind != "oidc"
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
        let dns_txt_token = generate_dns_txt_token();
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

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateIdentityProviderRequest {
    #[serde(default)]
    is_enabled: Option<bool>,
    /// Write-only. `Some("")` clears the stored secret; the value is never returned in any DTO.
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    issuer_url: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    /// `Some("")` clears the pending domain; a non-empty value issues a fresh DNS TXT token.
    #[serde(default)]
    pending_domain: Option<String>,
}

fn is_https_origin(value: &str) -> bool {
    value.starts_with("https://")
        && value
            .parse::<Uri>()
            .is_ok_and(|uri| uri.scheme_str() == Some("https"))
}

/// Loads one provider inside the caller's tenant transaction, never selecting the secret.
async fn provider_by_id(tx: &mut TenantTx<'_>, id: Uuid) -> Result<IdentityProviderDto, ApiError> {
    let row: Option<ProviderRow> = sqlx::query_as(
        "SELECT id, kind, display_name, issuer_url, client_id, verified_domains, \
                pending_domain, dns_txt_token, is_enabled, created_at \
         FROM identity_providers WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    row.map(provider_dto)
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))
}

#[utoipa::path(
    post, path = "/v1/admin/sso/{id}/verify-domain", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Identity provider UUID")),
    responses(
        (status = 200, body = IdentityProviderDto),
        (status = 400, description = "No pending domain or DNS TXT record does not match"),
        (status = 401), (status = 403),
        (status = 404, description = "Provider not found in this tenant"),
        (status = 409, description = "Another tenant already verified this domain")
    )
)]
async fn verify_sso_domain(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let (principal, pool) = authenticated(&state, &method, &uri, &headers).await?;
        let (domain, token) = {
            let mut tx = admin_tx(&pool, &principal, "sso.write").await?;
            let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT pending_domain, dns_txt_token FROM identity_providers WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            tx.commit()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            row.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
        };
        let (Some(domain), Some(token)) = (domain, token) else {
            return Err(ApiError::invalid(vec![FieldError::new(
                "domain",
                "no_pending_domain",
                "This provider has no pending domain to verify.",
            )]));
        };
        // DNS lookup happens outside any tenant transaction: never hold a DB connection across I/O.
        let records = state.federation.lookup_dns_txt(&domain).await;
        if !dns_txt_record_matches(&token, &records) {
            return Err(ApiError::invalid(vec![FieldError::new(
                "domain",
                "dns_txt_not_found",
                "The DNS TXT record for this domain does not match the verification token.",
            )]));
        }

        let mut tx = admin_tx(&pool, &principal, "sso.write").await?;
        let outcome: String = sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, $3)")
            .bind(id)
            .bind(&domain)
            .bind(&token)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if outcome == "domain_taken" {
            tx.rollback()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            return Err(ApiError::new(ErrorCode::Conflict));
        }
        if outcome != "confirmed" {
            tx.rollback()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            return Err(ApiError::invalid(vec![FieldError::new(
                "domain",
                "invalid_token",
                "The pending domain or verification token changed. Reload and try again.",
            )]));
        }
        // The domain moved from `pending_domain` to `verified_domains`; the challenge is now dead.
        sqlx::query(
            "UPDATE identity_providers SET dns_txt_token = NULL, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "admin.sso.domain_verified".to_owned(),
                resource_kind: "identity_provider".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: serde_json::json!({ "domain": domain }),
            },
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let dto = provider_by_id(&mut tx, id).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok((StatusCode::OK, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/admin/sso/{id}", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UpdateIdentityProviderRequest,
    params(("id" = Uuid, Path, description = "Identity provider UUID")),
    responses(
        (status = 200, body = IdentityProviderDto),
        (status = 400, description = "Invalid field, non-HTTPS issuer, or enabling without a verified domain"),
        (status = 401), (status = 403),
        (status = 404, description = "Provider not found in this tenant")
    )
)]
async fn update_sso(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateIdentityProviderRequest>,
) -> Response {
    let result: ApiResult = async {
        let (principal, pool) = authenticated(&state, &method, &uri, &headers).await?;
        let mut errors = Vec::new();
        if body
            .display_name
            .as_deref()
            .is_some_and(|name| name.trim().is_empty() || name.chars().count() > 200)
        {
            errors.push(FieldError::new(
                "displayName",
                "invalid_value",
                "The display name must contain 1 to 200 characters.",
            ));
        }
        if body
            .issuer_url
            .as_deref()
            .is_some_and(|url| !is_https_origin(url.trim()))
        {
            errors.push(FieldError::new(
                "issuerUrl",
                "invalid_value",
                "The issuer URL must be an absolute HTTPS URL.",
            ));
        }
        if body
            .client_id
            .as_deref()
            .is_some_and(|value| value.trim().is_empty() || value.chars().count() > 500)
        {
            errors.push(FieldError::new(
                "clientId",
                "invalid_value",
                "The client id must contain 1 to 500 characters.",
            ));
        }
        if body
            .client_secret
            .as_deref()
            .is_some_and(|value| value.chars().count() > 4096)
        {
            errors.push(FieldError::new(
                "clientSecret",
                "invalid_value",
                "The client secret must be at most 4096 characters.",
            ));
        }
        let pending = match body.pending_domain.as_deref() {
            None => None,
            Some(raw) => {
                let domain = raw.trim().trim_start_matches('@').to_ascii_lowercase();
                if domain.is_empty() {
                    Some(None)
                } else if domain.len() >= 3
                    && domain.len() <= 253
                    && domain
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.'))
                {
                    Some(Some(domain))
                } else {
                    errors.push(FieldError::new(
                        "pendingDomain",
                        "invalid_value",
                        "The pending domain must be a valid DNS name.",
                    ));
                    None
                }
            }
        };
        if !errors.is_empty() {
            return Err(ApiError::invalid(errors));
        }

        let mut tx = admin_tx(&pool, &principal, "sso.write").await?;
        let existing: Option<Vec<String>> =
            sqlx::query_scalar("SELECT verified_domains FROM identity_providers WHERE id = $1")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some(verified_domains) = existing else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if body.is_enabled == Some(true) && verified_domains.is_empty() {
            return Err(ApiError::invalid(vec![FieldError::new(
                "isEnabled",
                "no_verified_domain",
                "Verify at least one domain before enabling this provider.",
            )]));
        }

        let pending_provided = pending.is_some();
        let pending_value = pending.flatten();
        let dns_value = pending_value.as_ref().map(|_| generate_dns_txt_token());
        let secret_provided = body.client_secret.is_some();
        let secret_value = body
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        // The provider secret never lands in the database in clear: it is sealed with AES-256-GCM
        // bound to `(tenant, identity_providers, id, secret_envelope)` so a copied ciphertext from
        // another tenant or row fails authentication instead of decrypting.
        let sealed_secret = match secret_value {
            Some(secret) => Some(
                crate::oauth_config::seal_stored_secret(
                    "sso",
                    state.preview_signing_secret.as_deref(),
                    principal.tenant_id,
                    "identity_providers",
                    &id.to_string(),
                    secret,
                )
                .map_err(|_| ApiError::new(ErrorCode::Internal))?,
            ),
            None => None,
        };
        sqlx::query(
            "UPDATE identity_providers SET \
               display_name = COALESCE($2, display_name), \
               issuer_url = COALESCE($3, issuer_url), \
               client_id = COALESCE($4, client_id), \
               is_enabled = COALESCE($5, is_enabled), \
               client_secret_envelope = CASE WHEN $6 THEN $7::jsonb \
                 ELSE client_secret_envelope END, \
               pending_domain = CASE WHEN $8 THEN $9 ELSE pending_domain END, \
               dns_txt_token = CASE WHEN $8 THEN $10 ELSE dns_txt_token END, \
               updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(body.display_name.as_deref().map(str::trim))
        .bind(body.issuer_url.as_deref().map(str::trim))
        .bind(body.client_id.as_deref().map(str::trim))
        .bind(body.is_enabled)
        .bind(secret_provided)
        .bind(sealed_secret)
        .bind(pending_provided)
        .bind(pending_value.as_deref())
        .bind(dns_value.as_deref())
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "admin.sso.updated".to_owned(),
                resource_kind: "identity_provider".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: serde_json::json!({
                    "isEnabled": body.is_enabled,
                    "clientSecretRotated": secret_value.is_some(),
                }),
            },
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let dto = provider_by_id(&mut tx, id).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok((StatusCode::OK, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(invite_user))
        .routes(routes!(access_check))
        .routes(routes!(list_sso, create_sso))
        .routes(routes!(verify_sso_domain))
        .routes(routes!(update_sso))
}
