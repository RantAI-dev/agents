//! Live v1 HTTP routes wired to `agents-auth`, `agents-db`, `agents-billing`, and `agents-prism`.
//!
//! Every authenticated endpoint enforces strict dual-transport precedence (`Authorization: Bearer`
//! ignores cookies and skips Origin CSRF; `__Host-rantai_session` cookie mutations require an
//! allowed `Origin`; query-string tokens are always rejected) and runs tenant queries strictly
//! inside `&mut TenantTx`.

use agents_auth::csrf::{
    self, bearer_token, cookie_token_with_dev_fallback, resolve_transport_with_dev_cookie,
};
use agents_auth::sessions::{Principal, SessionService, TokenPair};
use agents_auth::{AuthError, AuthTransport};
use agents_billing::plans::{ModelFamily, PLAN_LADDER, PlanTier, TOPUP_PRICE_PER_CREDIT_IDR};
use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditPage, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, CapabilitiesResponse, RbacStore};
use agents_kernel::{ApiError, ErrorCode, Money, PrismId};
use agents_prism::content_origin::{
    MAX_PREVIEW_TTL_SECONDS, SignedPreviewParams, content_origin_csp_header, sign_preview_url,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefreshTokenRequest {
    pub refresh_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MobileTokenExchangeRequest {
    pub code: String,
    pub code_verifier: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingPlanDto {
    pub tier: PlanTier,
    pub price: Money,
    pub allowed_models: Vec<ModelFamily>,
    pub frontier_credits: u64,
    pub headroom_multiplier: u8,
    pub is_solo_features: bool,
    pub is_team_collab: bool,
    pub is_per_seat: bool,
    pub is_pooled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingPlansResponse {
    pub data: Vec<BillingPlanDto>,
    pub topup_price_per_credit: Money,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewUrlRequest {
    pub version: u32,
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewUrlResponse {
    pub preview_url: String,
    pub expires_at_unix: i64,
    pub csp_policy: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuditQuery {
    pub limit: Option<i64>,
}

/// Authenticates Cookie or Bearer transport with strict precedence, CSRF check, and query guard.
pub(crate) async fn authenticate(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<Principal, ApiError> {
    if csrf::reject_query_tokens(uri.query()).is_err() {
        return Err(ApiError::new(ErrorCode::Unauthenticated));
    }
    let transport = match resolve_transport_with_dev_cookie(
        headers,
        method,
        &state.csrf_policy,
        state.dev_insecure_cookie,
    ) {
        Ok(Some(t)) => t,
        Ok(None) => return Err(ApiError::new(ErrorCode::Unauthenticated)),
        Err(AuthError::InvalidOrigin) => return Err(ApiError::new(ErrorCode::PermissionDenied)),
        Err(_) => return Err(ApiError::new(ErrorCode::Unauthenticated)),
    };
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    let result = match transport {
        AuthTransport::Bearer => {
            let token =
                bearer_token(headers).ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated))?;
            SessionService::authenticate_bearer(pool, token).await
        }
        AuthTransport::Cookie => {
            let token = cookie_token_with_dev_fallback(headers, state.dev_insecure_cookie)
                .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated))?;
            SessionService::authenticate_cookie(pool, token).await
        }
    };
    result.map_err(|err| match err {
        AuthError::SessionRevoked | AuthError::InvalidToken => {
            ApiError::new(ErrorCode::Unauthenticated)
        }
        AuthError::InvalidOrigin => ApiError::new(ErrorCode::PermissionDenied),
        _ => ApiError::new(ErrorCode::Internal),
    })
}

#[utoipa::path(
    post,
    path = "/v1/auth/refresh",
    tag = "auth",
    request_body = RefreshTokenRequest,
    responses(
        (status = 200, description = "Rotated access and refresh token pair", body = TokenPair),
        (status = 401, description = "Invalid, expired, or revoked refresh token")
    )
)]
async fn refresh_token(
    State(state): State<AppState>,
    Json(body): Json<RefreshTokenRequest>,
) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    match SessionService::rotate_refresh_token(pool, &body.refresh_token).await {
        Ok(pair) => Json(pair).into_response(),
        Err(AuthError::InvalidToken | AuthError::SessionRevoked) => {
            ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id)
        }
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/auth/mobile/token",
    tag = "auth",
    request_body = MobileTokenExchangeRequest,
    responses(
        (status = 200, description = "Bearer session pair issued for PKCE mobile sign-in", body = TokenPair),
        (status = 401, description = "Invalid, expired, or already-consumed PKCE code")
    )
)]
async fn exchange_mobile_token(
    State(state): State<AppState>,
    Json(body): Json<MobileTokenExchangeRequest>,
) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    match SessionService::exchange_mobile_pkce_code(
        pool,
        &body.code,
        &body.code_verifier,
        &body.redirect_uri,
    )
    .await
    {
        Ok(pair) => Json(pair).into_response(),
        Err(AuthError::InvalidCode | AuthError::InvalidToken) => {
            ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id)
        }
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    get,
    path = "/v1/me/capabilities",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Effective features and permissions for the caller", body = CapabilitiesResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn me_capabilities(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(p) => p,
        Err(err) => return err.into_response(&req_id),
    };
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let Ok(mut tx) = pool
        .begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
    else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    match RbacStore::compute_capabilities(&mut tx, principal.user_id).await {
        Ok(caps) => {
            let _ = tx.commit().await;
            Json(caps).into_response()
        }
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/audit-events",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Tenant-isolated keyset page of audit events", body = AuditPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_audit_events(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(p) => p,
        Err(err) => return err.into_response(&req_id),
    };
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let Ok(mut tx) = pool
        .begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
    else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    let authz = RbacStore::authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "audit".to_owned(),
            permission: "audit.read".to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: principal.tenant_id.as_uuid(),
            required_level: AccessLevel::Admin,
            target_org_unit_id: None,
        },
    )
    .await;
    match authz {
        Ok(AuthzDecision::Allow) => {}
        Ok(AuthzDecision::DenyForbidden | AuthzDecision::DenyNotFound) => {
            return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
        }
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    match AuditStore::list_page(&mut tx, limit, None).await {
        Ok(page) => {
            let _ = tx.commit().await;
            Json(page).into_response()
        }
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    get,
    path = "/v1/billing/plans",
    tag = "billing",
    responses(
        (status = 200, description = "Locked Cloud subscription ladder in whole IDR", body = BillingPlansResponse)
    )
)]
async fn list_billing_plans() -> Json<BillingPlansResponse> {
    let data = PLAN_LADDER
        .iter()
        .map(|p| BillingPlanDto {
            tier: p.tier,
            price: p.price,
            allowed_models: p.allowed_models.to_vec(),
            frontier_credits: p.frontier_credits,
            headroom_multiplier: p.headroom_multiplier,
            is_solo_features: p.solo_features,
            is_team_collab: p.team_collab,
            is_per_seat: p.per_seat,
            is_pooled: p.pooled,
        })
        .collect();
    Json(BillingPlansResponse {
        data,
        topup_price_per_credit: Money::idr(TOPUP_PRICE_PER_CREDIT_IDR),
    })
}

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/preview-url",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    request_body = PreviewUrlRequest,
    responses(
        (status = 200, description = "Short-lived HMAC signed content-origin preview URL", body = PreviewUrlResponse),
        (status = 400, description = "Invalid preview parameters"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "CSRF origin rejected")
    )
)]
async fn create_prism_preview_url(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PreviewUrlRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(p) => p,
        Err(err) => return err.into_response(&req_id),
    };
    let Some(secret) = state
        .preview_signing_secret
        .as_ref()
        .filter(|s| s.len() >= 32)
    else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let Ok(mut tx) = pool
        .begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
    else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    let Ok(version_i32) = i32::try_from(body.version) else {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    };
    let exists: Option<Uuid> = match sqlx::query_scalar(
        "SELECT p.id FROM prisms p \
         JOIN prism_versions pv ON pv.tenant_id = p.tenant_id AND pv.prism_id = p.id \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL AND pv.version = $3",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .bind(version_i32)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if exists.is_none() {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let authz = RbacStore::authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.view".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
    )
    .await;
    match authz {
        Ok(AuthzDecision::Allow) => {}
        Ok(AuthzDecision::DenyNotFound) => {
            return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
        }
        Ok(AuthzDecision::DenyForbidden) => {
            return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
        }
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
    let _ = tx.commit().await;

    let now_unix = Utc::now().timestamp();
    let ttl = body.ttl_seconds.unwrap_or(MAX_PREVIEW_TTL_SECONDS);
    let expires_at_unix = now_unix.saturating_add(ttl);
    let params = SignedPreviewParams {
        tenant_id: principal.tenant_id,
        prism_id: PrismId::from_uuid(id),
        version: body.version,
        expires_at_unix,
    };
    match sign_preview_url(
        &state.content_origin_base,
        secret.as_ref(),
        &params,
        now_unix,
    ) {
        Ok(preview_url) => Json(PreviewUrlResponse {
            preview_url,
            expires_at_unix,
            csp_policy: content_origin_csp_header().to_owned(),
        })
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id),
    }
}

pub fn v1_router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(refresh_token))
        .routes(routes!(exchange_mobile_token))
        .routes(routes!(me_capabilities))
        .routes(routes!(list_audit_events))
        .routes(routes!(list_billing_plans))
        .routes(routes!(create_prism_preview_url))
}
