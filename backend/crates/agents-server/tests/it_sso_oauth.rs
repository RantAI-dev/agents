//! Live PostgreSQL 18 integration suite for Phase B browser federation.
//!
//! Proves the tenancy invariant that social sign-in can never land in an enterprise tenant, the
//! single-use/replay/binding properties of `oauth_states`, all three Cloud adapters against local
//! mock providers, email-collision `link_required`, concurrent provisioning idempotency, edition
//! gating, and the Enterprise SSO admin lifecycle.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard};

use agents_auth::password::hash_password;
use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::oauth_config::{
    AppleProvider, DnsTxtLookup, FederationConfig, GithubProvider, GoogleProvider,
};
use agents_server::{AppState, Edition, build_router_and_openapi};
use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, Duration, Utc};
use http_body_util::BodyExt;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T> = Result<T, Box<dyn Error>>;

const RSA_PRIVATE: &[u8] =
    include_bytes!("../../agents-auth/tests/it/fixtures/oidc_test_rsa_private.pem");
const RSA_JWKS: &str = include_str!("../../agents-auth/tests/it/fixtures/oidc_test_jwks.json");
const EC_PRIVATE: &str = "-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgi4GuQVckuqyDRL+9\n\
yk1W7Wb+6QhJwl3yz65f5bM62duhRANCAARs4PFA0PGqcl+/aTvo2aKj7PMFjESy\n\
oQ3dhTvoRVcYoHYanbNCwF2AQu+uNW8nElJKhx9qOrAB/jqip+kYS9/A\n\
-----END PRIVATE KEY-----\n";
const EC_JWKS: &str = r#"{"keys":[{"kty":"EC","crv":"P-256","x":"bODxQNDxqnJfv2k76Nmio-zzBYxEsqEN3YU76EVXGKA","y":"dhqds0LAXYBC7641bycSUkqHH2o6sAH-OqKn6RhL38A","kid":"apple-test-key","use":"sig","alg":"ES256"}]}"#;

const DEV_ATTEMPT_COOKIE: &str = "rantai_oauth_attempt";
const DEV_SESSION_COOKIE: &str = "rantai_session";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Local mock providers (real axum servers on 127.0.0.1).
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockData {
    google_subject: String,
    google_email: Option<String>,
    google_email_verified: bool,
    github_id: i64,
    github_login: String,
    github_email: Option<String>,
    github_primary: bool,
    github_verified: bool,
    apple_subject: String,
    apple_email: Option<String>,
    apple_email_verified: bool,
    enterprise_subject: String,
    enterprise_email: Option<String>,
    enterprise_email_verified: bool,
}

#[derive(Clone)]
struct Mock {
    base: String,
    data: Arc<Mutex<MockData>>,
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

fn claims(
    issuer: &str,
    audience: &str,
    subject: &str,
    nonce: &str,
    email: &Option<String>,
    verified: Value,
) -> Value {
    let now = Utc::now().timestamp();
    let mut map = serde_json::Map::new();
    map.insert("sub".to_owned(), json!(subject));
    map.insert("iss".to_owned(), json!(issuer));
    map.insert("aud".to_owned(), json!(audience));
    map.insert("nonce".to_owned(), json!(nonce));
    map.insert("iat".to_owned(), json!(now));
    map.insert("exp".to_owned(), json!(now + 300));
    if let Some(email) = email {
        map.insert("email".to_owned(), json!(email));
        map.insert("email_verified".to_owned(), verified);
    }
    Value::Object(map)
}

fn sign_rsa(claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("m1-test-key".to_owned());
    let key = EncodingKey::from_rsa_pem(RSA_PRIVATE)
        .unwrap_or_else(|_| EncodingKey::from_secret(b"rsa-fallback"));
    jsonwebtoken::encode(&header, claims, &key).unwrap_or_default()
}

fn sign_es256(claims: &Value) -> String {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("apple-test-key".to_owned());
    let key = EncodingKey::from_ec_pem(EC_PRIVATE.as_bytes())
        .unwrap_or_else(|_| EncodingKey::from_secret(b"ec-fallback"));
    jsonwebtoken::encode(&header, claims, &key).unwrap_or_default()
}

async fn google_jwks() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], RSA_JWKS)
}

async fn apple_jwks() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], EC_JWKS)
}

async fn enterprise_jwks() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], RSA_JWKS)
}

async fn google_token(State(mock): State<Mock>, body: Bytes) -> Json<Value> {
    let form = parse_form(&body);
    let nonce = form.get("code").cloned().unwrap_or_default();
    let data = lock(&mock.data).clone();
    let claims = claims(
        &format!("{}/google", mock.base),
        "google-client",
        &data.google_subject,
        &nonce,
        &data.google_email,
        json!(data.google_email_verified),
    );
    Json(json!({ "id_token": sign_rsa(&claims), "access_token": "google-access" }))
}

async fn apple_token(State(mock): State<Mock>, body: Bytes) -> Json<Value> {
    let form = parse_form(&body);
    let nonce = form.get("code").cloned().unwrap_or_default();
    let data = lock(&mock.data).clone();
    // Apple sends `email_verified` as the string "true".
    let claims = claims(
        &format!("{}/apple", mock.base),
        "apple-client",
        &data.apple_subject,
        &nonce,
        &data.apple_email,
        if data.apple_email_verified {
            json!("true")
        } else {
            json!("false")
        },
    );
    Json(json!({ "id_token": sign_es256(&claims), "access_token": "apple-access" }))
}

async fn github_token() -> Json<Value> {
    Json(json!({ "access_token": "gho_test", "token_type": "bearer", "scope": "user:email" }))
}

async fn github_user(State(mock): State<Mock>, headers: HeaderMap) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer gho_test");
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let data = lock(&mock.data).clone();
    Json(json!({
        "id": data.github_id,
        "login": data.github_login,
        "name": data.github_login,
        "email": data.github_email,
    }))
    .into_response()
}

async fn github_emails(State(mock): State<Mock>, headers: HeaderMap) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer gho_test");
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let data = lock(&mock.data).clone();
    let mut entries = Vec::new();
    if let Some(email) = &data.github_email {
        entries.push(json!({
            "email": email,
            "primary": data.github_primary,
            "verified": data.github_verified,
        }));
    }
    // A non-primary verified decoy must never be selected.
    entries.push(json!({
        "email": format!("decoy-{}@example.test", data.github_id),
        "primary": false,
        "verified": true,
    }));
    Json(Value::Array(entries)).into_response()
}

async fn enterprise_discovery(State(mock): State<Mock>) -> Json<Value> {
    Json(json!({
        "issuer": format!("{}/enterprise", mock.base),
        "authorization_endpoint": format!("{}/enterprise/authorize", mock.base),
        "token_endpoint": format!("{}/enterprise/token", mock.base),
        "jwks_uri": format!("{}/enterprise/jwks", mock.base),
    }))
}

async fn enterprise_token(State(mock): State<Mock>, body: Bytes) -> Json<Value> {
    let form = parse_form(&body);
    let nonce = form.get("code").cloned().unwrap_or_default();
    let data = lock(&mock.data).clone();
    let claims = claims(
        &format!("{}/enterprise", mock.base),
        "enterprise-client",
        &data.enterprise_subject,
        &nonce,
        &data.enterprise_email,
        json!(data.enterprise_email_verified),
    );
    Json(json!({ "id_token": sign_rsa(&claims), "access_token": "enterprise-access" }))
}

fn mock_router(mock: Mock) -> Router {
    Router::new()
        .route("/google/jwks", get(google_jwks))
        .route("/google/token", post(google_token))
        .route("/apple/jwks", get(apple_jwks))
        .route("/apple/token", post(apple_token))
        .route("/github/token", post(github_token))
        .route("/github/user", get(github_user))
        .route("/github/user/emails", get(github_emails))
        .route(
            "/enterprise/.well-known/openid-configuration",
            get(enterprise_discovery),
        )
        .route("/enterprise/jwks", get(enterprise_jwks))
        .route("/enterprise/token", post(enterprise_token))
        .with_state(mock)
}

// ---------------------------------------------------------------------------
// Harness.
// ---------------------------------------------------------------------------

struct Harness {
    app: Router,
    pool: DbPool,
    migrator: DbPool,
    mock: Mock,
    dns: Arc<Mutex<Vec<String>>>,
}

async fn harness(edition: Edition, enable_social: bool) -> TestResult<Option<Harness>> {
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL").ok();
    let app_url = std::env::var("DATABASE_URL").ok();
    let (Some(migrator_url), Some(app_url)) = (migrator_url, app_url) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 12).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let data = Arc::new(Mutex::new(MockData::default()));
    let mock = Mock {
        base: base.clone(),
        data: data.clone(),
    };
    let server = mock_router(mock.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, server).await;
    });

    let dns = Arc::new(Mutex::new(Vec::<String>::new()));
    let dns_for_config = dns.clone();
    let dns_lookup: DnsTxtLookup = Arc::new(move |_domain: String| {
        let records = dns_for_config.clone();
        Box::pin(async move { lock(&records).clone() })
    });

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let config = FederationConfig {
        auth_origin: Some("http://localhost:8080".to_owned()),
        dev_insecure_cookie: true,
        enable_social,
        google: Some(GoogleProvider {
            client_id: "google-client".to_owned(),
            client_secret: "google-secret".to_owned(),
            authorize_url: format!("{base}/google/authorize"),
            token_url: format!("{base}/google/token"),
            jwks_url: format!("{base}/google/jwks"),
            issuer: format!("{base}/google"),
        }),
        apple: Some(AppleProvider {
            client_id: "apple-client".to_owned(),
            team_id: "TEAMID1234".to_owned(),
            key_id: "apple-test-key".to_owned(),
            private_key_pem: EC_PRIVATE.to_owned(),
            authorize_url: format!("{base}/apple/authorize"),
            token_url: format!("{base}/apple/token"),
            jwks_url: format!("{base}/apple/jwks"),
            issuer: format!("{base}/apple"),
        }),
        github: Some(GithubProvider {
            client_id: "github-client".to_owned(),
            client_secret: "github-secret".to_owned(),
            authorize_url: format!("{base}/github/authorize"),
            token_url: format!("{base}/github/token"),
            api_base: format!("{base}/github"),
            issuer: format!("{base}/github"),
        }),
        test_http: Some(http),
        dns_txt_lookup: Some(dns_lookup),
    };
    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        edition,
        dev_insecure_cookie: true,
        federation: config,
        ..AppState::default()
    });
    Ok(Some(Harness {
        app,
        pool,
        migrator,
        mock,
        dns,
    }))
}

// ---------------------------------------------------------------------------
// HTTP helpers.
// ---------------------------------------------------------------------------

struct StartFlow {
    state: String,
    nonce: String,
    cookie: String,
}

fn query_param(location: &str, key: &str) -> Option<String> {
    let url = url::Url::parse(location).ok()?;
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

fn set_cookie_value(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            let (pair, _) = value.split_once(';')?;
            let (key, token) = pair.split_once('=')?;
            (key == name && !token.is_empty()).then(|| token.to_owned())
        })
}

fn attempt_cookie(response: &Response) -> Option<String> {
    set_cookie_value(response, DEV_ATTEMPT_COOKIE)
}

fn session_cookie(response: &Response) -> Option<String> {
    set_cookie_value(response, DEV_SESSION_COOKIE)
}

async fn start_social(harness: &Harness, provider: &str) -> TestResult<StartFlow> {
    let response = harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/v1/auth/oauth/{provider}/start"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    Ok(StartFlow {
        state: query_param(&location, "state").unwrap_or_default(),
        nonce: query_param(&location, "nonce").unwrap_or_default(),
        cookie: attempt_cookie(&response).unwrap_or_default(),
    })
}

async fn start_sso(harness: &Harness, domain: &str) -> TestResult<StartFlow> {
    let response = harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/v1/auth/sso/start?domain={domain}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    Ok(StartFlow {
        state: query_param(&location, "state").unwrap_or_default(),
        nonce: query_param(&location, "nonce").unwrap_or_default(),
        cookie: attempt_cookie(&response).unwrap_or_default(),
    })
}

async fn social_callback(
    harness: &Harness,
    provider: &str,
    flow: &StartFlow,
) -> TestResult<Response> {
    // GitHub has no nonce; the mock token endpoint ignores `code`, so any non-empty value works.
    let code = if flow.nonce.is_empty() {
        "github-test-code"
    } else {
        flow.nonce.as_str()
    };
    Ok(harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/auth/oauth/{provider}/callback?code={code}&state={}",
                    flow.state
                ))
                .header(
                    header::COOKIE,
                    format!("{DEV_ATTEMPT_COOKIE}={}", flow.cookie),
                )
                .body(Body::empty())?,
        )
        .await?)
}

async fn apple_callback(
    harness: &Harness,
    flow: &StartFlow,
    forged_user: &str,
) -> TestResult<Response> {
    Ok(harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/apple/callback")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(
                    header::COOKIE,
                    format!("{DEV_ATTEMPT_COOKIE}={}", flow.cookie),
                )
                .body(Body::from(format!(
                    "code={}&state={}&user={forged_user}",
                    flow.nonce, flow.state
                )))?,
        )
        .await?)
}

async fn sso_callback(harness: &Harness, flow: &StartFlow) -> TestResult<Response> {
    Ok(harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/auth/sso/callback?code={}&state={}",
                    flow.nonce, flow.state
                ))
                .header(
                    header::COOKIE,
                    format!("{DEV_ATTEMPT_COOKIE}={}", flow.cookie),
                )
                .body(Body::empty())?,
        )
        .await?)
}

fn location_of(response: &Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

async fn tenant_of(harness: &Harness, cookie: &str) -> TestResult<Uuid> {
    let response = harness
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me")
                .header(header::COOKIE, format!("{DEV_SESSION_COOKIE}={cookie}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "/v1/me must accept the session"
    );
    let bytes = response.into_body().collect().await?.to_bytes();
    let body: Value = serde_json::from_slice(&bytes)?;
    let tenant = body
        .get("tenantId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Ok(Uuid::parse_str(tenant)?)
}

async fn body_json(response: Response) -> TestResult<Value> {
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

// ---------------------------------------------------------------------------
// Seed helpers.
// ---------------------------------------------------------------------------

async fn new_tenant(pool: &DbPool, label: &str) -> TestResult<TenantId> {
    let id = TenantId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
        .bind(id.as_uuid())
        .bind(format!("{label}-{id}"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
    Ok(id)
}

async fn new_user(pool: &DbPool, email: &str, password_hash: Option<&str>) -> TestResult<UserId> {
    let id = UserId::new();
    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash) VALUES ($1, $2, $3, $4)",
    )
    .bind(id.as_uuid())
    .bind(email)
    .bind(email)
    .bind(password_hash)
    .execute(pool.raw_pool())
    .await?;
    Ok(id)
}

async fn add_membership(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    role_slug: &str,
    created_at: Option<DateTime<Utc>>,
) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status, created_at) \
         VALUES ($1, $2, $3, $4, 'active', COALESCE($5, now()))",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_slug)
    .bind(created_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn grant_admin(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    let role_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
         VALUES ($1, $2, 'admin', 'Admin', ARRAY['*'])",
    )
    .bind(role_id)
    .bind(tenant.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_id)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         VALUES ($1, $2, 'tenant', $3, 'user', $4, 'admin')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn admin_token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Web, "it-sso")
            .await?
            .access_token,
    )
}

async fn seed_personal_workspace(
    migrator: &DbPool,
    user: UserId,
    tenant: TenantId,
) -> TestResult<()> {
    sqlx::query("INSERT INTO personal_workspaces (user_id, tenant_id) VALUES ($1, $2)")
        .bind(user.as_uuid())
        .bind(tenant.as_uuid())
        .execute(migrator.raw_pool())
        .await?;
    Ok(())
}

async fn seed_social_identity(
    migrator: &DbPool,
    provider: &str,
    issuer: &str,
    subject: &str,
    user: UserId,
    email: &str,
) -> TestResult<()> {
    sqlx::query(
        "INSERT INTO social_identities \
           (provider, issuer, subject, user_id, verified_email, email_verified_at) \
         VALUES ($1, $2, $3, $4, $5, now())",
    )
    .bind(provider)
    .bind(issuer)
    .bind(subject)
    .bind(user.as_uuid())
    .bind(email)
    .execute(migrator.raw_pool())
    .await?;
    Ok(())
}

async fn seed_provider(
    pool: &DbPool,
    tenant: TenantId,
    kind: &str,
    domain: &str,
    issuer: &str,
    client_id: &str,
    enabled: bool,
) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    let token = format!("txt-{id}");
    let mut tx = pool.begin_tenant(tenant, None).await?;
    sqlx::query(
        "INSERT INTO identity_providers \
           (id, tenant_id, kind, display_name, issuer_url, client_id, pending_domain, \
            dns_txt_token, is_enabled) \
         VALUES ($1, $2, $3, 'Test IdP', $4, $5, $6, $7, false)",
    )
    .bind(id)
    .bind(tenant.as_uuid())
    .bind(kind)
    .bind(issuer)
    .bind(client_id)
    .bind(domain)
    .bind(&token)
    .execute(tx.conn())
    .await?;
    let outcome: String = sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, $3)")
        .bind(id)
        .bind(domain)
        .bind(&token)
        .fetch_one(tx.conn())
        .await?;
    assert_eq!(outcome, "confirmed");
    if enabled {
        sqlx::query("UPDATE identity_providers SET is_enabled = true WHERE id = $1")
            .bind(id)
            .execute(tx.conn())
            .await?;
    }
    tx.commit().await?;
    Ok(id)
}

async fn seed_user_identity(
    pool: &DbPool,
    tenant: TenantId,
    provider_id: Uuid,
    user: UserId,
    subject: &str,
) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO user_identities (id, tenant_id, provider_id, user_id, subject) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(provider_id)
    .bind(user.as_uuid())
    .bind(subject)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn count_social_identity(migrator: &DbPool, subject: &str) -> TestResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM social_identities WHERE provider = 'google' AND subject = $1",
    )
    .bind(subject)
    .fetch_one(migrator.raw_pool())
    .await?)
}

fn unique_email(label: &str) -> String {
    format!("{label}-{}@example.test", Uuid::now_v7())
}

fn unique_domain(label: &str) -> String {
    format!("{label}-{}.test", Uuid::now_v7())
}

// ---------------------------------------------------------------------------
// Gate #1: social login never inherits the oldest enterprise membership.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oldest_enterprise_membership_never_captures_social_login() -> TestResult<()> {
    let Some(h) = harness(Edition::Cloud, true).await? else {
        return Ok(());
    };
    let email = unique_email("gate1");
    let user = new_user(&h.pool, &email, None).await?;
    let acme = new_tenant(&h.pool, "Acme Enterprise").await?;
    let personal = new_tenant(&h.pool, "Personal").await?;
    // The enterprise membership is the OLDEST active membership: password sign-in would pick it.
    add_membership(
        &h.pool,
        acme,
        user,
        "member",
        Some(Utc::now() - Duration::days(30)),
    )
    .await?;
    add_membership(&h.pool, personal, user, "owner", Some(Utc::now())).await?;
    seed_personal_workspace(&h.migrator, user, personal).await?;
    let google_issuer = format!("{}/google", h.mock.base);
    seed_social_identity(
        &h.migrator,
        "google",
        &google_issuer,
        "gate1-sub",
        user,
        &email,
    )
    .await?;

    let flow = start_social(&h, "google").await?;
    {
        let mut data = lock(&h.mock.data);
        data.google_subject = "gate1-sub".to_owned();
        data.google_email = Some(email.clone());
        data.google_email_verified = true;
    }
    let response = social_callback(&h, "google", &flow).await?;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location_of(&response), "/");
    let cookie = session_cookie(&response).unwrap_or_default();
    assert!(
        !cookie.is_empty(),
        "social login must issue a session cookie"
    );
    let tenant = tenant_of(&h, &cookie).await?;
    assert_eq!(
        tenant,
        personal.as_uuid(),
        "social login must land in the personal workspace"
    );
    assert_ne!(
        tenant,
        acme.as_uuid(),
        "social login must NEVER land in the enterprise tenant"
    );
    {
        let mut tx = h.pool.begin_tenant(personal, Some(user)).await?;
        let method: String = sqlx::query_scalar(
            "SELECT auth_method FROM user_sessions WHERE tenant_id = $1 AND user_id = $2 \
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(personal.as_uuid())
        .bind(user.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(method, "social");
    }

    // The same user's enterprise OIDC login still lands in the enterprise tenant.
    let domain = unique_domain("acme");
    let provider = seed_provider(
        &h.pool,
        acme,
        "oidc",
        &domain,
        &format!("{}/enterprise", h.mock.base),
        "enterprise-client",
        true,
    )
    .await?;
    seed_user_identity(&h.pool, acme, provider, user, "ent-sub").await?;
    let sso_flow = start_sso(&h, &domain).await?;
    {
        let mut data = lock(&h.mock.data);
        data.enterprise_subject = "ent-sub".to_owned();
        data.enterprise_email = Some(email.clone());
        data.enterprise_email_verified = true;
    }
    let enterprise = sso_callback(&h, &sso_flow).await?;
    assert_eq!(enterprise.status(), StatusCode::SEE_OTHER);
    assert_eq!(location_of(&enterprise), "/");
    let enterprise_cookie = session_cookie(&enterprise).unwrap_or_default();
    assert_eq!(tenant_of(&h, &enterprise_cookie).await?, acme.as_uuid());
    {
        let mut tx = h.pool.begin_tenant(acme, Some(user)).await?;
        let (method, auth_provider): (String, Option<Uuid>) = sqlx::query_as(
            "SELECT auth_method, auth_provider_id FROM user_sessions \
             WHERE tenant_id = $1 AND user_id = $2 ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(acme.as_uuid())
        .bind(user.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(method, "enterprise_oidc");
        assert_eq!(auth_provider, Some(provider));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Cloud adapters: Google, GitHub, Apple + replay/concurrency.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn google_and_github_flows_replay_and_concurrent_callbacks() -> TestResult<()> {
    let Some(h) = harness(Edition::Cloud, true).await? else {
        return Ok(());
    };

    // Google creates a personal workspace.
    let email = unique_email("google");
    let flow = start_social(&h, "google").await?;
    {
        let mut data = lock(&h.mock.data);
        data.google_subject = format!("google-{}", Uuid::now_v7());
        data.google_email = Some(email.clone());
        data.google_email_verified = true;
    }
    let response = social_callback(&h, "google", &flow).await?;
    assert_eq!(location_of(&response), "/");
    let cookie = session_cookie(&response).unwrap_or_default();
    let personal = tenant_of(&h, &cookie).await?;
    let slug: String = sqlx::query_scalar("SELECT slug FROM tenants WHERE id = $1")
        .bind(personal)
        .fetch_one(h.pool.raw_pool())
        .await?;
    assert!(
        slug.starts_with("personal-"),
        "personal workspace slug: {slug}"
    );

    // Replaying the consumed state is rejected without a second session.
    let replay = social_callback(&h, "google", &flow).await?;
    assert_eq!(replay.status(), StatusCode::SEE_OTHER);
    assert_eq!(location_of(&replay), "/login?auth_error=expired");
    assert!(session_cookie(&replay).is_none());

    // Two concurrent callbacks with identical state: exactly one wins.
    let concurrent = start_social(&h, "google").await?;
    {
        let mut data = lock(&h.mock.data);
        data.google_subject = format!("google-{}", Uuid::now_v7());
        data.google_email = Some(unique_email("concurrent"));
        data.google_email_verified = true;
    }
    let (left, right) = tokio::join!(
        social_callback(&h, "google", &concurrent),
        social_callback(&h, "google", &concurrent)
    );
    let mut locations = vec![location_of(&left?), location_of(&right?)];
    locations.sort();
    assert_eq!(
        locations,
        vec!["/".to_owned(), "/login?auth_error=expired".to_owned()]
    );

    // GitHub resolves the immutable numeric id and the single primary+verified email.
    let github_email = unique_email("github");
    let github_flow = start_social(&h, "github").await?;
    {
        let mut data = lock(&h.mock.data);
        data.github_id = (Uuid::now_v7().as_u128() % 1_000_000_000) as i64 + 1;
        data.github_login = "octocat".to_owned();
        data.github_email = Some(github_email.clone());
        data.github_primary = true;
        data.github_verified = true;
    }
    let github = social_callback(&h, "github", &github_flow).await?;
    assert_eq!(location_of(&github), "/");
    let github_cookie = session_cookie(&github).unwrap_or_default();
    let _ = tenant_of(&h, &github_cookie).await?;

    // An unverified primary email cannot create a new social user.
    let rejected_flow = start_social(&h, "github").await?;
    {
        let mut data = lock(&h.mock.data);
        data.github_id += 1;
        data.github_email = Some(unique_email("github-unverified"));
        data.github_primary = true;
        data.github_verified = false;
    }
    let rejected = social_callback(&h, "github", &rejected_flow).await?;
    assert_eq!(location_of(&rejected), "/login?auth_error=email_unverified");
    assert!(session_cookie(&rejected).is_none());
    Ok(())
}

#[tokio::test]
async fn apple_form_post_private_relay_repeat_login_and_forged_user() -> TestResult<()> {
    let Some(h) = harness(Edition::Cloud, true).await? else {
        return Ok(());
    };
    let relay_email = format!("relay-{}@privaterelay.appleid.com", Uuid::now_v7());
    let subject = format!("apple-{}", Uuid::now_v7());
    let flow = start_social(&h, "apple").await?;
    {
        let mut data = lock(&h.mock.data);
        data.apple_subject = subject.clone();
        data.apple_email = Some(relay_email.clone());
        data.apple_email_verified = true;
    }
    // A forged `user.email` must be ignored entirely.
    let response = apple_callback(
        &h,
        &flow,
        r#"{"name":{"firstName":"Mallory"},"email":"mallory@evil.test"}"#,
    )
    .await?;
    assert_eq!(location_of(&response), "/");
    let cookie = session_cookie(&response).unwrap_or_default();
    let tenant = tenant_of(&h, &cookie).await?;
    let stored_email: String = sqlx::query_scalar(
        "SELECT verified_email FROM social_identities WHERE provider = 'apple' AND subject = $1",
    )
    .bind(&subject)
    .fetch_one(h.migrator.raw_pool())
    .await?;
    assert_eq!(
        stored_email, relay_email,
        "forged posted email must be ignored"
    );
    let is_relay: bool = sqlx::query_scalar(
        "SELECT is_private_relay FROM social_identities WHERE provider = 'apple' AND subject = $1",
    )
    .bind(&subject)
    .fetch_one(h.migrator.raw_pool())
    .await?;
    assert!(is_relay);

    // Repeat login by `sub` with no email at all still resolves the same user.
    let repeat = start_social(&h, "apple").await?;
    {
        let mut data = lock(&h.mock.data);
        data.apple_subject = subject.clone();
        data.apple_email = None;
        data.apple_email_verified = false;
    }
    let again = apple_callback(&h, &repeat, "{}").await?;
    assert_eq!(location_of(&again), "/");
    let repeat_cookie = session_cookie(&again).unwrap_or_default();
    assert_eq!(tenant_of(&h, &repeat_cookie).await?, tenant);

    // A missing attempt cookie can never consume the state.
    let missing = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/oauth/apple/callback")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "code={}&state={}",
                    repeat.nonce, repeat.state
                )))?,
        )
        .await?;
    assert_eq!(location_of(&missing), "/login?auth_error=expired");
    Ok(())
}

// ---------------------------------------------------------------------------
// Email collision + concurrent provisioning idempotency.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn email_collision_requires_link_and_concurrent_subject_is_idempotent() -> TestResult<()> {
    let Some(h) = harness(Edition::Cloud, true).await? else {
        return Ok(());
    };
    let email = unique_email("alice");
    let password_hash = hash_password("S3cure-alice-pass!").await?;
    let _existing = new_user(&h.pool, &email, Some(&password_hash)).await?;

    let subject = format!("google-collision-{}", Uuid::now_v7());
    let flow = start_social(&h, "google").await?;
    {
        let mut data = lock(&h.mock.data);
        data.google_subject = subject.clone();
        data.google_email = Some(email.clone());
        data.google_email_verified = true;
    }
    let response = social_callback(&h, "google", &flow).await?;
    assert_eq!(location_of(&response), "/login?auth_error=link_required");
    assert!(session_cookie(&response).is_none());
    assert_eq!(
        count_social_identity(&h.migrator, &subject).await?,
        0,
        "an email collision must never attach a social identity"
    );

    // Two concurrent callbacks for the SAME brand-new subject create exactly one user and tenant.
    let race_email = unique_email("race");
    let race_subject = format!("google-race-{}", Uuid::now_v7());
    let first = start_social(&h, "google").await?;
    let second = start_social(&h, "google").await?;
    {
        let mut data = lock(&h.mock.data);
        data.google_subject = race_subject.clone();
        data.google_email = Some(race_email.clone());
        data.google_email_verified = true;
    }
    let (left, right) = tokio::join!(
        social_callback(&h, "google", &first),
        social_callback(&h, "google", &second)
    );
    assert_eq!(location_of(&left?), "/");
    assert_eq!(location_of(&right?), "/");

    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE email_lower = lower($1)")
        .bind(&race_email)
        .fetch_one(h.pool.raw_pool())
        .await?;
    assert_eq!(
        users, 1,
        "concurrent provisioning must create exactly one user"
    );
    assert_eq!(count_social_identity(&h.migrator, &race_subject).await?, 1);
    let workspaces: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM personal_workspaces pw JOIN users u ON u.id = pw.user_id \
         WHERE u.email_lower = lower($1)",
    )
    .bind(&race_email)
    .fetch_one(h.migrator.raw_pool())
    .await?;
    assert_eq!(
        workspaces, 1,
        "concurrent provisioning must create one personal workspace"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Edition gating, discovery, and the Enterprise SSO admin lifecycle.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn edition_gating_providers_discovery_and_admin_sso() -> TestResult<()> {
    let Some(onprem) = harness(Edition::Onprem, false).await? else {
        return Ok(());
    };
    let providers = onprem
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/auth/providers")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(providers.status(), StatusCode::OK);
    assert_eq!(body_json(providers).await?, json!({ "social": [] }));
    let blocked = onprem
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/auth/oauth/google/start")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(blocked.status(), StatusCode::NOT_FOUND);

    let Some(h) = harness(Edition::Cloud, false).await? else {
        return Ok(());
    };
    let providers = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/auth/providers")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(
        body_json(providers).await?,
        json!({ "social": ["google", "apple", "github"] })
    );

    let tenant = new_tenant(&h.pool, "Admin SSO").await?;
    let admin = new_user(&h.pool, &unique_email("admin"), None).await?;
    add_membership(&h.pool, tenant, admin, "admin", None).await?;
    grant_admin(&h.pool, tenant, admin).await?;
    let token = admin_token(&h.pool, tenant, admin).await?;

    // Discovery accepts a full work email and a bare domain; SAML is suppressed.
    let domain = unique_domain("discover");
    seed_provider(
        &h.pool,
        tenant,
        "oidc",
        &domain,
        "https://idp.example.test",
        "discover-client",
        true,
    )
    .await?;
    let saml_domain = unique_domain("saml");
    seed_provider(
        &h.pool,
        tenant,
        "saml",
        &saml_domain,
        "https://saml.example.test",
        "saml-client",
        true,
    )
    .await?;
    for body in [
        json!({ "email": format!("dina@{domain}") }),
        json!({ "domain": domain }),
    ] {
        let response = h
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/sso/discover")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))?,
            )
            .await?;
        let discovered = body_json(response).await?;
        assert_eq!(discovered.get("mode").and_then(Value::as_str), Some("oidc"));
        assert_eq!(
            discovered.get("startPath").and_then(Value::as_str),
            Some(format!("/v1/auth/sso/start?domain={domain}").as_str())
        );
    }
    let saml = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/sso/discover")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "domain": saml_domain }).to_string()))?,
        )
        .await?;
    assert_eq!(
        body_json(saml).await?.get("mode").and_then(Value::as_str),
        Some("password")
    );

    // SAML provider creation is rejected until implemented.
    let saml_create = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/admin/sso")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "saml", "displayName": "SAML", "issuerUrl": "https://saml.example.test",
                        "clientId": "saml-client"
                    })
                    .to_string(),
                ))?,
        )
        .await?;
    assert_eq!(saml_create.status(), StatusCode::BAD_REQUEST);

    // Create -> verify domain -> enable, with a write-only client secret.
    let admin_domain = unique_domain("acme-admin");
    let created = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/admin/sso")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "oidc", "displayName": "Acme IdP",
                        "issuerUrl": "https://idp.example.test", "clientId": "acme-client",
                        "pendingDomain": admin_domain
                    })
                    .to_string(),
                ))?,
        )
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = body_json(created).await?;
    let provider_id = created
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let dns_token = created
        .get("dnsTxtToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(dns_token.starts_with("rantai-verify="));
    assert!(created.get("clientSecret").is_none());
    assert!(created.get("clientSecretEnvelope").is_none());

    // Enabling before a verified domain is refused.
    let premature = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/v1/admin/sso/{provider_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "isEnabled": true }).to_string()))?,
        )
        .await?;
    assert_eq!(premature.status(), StatusCode::BAD_REQUEST);

    *lock(&h.dns) = vec![dns_token];
    let verified = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/admin/sso/{provider_id}/verify-domain"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(verified.status(), StatusCode::OK);
    let verified = body_json(verified).await?;
    assert_eq!(
        verified
            .get("verifiedDomains")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert!(verified.get("pendingDomain").is_some_and(Value::is_null));
    assert!(verified.get("dnsTxtToken").is_some_and(Value::is_null));

    // Another tenant claiming the same domain gets 409 Conflict.
    let other_tenant = new_tenant(&h.pool, "Competing Tenant").await?;
    let other_admin = new_user(&h.pool, &unique_email("other-admin"), None).await?;
    add_membership(&h.pool, other_tenant, other_admin, "admin", None).await?;
    grant_admin(&h.pool, other_tenant, other_admin).await?;
    let other_token = admin_token(&h.pool, other_tenant, other_admin).await?;
    let competing = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/admin/sso")
                .header(header::AUTHORIZATION, format!("Bearer {other_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "oidc", "displayName": "Competing IdP",
                        "issuerUrl": "https://other-idp.example.test", "clientId": "other-client",
                        "pendingDomain": admin_domain
                    })
                    .to_string(),
                ))?,
        )
        .await?;
    let competing = body_json(competing).await?;
    let competing_id = competing
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let competing_dns = competing
        .get("dnsTxtToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    *lock(&h.dns) = vec![competing_dns];
    let conflict = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/admin/sso/{competing_id}/verify-domain"))
                .header(header::AUTHORIZATION, format!("Bearer {other_token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    // Enable and rotate the write-only secret; the secret is never returned.
    let patched = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/v1/admin/sso/{provider_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "isEnabled": true, "clientSecret": "s3cret-value" }).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);
    let patched = body_json(patched).await?;
    assert_eq!(
        patched.get("isEnabled").and_then(Value::as_bool),
        Some(true)
    );
    assert!(patched.get("clientSecret").is_none());
    assert!(patched.get("clientSecretEnvelope").is_none());

    // `require_enterprise_sso` blocks password login for that tenant.
    sqlx::query("UPDATE tenants SET require_enterprise_sso = true WHERE id = $1")
        .bind(tenant.as_uuid())
        .execute(h.pool.raw_pool())
        .await?;
    let member_email = unique_email("member");
    let member_hash = hash_password("S3cure-member-pass!").await?;
    let member = new_user(&h.pool, &member_email, Some(&member_hash)).await?;
    add_membership(&h.pool, tenant, member, "member", None).await?;
    let login = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "email": member_email, "password": "S3cure-member-pass!" }).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(login.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        body_json(login)
            .await?
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str),
        Some("permission_denied")
    );
    Ok(())
}

#[test]
fn openapi_registers_federation_paths() {
    let (_, openapi) = build_router_and_openapi(AppState::default());
    for path in [
        "/v1/auth/providers",
        "/v1/auth/oauth/{provider}/start",
        "/v1/auth/oauth/{provider}/callback",
        "/v1/auth/oauth/apple/callback",
        "/v1/auth/sso/start",
        "/v1/auth/sso/callback",
        "/v1/admin/sso/{id}/verify-domain",
        "/v1/admin/sso/{id}",
    ] {
        assert!(
            openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }
}
