//! Browser OAuth/OIDC sign-in: Cloud Google/Apple/GitHub and Enterprise OIDC SSO.
//!
//! Security shape:
//! - Every attempt is a single-use `oauth_states` row bound to a host-only HttpOnly attempt cookie.
//!   State is consumed atomically BEFORE the authorization code is exchanged, so a replayed
//!   callback never reaches the token endpoint twice.
//! - Callback URIs come from the pinned `RANTAI_AUTH_ORIGIN`, never from `Host`/`X-Forwarded-Host`.
//! - Social sign-in resolves ONLY through `personal_workspaces`; it can never reuse the password
//!   sign-in projection that picks the user's oldest active membership.
//! - Enterprise OIDC sign-in is pinned to the tenant and provider stored in the state row.

use std::collections::HashMap;

use agents_auth::sessions::SessionService;
use agents_auth::tokens;
use agents_db::DbPool;
use agents_db::federation::{EnterpriseLoginInput, NewOAuthState};
use agents_kernel::{ApiError, ErrorCode, SessionId, TenantId, UserId};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;
use crate::oauth_config::{
    EnterpriseExchange, SocialProfile, discover_oidc, exchange_apple, exchange_enterprise,
    exchange_github, exchange_google,
};

const ATTEMPT_TTL: Duration = Duration::minutes(5);
const ATTEMPT_TTL_SECONDS: u64 = 300;
const MAX_APPLE_BODY: usize = 8 * 1024;
const SESSION_MAX_AGE: u64 = 2_592_000;

const ATTEMPT_COOKIE: &str = "__Host-rantai_oauth_attempt";
const DEV_ATTEMPT_COOKIE: &str = "rantai_oauth_attempt";

const SOCIAL_PROVIDERS: [&str; 3] = ["google", "apple", "github"];

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuthProvidersResponse {
    social: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct SsoStartQuery {
    domain: String,
}

enum SocialResolution {
    Session(TenantId, UserId),
    LinkRequired,
    EmailUnverified,
    Inactive,
    Failed,
}

// ---------------------------------------------------------------------------
// Cookies, redirects, and small parsing helpers.
// ---------------------------------------------------------------------------

fn attempt_cookie_name(dev: bool) -> &'static str {
    if dev {
        DEV_ATTEMPT_COOKIE
    } else {
        ATTEMPT_COOKIE
    }
}

fn attempt_cookie(value: &str, dev: bool, cross_site: bool) -> String {
    // Apple posts back cross-site from `appleid.apple.com`, so only its attempt cookie may be
    // `SameSite=None; Secure`. Normal session cookies stay `SameSite=Lax`.
    let same_site = if cross_site {
        "SameSite=None; Secure"
    } else if dev {
        "SameSite=Lax"
    } else {
        "SameSite=Lax; Secure"
    };
    format!(
        "{}={value}; HttpOnly; Path=/; Max-Age={ATTEMPT_TTL_SECONDS}; {same_site}",
        attempt_cookie_name(dev)
    )
}

fn cleared_attempt_cookie(dev: bool, cross_site: bool) -> String {
    let same_site = if cross_site {
        "SameSite=None; Secure"
    } else if dev {
        "SameSite=Lax"
    } else {
        "SameSite=Lax; Secure"
    };
    format!(
        "{}=; HttpOnly; Path=/; Max-Age=0; {same_site}",
        attempt_cookie_name(dev)
    )
}

fn session_cookie(token: &str, dev: bool) -> String {
    let (name, secure) = if dev {
        (agents_auth::csrf::DEV_COOKIE_NAME, "")
    } else {
        (agents_auth::csrf::COOKIE_NAME, "; Secure")
    };
    format!("{name}={token}; HttpOnly{secure}; SameSite=Lax; Path=/; Max-Age={SESSION_MAX_AGE}")
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name && !value.is_empty()).then_some(value)
    })
}

fn redirect(status: StatusCode, location: &str, cookies: &[String]) -> Response {
    let mut headers = HeaderMap::new();
    let Ok(value) = HeaderValue::from_str(location) else {
        return ApiError::new(ErrorCode::Internal).into_response(&request_id::current());
    };
    headers.insert(header::LOCATION, value);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    for cookie in cookies {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            headers.append(header::SET_COOKIE, value);
        }
    }
    (status, headers).into_response()
}

fn login_error(error: &str, dev: bool) -> Response {
    redirect(
        StatusCode::SEE_OTHER,
        &format!("/login?auth_error={error}"),
        &[cleared_attempt_cookie(dev, false)],
    )
}

fn append_query(base: &str, pairs: &[(&str, &str)]) -> Result<String, ApiError> {
    let mut url = url::Url::parse(base).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(key, value);
        }
    }
    Ok(url.into())
}

fn internal() -> Response {
    ApiError::new(ErrorCode::Internal).into_response(&request_id::current())
}

fn unavailable() -> Response {
    ApiError::new(ErrorCode::Unavailable).into_response(&request_id::current())
}

// ---------------------------------------------------------------------------
// GET /v1/auth/providers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/auth/providers",
    tag = "auth",
    responses(
        (status = 200, description = "Social providers enabled on this deployment", body = AuthProvidersResponse)
    )
)]
async fn list_providers(State(state): State<AppState>) -> Json<AuthProvidersResponse> {
    Json(AuthProvidersResponse {
        social: state
            .federation
            .social_providers(state.edition)
            .into_iter()
            .map(str::to_owned)
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// GET /v1/auth/oauth/{provider}/start
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/auth/oauth/{provider}/start",
    tag = "auth",
    params(("provider" = String, Path, description = "google, apple, or github")),
    responses(
        (status = 302, description = "Redirect to the provider authorization endpoint"),
        (status = 404, description = "Unknown or disabled provider")
    )
)]
async fn oauth_start(State(state): State<AppState>, Path(provider): Path<String>) -> Response {
    let config = &state.federation;
    if !SOCIAL_PROVIDERS.contains(&provider.as_str())
        || !config.provider_enabled(state.edition, &provider)
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&request_id::current());
    }
    let Some(pool) = &state.db else {
        return unavailable();
    };
    let Some(callback_uri) = config.callback_uri(&provider) else {
        return unavailable();
    };
    let dev = config.dev_insecure_cookie;
    let state_token = tokens::new_opaque_token("os");
    let binding = tokens::new_opaque_token("ob");
    let nonce = tokens::new_opaque_token("on");
    let verifier =
        matches!(provider.as_str(), "google" | "github").then(|| tokens::new_opaque_token("ok"));

    let (authorize_base, client_id, issuer) = match provider.as_str() {
        "google" => {
            let Some(provider) = &config.google else {
                return unavailable();
            };
            (
                provider.authorize_url.clone(),
                provider.client_id.clone(),
                provider.issuer.clone(),
            )
        }
        "apple" => {
            let Some(provider) = &config.apple else {
                return unavailable();
            };
            (
                provider.authorize_url.clone(),
                provider.client_id.clone(),
                provider.issuer.clone(),
            )
        }
        "github" => {
            let Some(provider) = &config.github else {
                return unavailable();
            };
            (
                provider.authorize_url.clone(),
                provider.client_id.clone(),
                provider.issuer.clone(),
            )
        }
        _ => return ApiError::new(ErrorCode::NotFound).into_response(&request_id::current()),
    };

    let state_row = NewOAuthState {
        state_hash: tokens::hash_token(&state_token).to_vec(),
        binding_hash: tokens::hash_token(&binding).to_vec(),
        flow: "social".to_owned(),
        provider: provider.clone(),
        tenant_id: None,
        provider_id: None,
        expected_issuer: Some(issuer),
        expected_client_id: Some(client_id.clone()),
        callback_uri: callback_uri.clone(),
        return_route: "/".to_owned(),
        nonce: Some(nonce.clone()),
        pkce_verifier: verifier.clone(),
        expires_at: Utc::now() + ATTEMPT_TTL,
    };
    if pool.create_oauth_state(&state_row).await.is_err() {
        return internal();
    }

    let mut pairs: Vec<(String, String)> = vec![
        ("client_id".to_owned(), client_id.clone()),
        ("redirect_uri".to_owned(), callback_uri.clone()),
        ("state".to_owned(), state_token.clone()),
    ];
    let challenge = verifier.as_deref().map(tokens::pkce_challenge);
    match provider.as_str() {
        "google" => {
            pairs.push(("response_type".to_owned(), "code".to_owned()));
            pairs.push(("scope".to_owned(), "openid email profile".to_owned()));
            pairs.push(("nonce".to_owned(), nonce.clone()));
            pairs.push(("prompt".to_owned(), "select_account".to_owned()));
            if let Some(challenge) = &challenge {
                pairs.push(("code_challenge".to_owned(), challenge.clone()));
                pairs.push(("code_challenge_method".to_owned(), "S256".to_owned()));
            }
        }
        "apple" => {
            pairs.push(("response_type".to_owned(), "code".to_owned()));
            pairs.push(("scope".to_owned(), "name email".to_owned()));
            pairs.push(("nonce".to_owned(), nonce.clone()));
            pairs.push(("response_mode".to_owned(), "form_post".to_owned()));
        }
        _ => {
            pairs.push(("scope".to_owned(), "read:user user:email".to_owned()));
            if let Some(challenge) = &challenge {
                pairs.push(("code_challenge".to_owned(), challenge.clone()));
                pairs.push(("code_challenge_method".to_owned(), "S256".to_owned()));
            }
        }
    }
    let Ok(mut url) = url::Url::parse(&authorize_base) else {
        return internal();
    };
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in &pairs {
            query.append_pair(key, value);
        }
    }
    redirect(
        StatusCode::FOUND,
        url.as_str(),
        &[attempt_cookie(&binding, dev, provider == "apple")],
    )
}

// ---------------------------------------------------------------------------
// GET /v1/auth/oauth/{provider}/callback (Google and GitHub)
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/auth/oauth/{provider}/callback",
    tag = "auth",
    params(
        ("provider" = String, Path, description = "google or github"),
        ("state" = Option<String>, Query, description = "Provider state echoed back"),
        ("code" = Option<String>, Query, description = "Authorization code"),
        ("error" = Option<String>, Query, description = "Provider error")
    ),
    responses(
        (status = 303, description = "Session issued and redirected, or a login error redirect"),
        (status = 404, description = "Unknown or disabled provider"),
        (status = 405, description = "Apple must use the form_post callback")
    )
)]
async fn oauth_callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if provider == "apple" {
        return ApiError::new(ErrorCode::MethodNotAllowed).into_response(&request_id::current());
    }
    let config = &state.federation;
    if !matches!(provider.as_str(), "google" | "github")
        || !config.provider_enabled(state.edition, &provider)
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&request_id::current());
    }
    let Some(pool) = &state.db else {
        return unavailable();
    };
    let dev = config.dev_insecure_cookie;

    if query.contains_key("error") {
        consume_quietly(pool, &query, &headers, &provider, dev).await;
        return login_error("cancelled", dev);
    }
    let Some(code) = query.get("code").filter(|value| !value.is_empty()) else {
        return login_error("expired", dev);
    };
    let Some(state_token) = query.get("state").filter(|value| !value.is_empty()) else {
        return login_error("expired", dev);
    };
    let Some(binding) = cookie_value(&headers, attempt_cookie_name(dev)) else {
        return login_error("expired", dev);
    };

    let consumed = pool
        .consume_oauth_state(
            &tokens::hash_token(state_token),
            &tokens::hash_token(binding),
            &provider,
            "social",
        )
        .await;
    let Ok(Some(state_row)) = consumed else {
        return login_error("expired", dev);
    };
    let redirect_uri = state_row.callback_uri.clone();
    let nonce = state_row.nonce.clone().unwrap_or_default();
    let verifier = state_row.pkce_verifier.clone().unwrap_or_default();

    let profile = match provider.as_str() {
        "google" => {
            exchange_google(
                config,
                &state_row.expected_issuer,
                &state_row.expected_client_id,
                code,
                &verifier,
                &redirect_uri,
                &nonce,
            )
            .await
        }
        _ => exchange_github(config, code, &verifier, &redirect_uri, pool).await,
    };
    let Some(profile) = profile else {
        return login_error("provider_error", dev);
    };

    finish_social(
        pool,
        &provider,
        &profile,
        dev,
        state_row.return_route.as_str(),
        None,
    )
    .await
}

// ---------------------------------------------------------------------------
// POST /v1/auth/oauth/apple/callback
// ---------------------------------------------------------------------------

#[utoipa::path(
    post,
    path = "/v1/auth/oauth/apple/callback",
    tag = "auth",
    request_body(content = String, content_type = "application/x-www-form-urlencoded"),
    responses(
        (status = 303, description = "Session issued and redirected, or a login error redirect"),
        (status = 404, description = "Apple sign-in is not enabled"),
        (status = 413, description = "Callback body too large")
    )
)]
async fn apple_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let config = &state.federation;
    if !config.provider_enabled(state.edition, "apple") {
        return ApiError::new(ErrorCode::NotFound).into_response(&request_id::current());
    }
    let Some(pool) = &state.db else {
        return unavailable();
    };
    let dev = config.dev_insecure_cookie;
    if body.len() > MAX_APPLE_BODY {
        return ApiError::new(ErrorCode::PayloadTooLarge).into_response(&request_id::current());
    }
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    // The posted `user` object is attacker-controlled and MUST be ignored for identity decisions.
    if form.contains_key("error") {
        consume_quietly(pool, &form, &headers, "apple", dev).await;
        return login_error("cancelled", dev);
    }
    let Some(code) = form.get("code").filter(|value| !value.is_empty()) else {
        return login_error("expired", dev);
    };
    let Some(state_token) = form.get("state").filter(|value| !value.is_empty()) else {
        return login_error("expired", dev);
    };
    let Some(binding) = cookie_value(&headers, attempt_cookie_name(dev)) else {
        return login_error("expired", dev);
    };
    let consumed = pool
        .consume_oauth_state(
            &tokens::hash_token(state_token),
            &tokens::hash_token(binding),
            "apple",
            "social",
        )
        .await;
    let Ok(Some(state_row)) = consumed else {
        return login_error("expired", dev);
    };
    let nonce = state_row.nonce.clone().unwrap_or_default();
    let Some(profile) = exchange_apple(
        config,
        &state_row.expected_issuer,
        &state_row.expected_client_id,
        code,
        &state_row.callback_uri,
        &nonce,
    )
    .await
    else {
        return login_error("provider_error", dev);
    };
    finish_social(
        pool,
        "apple",
        &profile,
        dev,
        state_row.return_route.as_str(),
        None,
    )
    .await
}

// ---------------------------------------------------------------------------
// Social resolution + session issue.
// ---------------------------------------------------------------------------

async fn finish_social(
    pool: &DbPool,
    provider: &str,
    profile: &SocialProfile,
    dev: bool,
    return_route: &str,
    provider_id: Option<Uuid>,
) -> Response {
    let resolution = resolve_social(pool, provider, profile).await;
    match resolution {
        SocialResolution::Session(tenant, user) => {
            issue_and_redirect(
                pool,
                tenant,
                user,
                "social",
                provider_id,
                dev,
                return_route,
                provider == "apple",
            )
            .await
        }
        SocialResolution::LinkRequired => login_error("link_required", dev),
        SocialResolution::EmailUnverified => login_error("email_unverified", dev),
        SocialResolution::Inactive => login_error("inactive", dev),
        SocialResolution::Failed => internal(),
    }
}

async fn resolve_social(
    pool: &DbPool,
    provider: &str,
    profile: &SocialProfile,
) -> SocialResolution {
    let existing = pool
        .lookup_social_identity(provider, &profile.issuer, &profile.subject)
        .await;
    match existing {
        Ok(Some(identity)) => {
            return match identity.personal_tenant_id {
                Some(tenant) if identity.membership_status.as_deref() == Some("active") => {
                    SocialResolution::Session(tenant, identity.user_id)
                }
                Some(_) => SocialResolution::Inactive,
                None => SocialResolution::Failed,
            };
        }
        Ok(None) => {}
        Err(_) => return SocialResolution::Failed,
    }
    if !profile.email_verified || profile.email.is_none() {
        return SocialResolution::EmailUnverified;
    }
    match pool
        .provision_social_user(
            provider,
            &profile.issuer,
            &profile.subject,
            profile.email.as_deref(),
            profile.display_name.as_deref(),
            profile.is_private_relay,
        )
        .await
    {
        Ok(provisioned) => match (
            provisioned.status.as_str(),
            provisioned.user_id,
            provisioned.tenant_id,
        ) {
            ("created" | "existing", Some(user), Some(tenant)) => {
                SocialResolution::Session(tenant, user)
            }
            ("link_required", _, _) => SocialResolution::LinkRequired,
            ("email_required", _, _) => SocialResolution::EmailUnverified,
            _ => SocialResolution::Failed,
        },
        Err(_) => SocialResolution::Failed,
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one call site per auth method; a struct would only rename the same fields"
)]
async fn issue_and_redirect(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    auth_method: &str,
    provider_id: Option<Uuid>,
    dev: bool,
    return_route: &str,
    cross_site: bool,
) -> Response {
    let issued = SessionService::issue_cookie_session(pool, tenant, user, "web").await;
    let Ok((session_id, cookie)) = issued else {
        return internal();
    };
    if !record_provenance(pool, tenant, user, session_id, auth_method, provider_id).await {
        return internal();
    }
    let location = if return_route.starts_with('/') && !return_route.starts_with("//") {
        return_route
    } else {
        "/"
    };
    redirect(
        StatusCode::SEE_OTHER,
        location,
        &[
            session_cookie(&cookie, dev),
            cleared_attempt_cookie(dev, cross_site),
        ],
    )
}

async fn record_provenance(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    session_id: SessionId,
    auth_method: &str,
    provider_id: Option<Uuid>,
) -> bool {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return false;
    };
    let updated = sqlx::query(
        "UPDATE user_sessions SET auth_method = $1, auth_provider_id = $2 \
         WHERE tenant_id = $3 AND id = $4",
    )
    .bind(auth_method)
    .bind(provider_id)
    .bind(tenant.as_uuid())
    .bind(session_id.as_uuid())
    .execute(tx.conn())
    .await;
    updated.is_ok() && tx.commit().await.is_ok()
}

async fn consume_quietly(
    pool: &DbPool,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    provider: &str,
    dev: bool,
) {
    let (Some(state_token), Some(binding)) = (
        query.get("state").filter(|value| !value.is_empty()),
        cookie_value(headers, attempt_cookie_name(dev)),
    ) else {
        return;
    };
    let _ = pool
        .consume_oauth_state(
            &tokens::hash_token(state_token),
            &tokens::hash_token(binding),
            provider,
            "social",
        )
        .await;
}

// ---------------------------------------------------------------------------
// Enterprise OIDC SSO.
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/auth/sso/start",
    tag = "auth",
    params(("domain" = String, Query, description = "DNS-verified enterprise domain")),
    responses(
        (status = 302, description = "Redirect to the tenant's IdP authorization endpoint"),
        (status = 303, description = "No verified OIDC provider for the domain")
    )
)]
async fn sso_start(State(state): State<AppState>, Query(query): Query<SsoStartQuery>) -> Response {
    let config = &state.federation;
    let Some(pool) = &state.db else {
        return unavailable();
    };
    let dev = config.dev_insecure_cookie;
    let Some(domain) = normalize_domain(&query.domain) else {
        return login_error("sso_unavailable", dev);
    };
    let route = match pool.lookup_verified_idp_by_domain(&domain).await {
        Ok(Some(route)) if route.kind == "oidc" => route,
        _ => return login_error("sso_unavailable", dev),
    };
    let Some(callback_uri) = config.sso_callback_uri() else {
        return unavailable();
    };
    let Some(endpoints) = discover_oidc(config, &route.issuer_url).await else {
        return login_error("sso_unavailable", dev);
    };
    let state_token = tokens::new_opaque_token("os");
    let binding = tokens::new_opaque_token("ob");
    let nonce = tokens::new_opaque_token("on");
    let verifier = tokens::new_opaque_token("ok");
    let state_row = NewOAuthState {
        state_hash: tokens::hash_token(&state_token).to_vec(),
        binding_hash: tokens::hash_token(&binding).to_vec(),
        flow: "enterprise_oidc".to_owned(),
        provider: "enterprise_oidc".to_owned(),
        tenant_id: Some(route.tenant_id),
        provider_id: Some(route.provider_id),
        expected_issuer: Some(route.issuer_url.clone()),
        expected_client_id: Some(route.client_id.clone()),
        callback_uri: callback_uri.clone(),
        return_route: "/".to_owned(),
        nonce: Some(nonce.clone()),
        pkce_verifier: Some(verifier.clone()),
        expires_at: Utc::now() + ATTEMPT_TTL,
    };
    if pool.create_oauth_state(&state_row).await.is_err() {
        return internal();
    }
    let challenge = tokens::pkce_challenge(&verifier);
    let Ok(url) = append_query(
        &endpoints.authorization_endpoint,
        &[
            ("response_type", "code"),
            ("client_id", route.client_id.as_str()),
            ("redirect_uri", callback_uri.as_str()),
            ("scope", "openid email profile"),
            ("state", state_token.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ],
    ) else {
        return internal();
    };
    redirect(
        StatusCode::FOUND,
        &url,
        &[attempt_cookie(&binding, dev, false)],
    )
}

#[utoipa::path(
    get,
    path = "/v1/auth/sso/callback",
    tag = "auth",
    params(
        ("state" = Option<String>, Query, description = "IdP state echoed back"),
        ("code" = Option<String>, Query, description = "Authorization code"),
        ("error" = Option<String>, Query, description = "IdP error")
    ),
    responses((status = 303, description = "Enterprise session issued and redirected"))
)]
async fn sso_callback(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let config = &state.federation;
    let Some(pool) = &state.db else {
        return unavailable();
    };
    let dev = config.dev_insecure_cookie;
    if query.contains_key("error") {
        return login_error("cancelled", dev);
    }
    let Some(code) = query.get("code").filter(|value| !value.is_empty()) else {
        return login_error("expired", dev);
    };
    let Some(state_token) = query.get("state").filter(|value| !value.is_empty()) else {
        return login_error("expired", dev);
    };
    let Some(binding) = cookie_value(&headers, attempt_cookie_name(dev)) else {
        return login_error("expired", dev);
    };
    let consumed = pool
        .consume_oauth_state(
            &tokens::hash_token(state_token),
            &tokens::hash_token(binding),
            "enterprise_oidc",
            "enterprise_oidc",
        )
        .await;
    let Ok(Some(state_row)) = consumed else {
        return login_error("expired", dev);
    };
    let (Some(tenant_id), Some(provider_id)) = (state_row.tenant_id, state_row.provider_id) else {
        return login_error("expired", dev);
    };
    let Some(issuer) = state_row.expected_issuer.clone() else {
        return login_error("expired", dev);
    };
    let Some(client_id) = state_row.expected_client_id.clone() else {
        return login_error("expired", dev);
    };
    let Some(endpoints) = discover_oidc(config, &issuer).await else {
        return login_error("provider_error", dev);
    };
    // The provider secret is sealed at rest (AES-256-GCM, AAD bound to this tenant and row) and is
    // opened here; legacy plaintext rows are still readable in dev.
    let secret = crate::oauth_config::load_identity_provider_client_secret(
        pool,
        tenant_id,
        provider_id,
        state.preview_signing_secret.as_deref(),
    )
    .await
    .unwrap_or_default();
    let verifier = state_row.pkce_verifier.clone().unwrap_or_default();
    let nonce = state_row.nonce.clone().unwrap_or_default();
    let verified = exchange_enterprise(
        config,
        EnterpriseExchange {
            token_endpoint: &endpoints.token_endpoint,
            jwks_uri: &endpoints.jwks_uri,
            issuer: &issuer,
            client_id: &client_id,
            client_secret: &secret,
            code,
            redirect_uri: &state_row.callback_uri,
            code_verifier: &verifier,
            nonce: &nonce,
        },
    )
    .await;
    let Some(verified) = verified else {
        return login_error("provider_error", dev);
    };
    let login = pool
        .resolve_enterprise_oidc_login(&EnterpriseLoginInput {
            tenant_id,
            provider_id,
            issuer: &verified.issuer,
            subject: &verified.subject,
            email: verified.email.as_deref(),
            email_verified: verified.email_verified,
            display_name: verified
                .email
                .as_deref()
                .and_then(|email| email.split('@').next()),
        })
        .await;
    let Ok(login) = login else {
        return internal();
    };
    match login.status.as_str() {
        "existing" | "created" => match login.user_id {
            Some(user) => {
                issue_and_redirect(
                    pool,
                    tenant_id,
                    user,
                    "enterprise_oidc",
                    Some(provider_id),
                    dev,
                    &state_row.return_route,
                    false,
                )
                .await
            }
            None => internal(),
        },
        "link_required" => login_error("link_required", dev),
        "inactive" => login_error("inactive", dev),
        "email_unverified" => login_error("email_unverified", dev),
        "jit_disabled" | "domain_not_verified" | "provider_disabled" => {
            login_error("sso_not_provisioned", dev)
        }
        _ => login_error("sso_not_provisioned", dev),
    }
}

/// Lowercases a bare domain or extracts it from a full work email.
fn normalize_domain(input: &str) -> Option<String> {
    let trimmed = input.trim().trim_start_matches('@');
    let domain = trimmed
        .rsplit_once('@')
        .map_or(trimmed, |(_, domain)| domain);
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let valid = domain.len() >= 3
        && domain.len() <= 253
        && domain
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.'));
    valid.then_some(domain)
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_providers))
        .routes(routes!(oauth_start))
        .routes(routes!(oauth_callback))
        .routes(routes!(apple_callback))
        .routes(routes!(sso_start))
        .routes(routes!(sso_callback))
}
