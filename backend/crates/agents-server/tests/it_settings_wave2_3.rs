//! Live PostgreSQL 18 contract tests for Settings Wave 2 + Wave 3.
//!
//! Proves end-to-end, against the real schema and RLS:
//! - Account self-service: password change verifies the current password, revokes every other
//!   session, TOTP enrollment verifies a real RFC 6238 code, API keys return their secret once and
//!   never afterwards, the last sign-in method refuses to unlink, and a personal export downloads
//!   with zero credential material.
//! - Memory Studio Wave 2: composite-keyset paging over `(pinned, updated_at, id)` is lossless
//!   under timestamp ties, `q` filters server-side, and `command-preview` reports what a
//!   destructive command *would* touch without mutating anything.
//! - Governance / usage / billing Wave 3: governance writes are admin-only, the training opt-in
//!   records a consent event, `usage/summary` reconciles with `usage/export.csv`, billing reads
//!   real rows, and a cross-tenant receipt is a 404.
//! - SSO: `PATCH clientSecret` stores AES-256-GCM ciphertext whose AAD is bound to the tenant.
//!
//! Skips only when the DB URLs are absent outside CI (same guard as `tests/it_settings_sota.rs`).

use std::error::Error;

use agents_auth::password::{hash_password, verify_password};
use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_me::security::totp;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use chrono::{DateTime, Duration, Utc};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const ADMIN_PASSWORD: &str = "Admin-password-123!";
const MEMBER_PASSWORD: &str = "Member-password-123!";

struct Fx {
    /// Migrator/superuser pool: seeds tables the app role may read but must not write.
    migrator: DbPool,
    pool: DbPool,
    tenant: TenantId,
    admin: UserId,
    admin_token: String,
    member: UserId,
    member_token: String,
    app: Router,
    openapi: utoipa::openapi::OpenApi,
}

fn request(method: Method, uri: &str, token: &str) -> TestResult<Request<Body>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())?)
}

fn request_json(method: Method, uri: &str, token: &str, body: &Value) -> TestResult<Request<Body>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?)
}

async fn body_text(res: Response) -> TestResult<(StatusCode, axum::http::HeaderMap, String)> {
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok((status, headers, String::from_utf8(bytes.to_vec())?))
}

async fn body_json<T: for<'de> Deserialize<'de>>(res: Response) -> TestResult<T> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

async fn call_as(
    f: &Fx,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> TestResult<StatusCode> {
    let req = match body {
        Some(value) => request_json(method, uri, token, value)?,
        None => request(method, uri, token)?,
    };
    Ok(f.app.clone().oneshot(req).await?.status())
}

async fn json_as<T: for<'de> Deserialize<'de>>(
    f: &Fx,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> TestResult<T> {
    let req = match body {
        Some(value) => request_json(method, uri, token, value)?,
        None => request(method, uri, token)?,
    };
    body_json(f.app.clone().oneshot(req).await?).await
}

async fn call(f: &Fx, method: Method, uri: &str, body: Option<&Value>) -> TestResult<StatusCode> {
    call_as(f, &f.admin_token, method, uri, body).await
}

async fn json_call<T: for<'de> Deserialize<'de>>(
    f: &Fx,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> TestResult<T> {
    json_as(f, &f.admin_token, method, uri, body).await
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    code: String,
    #[serde(default)]
    errors: Vec<FieldErrorBody>,
}

#[derive(Debug, Deserialize)]
struct FieldErrorBody {
    field: String,
    code: String,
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

async fn new_tenant(pool: &DbPool, label: &str) -> TestResult<TenantId> {
    let tenant = TenantId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
        .bind(tenant.as_uuid())
        .bind(format!("{label}-{tenant}"))
        .bind(format!("{label} {tenant}"))
        .execute(pool.raw_pool())
        .await?;
    Ok(tenant)
}

async fn new_user(pool: &DbPool, label: &str, password: Option<&str>) -> TestResult<UserId> {
    let user = UserId::new();
    let email = format!("{label}-{user}@example.test");
    let password_hash = match password {
        Some(plain) => Some(hash_password(plain).await?),
        None => None,
    };
    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash) VALUES ($1, $2, $3, $4)",
    )
    .bind(user.as_uuid())
    .bind(&email)
    .bind(label)
    .bind(password_hash.as_deref())
    .execute(pool.raw_pool())
    .await?;
    Ok(user)
}

async fn add_membership(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    role_slug: &str,
) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, $4, 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_slug)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn fixture() -> TestResult<Option<Fx>> {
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
    let pool = DbPool::connect(&app_url, 8).await?;

    let tenant = new_tenant(&pool, "wave2-3").await?;
    let admin = new_user(&pool, "admin", Some(ADMIN_PASSWORD)).await?;
    let member = new_user(&pool, "member", Some(MEMBER_PASSWORD)).await?;
    add_membership(&pool, tenant, admin, "admin").await?;
    add_membership(&pool, tenant, member, "member").await?;
    grant_admin(&pool, tenant, admin).await?;

    let admin_token = SessionService::issue_bearer_session(
        &pool,
        tenant,
        admin,
        ClientKind::Web,
        "wave2-3-admin",
    )
    .await?
    .access_token;
    let member_token = SessionService::issue_bearer_session(
        &pool,
        tenant,
        member,
        ClientKind::Web,
        "wave2-3-member",
    )
    .await?
    .access_token;
    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });
    Ok(Some(Fx {
        migrator,
        pool,
        tenant,
        admin,
        admin_token,
        member,
        member_token,
        app,
        openapi,
    }))
}

async fn count_audit(f: &Fx, action: &str) -> TestResult<i64> {
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.admin)).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE tenant_id = $1 AND action = $2",
    )
    .bind(f.tenant.as_uuid())
    .bind(action)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

// ---------------------------------------------------------------------------
// 1. Account security
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePassword {
    ok: bool,
    revoked_other_sessions: i64,
}

#[tokio::test]
async fn password_change_verifies_current_and_revokes_other_sessions() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let other = SessionService::issue_bearer_session(
        &f.pool,
        f.tenant,
        f.admin,
        ClientKind::Mobile,
        "other-phone",
    )
    .await?;

    let wrong = f
        .app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/me/password",
            &f.admin_token,
            &json!({"currentPassword": "not-the-password", "newPassword": "Brand-new-pass-1"}),
        )?)
        .await?;
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    let envelope: ErrorEnvelope = body_json(wrong).await?;
    assert_eq!(envelope.error.code, "invalid_request");
    assert!(
        envelope
            .error
            .errors
            .iter()
            .any(|field| field.field == "currentPassword" && field.code == "invalid_password"),
        "wrong current password must be a field error"
    );

    // Too short is rejected before any hash is written.
    assert_eq!(
        call(
            &f,
            Method::POST,
            "/v1/me/password",
            Some(&json!({"currentPassword": ADMIN_PASSWORD, "newPassword": "short"})),
        )
        .await?,
        StatusCode::BAD_REQUEST
    );

    let raw = f
        .app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/me/password",
            &f.admin_token,
            &json!({"currentPassword": ADMIN_PASSWORD, "newPassword": "Brand-new-pass-1"}),
        )?)
        .await?;
    assert_eq!(raw.status(), StatusCode::OK);
    let changed: ChangePassword = body_json(raw).await?;
    assert!(changed.ok);
    assert_eq!(changed.revoked_other_sessions, 1);

    // The stored hash changed and verifies the new password only.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.admin)).await?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
            .bind(f.admin.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .flatten();
    tx.commit().await?;
    let stored = stored.ok_or("password hash missing after change")?;
    assert!(verify_password("Brand-new-pass-1", &stored).await?);
    assert!(!verify_password(ADMIN_PASSWORD, &stored).await?);

    // The other device is signed out; the caller's own session still works.
    assert_eq!(
        call_as(&f, &other.access_token, Method::GET, "/v1/me", None).await?,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call_as(&f, &f.admin_token, Method::GET, "/v1/me", None).await?,
        StatusCode::OK
    );
    assert_eq!(count_audit(&f, "account.password.changed").await?, 1);
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MfaStatus {
    enabled: bool,
    recovery_codes_remaining: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MfaEnrollment {
    secret_base32: String,
    otpauth_uri: String,
    recovery_codes: Vec<String>,
}

#[tokio::test]
async fn totp_enrollment_verifies_a_real_rfc6238_code() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let before: MfaStatus = json_call(&f, Method::GET, "/v1/me/mfa", None).await?;
    assert!(!before.enabled);
    assert_eq!(before.recovery_codes_remaining, 0);

    let enrolled: MfaEnrollment =
        json_call(&f, Method::POST, "/v1/me/mfa/totp/enroll", Some(&json!({}))).await?;
    assert_eq!(enrolled.secret_base32.len(), 32);
    assert_eq!(enrolled.recovery_codes.len(), 8);
    assert!(enrolled.otpauth_uri.starts_with("otpauth://totp/"));
    assert!(enrolled.otpauth_uri.contains(&enrolled.secret_base32));

    let pending: MfaStatus = json_call(&f, Method::GET, "/v1/me/mfa", None).await?;
    assert!(!pending.enabled, "MFA stays off until a code is verified");
    assert_eq!(pending.recovery_codes_remaining, 8);

    // A six-digit code that is not the current one is rejected.
    let now_seconds = u64::try_from(Utc::now().timestamp())?;
    let expected = totp::code_for_base32(&enrolled.secret_base32, now_seconds)
        .ok_or("could not compute the TOTP code from the enrollment secret")?;
    let wrong = if expected == "000000" {
        "111111"
    } else {
        "000000"
    };
    assert_eq!(
        call(
            &f,
            Method::POST,
            "/v1/me/mfa/totp/verify",
            Some(&json!({"code": wrong}))
        )
        .await?,
        StatusCode::BAD_REQUEST
    );

    let verified: Value = json_call(
        &f,
        Method::POST,
        "/v1/me/mfa/totp/verify",
        Some(&json!({"code": expected})),
    )
    .await?;
    assert_eq!(verified.get("enabled").and_then(Value::as_bool), Some(true));

    let enabled: MfaStatus = json_call(&f, Method::GET, "/v1/me/mfa", None).await?;
    assert!(enabled.enabled);
    assert_eq!(enabled.recovery_codes_remaining, 8);
    assert_eq!(count_audit(&f, "account.mfa.enabled").await?, 1);

    // Disabling requires re-authentication: a wrong password is refused, the right one works.
    assert_eq!(
        call(
            &f,
            Method::DELETE,
            "/v1/me/mfa",
            Some(&json!({"password": "definitely-wrong"})),
        )
        .await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &f,
            Method::DELETE,
            "/v1/me/mfa",
            Some(&json!({"password": ADMIN_PASSWORD})),
        )
        .await?,
        StatusCode::NO_CONTENT
    );
    let disabled: MfaStatus = json_call(&f, Method::GET, "/v1/me/mfa", None).await?;
    assert!(!disabled.enabled);
    assert_eq!(disabled.recovery_codes_remaining, 0);
    assert_eq!(count_audit(&f, "account.mfa.disabled").await?, 1);
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiKeyRow {
    id: Uuid,
    name: String,
    key_prefix: String,
    scopes: Vec<String>,
    revoked_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiKeyCreated {
    key: ApiKeyRow,
    secret: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiKeys {
    data: Vec<ApiKeyRow>,
}

#[tokio::test]
async fn api_key_secret_is_returned_once_and_never_again() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let created_raw = f
        .app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/me/api-keys",
            &f.member_token,
            &json!({"name": "CI token", "scopes": ["chat:read"], "expiresInDays": 30}),
        )?)
        .await?;
    assert_eq!(created_raw.status(), StatusCode::CREATED);
    let created: ApiKeyCreated = body_json(created_raw).await?;
    assert!(created.secret.starts_with("rai_pat_"));
    assert_eq!(created.key.key_prefix.len(), 12);
    assert!(created.secret.starts_with(&created.key.key_prefix));
    assert_eq!(created.key.scopes, vec!["chat:read"]);

    // The list never carries the secret or the hash, and the raw secret is not in the table.
    let listed_raw = f
        .app
        .clone()
        .oneshot(request(Method::GET, "/v1/me/api-keys", &f.member_token)?)
        .await?;
    let (status, _headers, listed_text) = body_text(listed_raw).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!listed_text.contains(&created.secret));
    assert!(!listed_text.contains("keyHash"));
    let listed: ApiKeys = serde_json::from_str(&listed_text)?;
    assert_eq!(listed.data.len(), 1);
    assert_eq!(
        listed.data.first().map(|row| row.name.as_str()),
        Some("CI token")
    );

    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.member)).await?;
    let (hash, stored_prefix): (Vec<u8>, String) =
        sqlx::query_as("SELECT key_hash, key_prefix FROM user_api_keys WHERE id = $1")
            .bind(created.key.id)
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(stored_prefix, created.key.key_prefix);
    assert_ne!(hash, created.secret.as_bytes().to_vec());
    assert_eq!(hash.len(), 32);

    // An unsupported scope is rejected rather than silently dropped.
    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::POST,
            "/v1/me/api-keys",
            Some(&json!({"name": "bad", "scopes": ["admin:all"]})),
        )
        .await?,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::DELETE,
            &format!("/v1/me/api-keys/{}", created.key.id),
            None,
        )
        .await?,
        StatusCode::NO_CONTENT
    );
    let after: ApiKeys = json_as(&f, &f.member_token, Method::GET, "/v1/me/api-keys", None).await?;
    assert!(
        after
            .data
            .first()
            .and_then(|row| row.revoked_at.clone())
            .is_some()
    );
    assert_eq!(count_audit(&f, "account.api_key.created").await?, 1);
    assert_eq!(count_audit(&f, "account.api_key.revoked").await?, 1);
    Ok(())
}

/// Seeds one linked identity and returns the verified email it used, so the test can assert on it.
async fn seed_social(migrator: &DbPool, provider: &str, user: UserId) -> TestResult<String> {
    // The identity key is global `(provider, issuer, subject)`; a unique subject keeps repeated
    // local runs from colliding.
    let subject = format!("{provider}-{}", Uuid::now_v7());
    let email = format!("{subject}@example.test");
    sqlx::query(
        "INSERT INTO social_identities \
           (provider, issuer, subject, user_id, verified_email, email_verified_at) \
         VALUES ($1, $2, $3, $4, $5, now())",
    )
    .bind(provider)
    .bind(format!("https://{provider}.example"))
    .bind(&subject)
    .bind(user.as_uuid())
    .bind(&email)
    .execute(migrator.raw_pool())
    .await?;
    Ok(email)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkedAccount {
    provider: String,
    verified_email: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkedAccounts {
    has_password: bool,
    social: Vec<LinkedAccount>,
}

#[tokio::test]
async fn unlinking_the_last_auth_method_is_refused() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    // A social-only account: no password, one linked identity.
    let social_only = new_user(&f.pool, "social-only", None).await?;
    add_membership(&f.pool, f.tenant, social_only, "member").await?;
    let google_email = seed_social(&f.migrator, "google", social_only).await?;
    let token = SessionService::issue_bearer_session(
        &f.pool,
        f.tenant,
        social_only,
        ClientKind::Web,
        "social-only",
    )
    .await?
    .access_token;

    let linked: LinkedAccounts =
        json_as(&f, &token, Method::GET, "/v1/me/linked-accounts", None).await?;
    assert!(!linked.has_password);
    assert_eq!(linked.social.len(), 1);
    assert_eq!(
        linked.social.first().map(|row| row.provider.as_str()),
        Some("google")
    );
    assert_eq!(
        linked
            .social
            .first()
            .and_then(|row| row.verified_email.as_deref()),
        Some(google_email.as_str())
    );

    // Refused: removing it would lock the account out permanently.
    let refused = f
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            "/v1/me/linked-accounts/google",
            &token,
        )?)
        .await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let envelope: ErrorEnvelope = body_json(refused).await?;
    assert!(
        envelope
            .error
            .errors
            .iter()
            .any(|field| field.code == "last_auth_method"),
        "the refusal must name the lockout reason"
    );
    let still: LinkedAccounts =
        json_as(&f, &token, Method::GET, "/v1/me/linked-accounts", None).await?;
    assert_eq!(
        still.social.len(),
        1,
        "a refused unlink must not delete the row"
    );

    // Positive control: once a password exists the same unlink succeeds.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(social_only)).await?;
    let new_hash = hash_password("Now-has-a-password-1").await?;
    sqlx::query("SELECT change_user_password($1, $2)")
        .bind(social_only.as_uuid())
        .bind(&new_hash)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(
        call_as(
            &f,
            &token,
            Method::DELETE,
            "/v1/me/linked-accounts/google",
            None
        )
        .await?,
        StatusCode::NO_CONTENT
    );
    let gone: LinkedAccounts =
        json_as(&f, &token, Method::GET, "/v1/me/linked-accounts", None).await?;
    assert!(gone.has_password);
    assert!(gone.social.is_empty());

    // A provider that was never linked is a 404, not a silent success.
    assert_eq!(
        call_as(
            &f,
            &token,
            Method::DELETE,
            "/v1/me/linked-accounts/github",
            None
        )
        .await?,
        StatusCode::NOT_FOUND
    );

    // Two social links and no password: unlinking one is allowed (it is not the last method).
    let two_links = new_user(&f.pool, "two-links", None).await?;
    add_membership(&f.pool, f.tenant, two_links, "member").await?;
    seed_social(&f.migrator, "google", two_links).await?;
    seed_social(&f.migrator, "github", two_links).await?;
    let two_token = SessionService::issue_bearer_session(
        &f.pool,
        f.tenant,
        two_links,
        ClientKind::Web,
        "two-links",
    )
    .await?
    .access_token;
    assert_eq!(
        call_as(
            &f,
            &two_token,
            Method::DELETE,
            "/v1/me/linked-accounts/github",
            None
        )
        .await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(count_audit(&f, "account.social.unlinked").await?, 2);
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DataExport {
    id: Uuid,
    status: String,
}

#[tokio::test]
async fn personal_export_downloads_profile_without_credentials() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    // Give the caller a memory and a personalization row so the export has real content.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.member)).await?;
    sqlx::query(
        "INSERT INTO memory_entries \
           (id, tenant_id, user_id, section, slug, title, summary, source, content, updated_at) \
         VALUES ($1, $2, $3, 'topics', 'export-check', 'Export check', 'summary', 'manual', \
                 'body', now())",
    )
    .bind(Uuid::now_v7())
    .bind(f.tenant.as_uuid())
    .bind(f.member.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::PATCH,
            "/v1/me/personalization",
            Some(&json!({"nickname": "Wave Two"})),
        )
        .await?,
        StatusCode::OK
    );

    let created_raw = f
        .app
        .clone()
        .oneshot(request(Method::POST, "/v1/me/exports", &f.member_token)?)
        .await?;
    assert_eq!(created_raw.status(), StatusCode::CREATED);
    let created: DataExport = body_json(created_raw).await?;
    assert_eq!(created.status, "ready");

    let download = f
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            &format!("/v1/me/exports/{}/download", created.id),
            &f.member_token,
        )?)
        .await?;
    assert_eq!(download.status(), StatusCode::OK);
    let (status, headers, text) = body_text(download).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert!(
        headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|value| value.starts_with("attachment")),
        "an export must download as an attachment"
    );

    let payload: Value = serde_json::from_str(&text)?;
    assert_eq!(
        payload
            .get("profile")
            .and_then(|profile| profile.get("nickname"))
            .and_then(Value::as_str),
        Some("Wave Two")
    );
    assert_eq!(
        payload
            .get("memories")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    // No credential material can leak into an export.
    for forbidden in [
        "passwordHash",
        "password_hash",
        "keyHash",
        "secretEnvelope",
        "$argon2",
    ] {
        assert!(
            !text.contains(forbidden),
            "export leaked credential material: {forbidden}"
        );
    }
    assert_eq!(count_audit(&f, "account.export.created").await?, 1);

    // Another user in the same tenant cannot download this export.
    let other = new_user(&f.pool, "export-other", Some(MEMBER_PASSWORD)).await?;
    add_membership(&f.pool, f.tenant, other, "member").await?;
    let other_token =
        SessionService::issue_bearer_session(&f.pool, f.tenant, other, ClientKind::Web, "other")
            .await?
            .access_token;
    assert_eq!(
        call_as(
            &f,
            &other_token,
            Method::GET,
            &format!("/v1/me/exports/{}/download", created.id),
            None,
        )
        .await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Memory Studio Wave 2
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryRowDto {
    id: Uuid,
    title: String,
    pinned: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryPageDto {
    data: Vec<MemoryRowDto>,
    next_cursor: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AffectedCard {
    id: Uuid,
    title: String,
    section: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommandPreview {
    action: String,
    summary: String,
    affected_cards: Vec<AffectedCard>,
}

async fn seed_memory(
    f: &Fx,
    title: &str,
    pinned: bool,
    updated_at: DateTime<Utc>,
) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    let slug = title.to_ascii_lowercase().replace(' ', "-");
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.admin)).await?;
    sqlx::query(
        "INSERT INTO memory_entries \
           (id, tenant_id, user_id, section, slug, title, summary, source, content, pinned, \
            updated_at) \
         VALUES ($1, $2, $3, 'topics', $4, $5, $6, 'manual', $7, $8, $9)",
    )
    .bind(id)
    .bind(f.tenant.as_uuid())
    .bind(f.admin.as_uuid())
    .bind(&slug)
    .bind(title)
    .bind(format!("{title} summary"))
    .bind(format!("{title} body"))
    .bind(pinned)
    .bind(updated_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn memory_cursor_paging_is_lossless_under_ties() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let base = Utc::now() - Duration::minutes(5);
    // Three cards share `updated_at` exactly, and pinning splits the ordering, so an id-only
    // cursor would repeat or skip a row here.
    let seeded = [
        seed_memory(&f, "Alpha launch plan", true, base).await?,
        seed_memory(&f, "Gamma pricing model", true, base - Duration::seconds(1)).await?,
        seed_memory(&f, "Beta retro notes", false, base - Duration::seconds(1)).await?,
        seed_memory(&f, "Delta roadmap", false, base - Duration::seconds(2)).await?,
        seed_memory(&f, "Epsilon hiring", false, base - Duration::seconds(2)).await?,
        seed_memory(&f, "Zeta partners", false, base - Duration::seconds(2)).await?,
        seed_memory(&f, "Eta archive", false, base - Duration::seconds(3)).await?,
    ];

    let full: MemoryPageDto = json_call(&f, Method::GET, "/v1/memories?limit=100", None).await?;
    assert_eq!(full.data.len(), seeded.len());
    assert!(full.next_cursor.is_none());
    let full_ids: Vec<Uuid> = full.data.iter().map(|row| row.id).collect();
    // Pinned cards come first, and the pinned ones are ordered by recency.
    assert!(full.data.first().is_some_and(|row| row.pinned));
    assert_eq!(
        full.data
            .iter()
            .filter(|row| row.pinned)
            .map(|row| row.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Alpha launch plan", "Gamma pricing model"]
    );

    let mut paged: Vec<Uuid> = Vec::new();
    let mut cursor: Option<Uuid> = None;
    let mut pages = 0;
    loop {
        let uri = match cursor {
            Some(id) => format!("/v1/memories?limit=2&cursor={id}"),
            None => "/v1/memories?limit=2".to_owned(),
        };
        let page: MemoryPageDto = json_call(&f, Method::GET, &uri, None).await?;
        pages += 1;
        assert!(page.data.len() <= 2, "page exceeded the requested size");
        paged.extend(page.data.iter().map(|row| row.id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
        assert!(pages < 20, "pagination did not terminate");
    }
    assert_eq!(paged, full_ids, "paging must be a lossless, ordered union");
    let unique: std::collections::BTreeSet<Uuid> = paged.iter().copied().collect();
    assert_eq!(unique.len(), paged.len(), "no card may appear twice");

    // Server-side search narrows the same ordering.
    let searched: MemoryPageDto = json_call(&f, Method::GET, "/v1/memories?q=gamma", None).await?;
    assert_eq!(searched.data.len(), 1);
    assert_eq!(
        searched.data.first().map(|row| row.title.as_str()),
        Some("Gamma pricing model")
    );
    let none: MemoryPageDto =
        json_call(&f, Method::GET, "/v1/memories?q=nothing-matches-this", None).await?;
    assert!(none.data.is_empty());

    // Preview a destructive command: it names the cards, and nothing is deleted.
    let preview: CommandPreview = json_call(
        &f,
        Method::POST,
        "/v1/memories/command-preview",
        Some(&json!({"command": "delete Alpha"})),
    )
    .await?;
    assert_eq!(preview.action, "delete");
    assert_eq!(preview.affected_cards.len(), 1);
    assert_eq!(
        preview.affected_cards.first().map(|card| card.id),
        seeded.first().copied()
    );
    assert_eq!(
        preview
            .affected_cards
            .first()
            .map(|card| card.title.as_str()),
        Some("Alpha launch plan")
    );
    assert_eq!(
        preview
            .affected_cards
            .first()
            .map(|card| card.section.as_str()),
        Some("topics")
    );
    assert!(preview.summary.contains("delete"));

    let after: MemoryPageDto = json_call(&f, Method::GET, "/v1/memories?limit=100", None).await?;
    assert_eq!(
        after.data.len(),
        seeded.len(),
        "preview must not mutate the store"
    );

    // A create-intent command previews as `create` and touches no existing card.
    let create_preview: CommandPreview = json_call(
        &f,
        Method::POST,
        "/v1/memories/command-preview",
        Some(&json!({"command": "Preference: prefers Bahasa Indonesia summaries"})),
    )
    .await?;
    assert_eq!(create_preview.action, "create");
    assert!(create_preview.affected_cards.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Governance, usage and billing Wave 3
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Governance {
    chat_retention_days: i32,
    kb_retention_days: i32,
    enforce_mfa: bool,
    allow_model_training_opt_in: bool,
    monthly_budget_usd: Option<f64>,
    updated_at: Option<String>,
    can_manage_policy: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsentEventRow {
    consent_kind: String,
    granted: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsentHistory {
    data: Vec<ConsentEventRow>,
}

#[tokio::test]
async fn governance_is_admin_only_and_training_opt_in_is_audited() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let member_view: Governance =
        json_as(&f, &f.member_token, Method::GET, "/v1/me/governance", None).await?;
    assert!(!member_view.can_manage_policy);
    assert_eq!(member_view.chat_retention_days, 365);
    assert_eq!(member_view.kb_retention_days, 365);
    assert!(member_view.updated_at.is_none());

    // A regular member cannot write the policy.
    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::PATCH,
            "/v1/me/governance",
            Some(&json!({"chatRetentionDays": 30, "enforceMfa": true})),
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    let unchanged: Governance =
        json_as(&f, &f.member_token, Method::GET, "/v1/me/governance", None).await?;
    assert!(!unchanged.enforce_mfa);
    assert_eq!(unchanged.chat_retention_days, 365);

    // An admin can.
    let updated: Governance = json_call(
        &f,
        Method::PATCH,
        "/v1/me/governance",
        Some(&json!({
            "chatRetentionDays": 30,
            "kbRetentionDays": 90,
            "enforceMfa": true,
            "allowModelTrainingOptIn": false,
            "monthlyBudgetUsd": 199.5,
        })),
    )
    .await?;
    assert!(updated.can_manage_policy);
    assert_eq!(updated.chat_retention_days, 30);
    assert_eq!(updated.kb_retention_days, 90);
    assert!(updated.enforce_mfa);
    assert!(!updated.allow_model_training_opt_in);
    assert_eq!(updated.monthly_budget_usd, Some(199.5));
    assert!(updated.updated_at.is_some());

    // Out-of-range values are refused, not clamped silently.
    assert_eq!(
        call(
            &f,
            Method::PATCH,
            "/v1/me/governance",
            Some(&json!({"chatRetentionDays": 0})),
        )
        .await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(count_audit(&f, "governance.policy.updated").await?, 1);

    // The training opt-in toggle writes consent history only when the value actually changes.
    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::PATCH,
            "/v1/me/personalization",
            Some(&json!({"preferencesJson": {"improveModels": true}})),
        )
        .await?,
        StatusCode::OK
    );
    let history: ConsentHistory = json_as(
        &f,
        &f.member_token,
        Method::GET,
        "/v1/me/consent-history",
        None,
    )
    .await?;
    assert_eq!(history.data.len(), 1);
    assert_eq!(
        history.data.first().map(|e| e.consent_kind.as_str()),
        Some("improve_models")
    );
    assert_eq!(history.data.first().map(|e| e.granted), Some(true));

    // Re-saving the same value records nothing.
    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::PATCH,
            "/v1/me/personalization",
            Some(&json!({"preferencesJson": {"improveModels": true}})),
        )
        .await?,
        StatusCode::OK
    );
    let history: ConsentHistory = json_as(
        &f,
        &f.member_token,
        Method::GET,
        "/v1/me/consent-history",
        None,
    )
    .await?;
    assert_eq!(
        history.data.len(),
        1,
        "a no-op save must not fabricate consent"
    );

    // Flipping it off appends a second event, newest first.
    assert_eq!(
        call_as(
            &f,
            &f.member_token,
            Method::PATCH,
            "/v1/me/personalization",
            Some(&json!({"preferencesJson": {"improveModels": false}})),
        )
        .await?,
        StatusCode::OK
    );
    let history: ConsentHistory = json_as(
        &f,
        &f.member_token,
        Method::GET,
        "/v1/me/consent-history",
        None,
    )
    .await?;
    assert_eq!(history.data.len(), 2);
    assert_eq!(history.data.first().map(|e| e.granted), Some(false));
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageSummary {
    window_days: i64,
    scope: String,
    total_requests: i64,
    total_input_tokens: i64,
    total_output_tokens: i64,
    total_cost_micro_usd: i64,
    by_day: Vec<UsageDay>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageDay {
    day: String,
    requests: i64,
}

async fn seed_usage(
    f: &Fx,
    user: UserId,
    input: i64,
    output: i64,
    cost: i64,
    occurred_at: DateTime<Utc>,
) -> TestResult<()> {
    let mut tx = f.pool.begin_tenant(f.tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO usage_events \
           (id, tenant_id, user_id, provider_family, catalog_model, input_tokens, output_tokens, \
            cost_micro_usd, occurred_at) \
         VALUES ($1, $2, $3, 'test', 'test-model', $4, $5, $6, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(f.tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(input)
    .bind(output)
    .bind(cost)
    .bind(occurred_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn usage_summary_reconciles_with_the_csv_export() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let now = Utc::now();
    for (input, output, cost) in [(100, 10, 1_500), (200, 20, 2_500), (300, 30, 3_500)] {
        seed_usage(&f, f.admin, input, output, cost, now - Duration::hours(6)).await?;
    }
    for (input, output, cost) in [(400, 40, 4_500), (500, 50, 5_500)] {
        seed_usage(&f, f.member, input, output, cost, now - Duration::days(2)).await?;
    }
    // Another tenant's usage must never appear in either scope.
    let other_tenant = new_tenant(&f.pool, "usage-other").await?;
    let other_user = new_user(&f.pool, "usage-other-user", None).await?;
    // RLS is FORCE-enabled, so even the migrator must pin the tenant for this insert.
    let mut tx = f
        .migrator
        .begin_tenant(other_tenant, Some(other_user))
        .await?;
    sqlx::query(
        "INSERT INTO usage_events \
           (id, tenant_id, user_id, provider_family, catalog_model, input_tokens, output_tokens, \
            cost_micro_usd, occurred_at) \
         VALUES ($1, $2, $3, 'test', 'test-model', 999999, 999999, 999999, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(other_tenant.as_uuid())
    .bind(other_user.as_uuid())
    .bind(now)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let me: UsageSummary =
        json_call(&f, Method::GET, "/v1/usage/summary?days=7&scope=me", None).await?;
    assert_eq!(me.window_days, 7);
    assert_eq!(me.scope, "me");
    assert_eq!(me.total_requests, 3);
    assert_eq!(me.total_input_tokens, 600);
    assert_eq!(me.total_output_tokens, 60);
    assert_eq!(me.total_cost_micro_usd, 7_500);

    let workspace: UsageSummary =
        json_call(&f, Method::GET, "/v1/usage/summary?days=7", None).await?;
    assert_eq!(workspace.scope, "workspace");
    assert_eq!(workspace.total_requests, 5);
    assert_eq!(workspace.total_input_tokens, 1_500);

    // The CSV export is generated from the same query, so its footer must equal the summary.
    let export = f
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/usage/export.csv?days=7&scope=me",
            &f.admin_token,
        )?)
        .await?;
    assert_eq!(export.status(), StatusCode::OK);
    let (status, headers, csv) = body_text(export).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/csv")),
        "export must be served as CSV"
    );
    let mut lines = csv.lines();
    assert_eq!(
        lines.next(),
        Some("date,requests,input_tokens,output_tokens,estimated_cost_usd")
    );
    let footer = lines.last().ok_or("csv export has no footer")?;
    assert_eq!(footer, "summary,3,600,60,0.007500");
    let daily_rows = csv
        .lines()
        .filter(|line| !line.starts_with("date,") && !line.starts_with("summary,"))
        .count();
    assert_eq!(
        daily_rows,
        me.by_day.len(),
        "the CSV must carry exactly the summary's day rows"
    );
    let daily_dates: Vec<&str> = me.by_day.iter().map(|day| day.day.as_str()).collect();
    let mut sorted_dates = daily_dates.clone();
    sorted_dates.sort_unstable();
    assert_eq!(daily_dates, sorted_dates, "daily rows are chronological");
    let daily_requests: i64 = me.by_day.iter().map(|day| day.requests).sum();
    assert_eq!(daily_requests, me.total_requests);

    // An out-of-range window is clamped, and an unknown scope is rejected.
    let clamped: UsageSummary = json_call(
        &f,
        Method::GET,
        "/v1/usage/summary?days=10000&scope=me",
        None,
    )
    .await?;
    assert_eq!(clamped.window_days, 90);
    assert_eq!(
        call(&f, Method::GET, "/v1/usage/summary?scope=everything", None).await?,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscription {
    plan_tier: String,
    status: String,
    seat_count: i32,
    renews_at: Option<String>,
    has_subscription: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InvoiceRow {
    id: Uuid,
    invoice_number: String,
    amount_idr: i64,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invoices {
    data: Vec<InvoiceRow>,
}

#[tokio::test]
async fn billing_reads_real_rows_and_hides_other_tenants_invoices() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    // No subscription yet: the honest free default, with the real active seat count.
    let free: Subscription = json_call(&f, Method::GET, "/v1/billing/subscription", None).await?;
    assert!(!free.has_subscription);
    assert_eq!(free.plan_tier, "free");
    assert_eq!(free.status, "active");
    assert_eq!(free.seat_count, 2);
    assert!(free.renews_at.is_none());

    let empty: Invoices = json_call(&f, Method::GET, "/v1/billing/invoices", None).await?;
    assert!(empty.data.is_empty(), "no fake invoices may be invented");

    // Seed the authoritative rows the settlement worker would write.
    let renews_at = Utc::now() + Duration::days(30);
    let mut tx = f.migrator.begin_tenant(f.tenant, None).await?;
    sqlx::query(
        "INSERT INTO billing_subscriptions (tenant_id, plan_tier, status, seat_count, renews_at) \
         VALUES ($1, 'pro', 'active', 4, $2)",
    )
    .bind(f.tenant.as_uuid())
    .bind(renews_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let older = Uuid::now_v7();
    let newer = Uuid::now_v7();
    let mut tx = f.migrator.begin_tenant(f.tenant, None).await?;
    for (id, number, amount, status, issued_at) in [
        (
            older,
            format!("INV-{older}"),
            199_000_i64,
            "paid",
            Utc::now() - Duration::days(30),
        ),
        (
            newer,
            format!("INV-{newer}"),
            499_000_i64,
            "open",
            Utc::now() - Duration::hours(2),
        ),
    ] {
        sqlx::query(
            "INSERT INTO billing_invoices \
               (id, tenant_id, invoice_number, description, amount_idr, status, issued_at) \
             VALUES ($1, $2, $3, 'RantAI Pro subscription', $4, $5, $6)",
        )
        .bind(id)
        .bind(f.tenant.as_uuid())
        .bind(&number)
        .bind(amount)
        .bind(status)
        .bind(issued_at)
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;

    let subscription: Subscription =
        json_call(&f, Method::GET, "/v1/billing/subscription", None).await?;
    assert!(subscription.has_subscription);
    assert_eq!(subscription.plan_tier, "pro");
    assert_eq!(subscription.seat_count, 4);
    assert!(subscription.renews_at.is_some());

    let invoices: Invoices = json_call(&f, Method::GET, "/v1/billing/invoices", None).await?;
    assert_eq!(invoices.data.len(), 2);
    assert_eq!(
        invoices.data.first().map(|row| row.id),
        Some(newer),
        "invoices must be newest first"
    );
    assert_eq!(
        invoices.data.first().map(|row| row.status.as_str()),
        Some("open")
    );
    assert_eq!(
        invoices.data.first().map(|row| row.invoice_number.clone()),
        Some(format!("INV-{newer}"))
    );
    assert_eq!(
        invoices.data.first().map(|row| row.amount_idr),
        Some(499_000)
    );

    // The receipt is plain text and carries the real amount.
    let receipt = f
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            &format!("/v1/billing/invoices/{older}/receipt"),
            &f.admin_token,
        )?)
        .await?;
    assert_eq!(receipt.status(), StatusCode::OK);
    let (status, headers, text) = body_text(receipt).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/plain"))
    );
    assert!(text.contains(&format!("INV-{older}")));
    assert!(text.contains("IDR 199.000"));

    // Cross-tenant isolation: another tenant's invoice is indistinguishable from a missing one.
    let other_tenant = new_tenant(&f.pool, "billing-other").await?;
    let other_admin = new_user(&f.pool, "billing-other-admin", Some(ADMIN_PASSWORD)).await?;
    add_membership(&f.pool, other_tenant, other_admin, "admin").await?;
    let other_token = SessionService::issue_bearer_session(
        &f.pool,
        other_tenant,
        other_admin,
        ClientKind::Web,
        "billing-other",
    )
    .await?
    .access_token;
    let foreign_invoice = Uuid::now_v7();
    let mut tx = f.migrator.begin_tenant(other_tenant, None).await?;
    sqlx::query(
        "INSERT INTO billing_invoices \
           (id, tenant_id, invoice_number, description, amount_idr, status, issued_at) \
         VALUES ($1, $2, $3, 'Other tenant', 1000, 'paid', now())",
    )
    .bind(foreign_invoice)
    .bind(other_tenant.as_uuid())
    .bind(format!("INV-{foreign_invoice}"))
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        call(
            &f,
            Method::GET,
            &format!("/v1/billing/invoices/{foreign_invoice}/receipt"),
            None,
        )
        .await?,
        StatusCode::NOT_FOUND
    );
    // Positive control for that 404: the owning tenant can read it.
    assert_eq!(
        call_as(
            &f,
            &other_token,
            Method::GET,
            &format!("/v1/billing/invoices/{foreign_invoice}/receipt"),
            None,
        )
        .await?,
        StatusCode::OK
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. SSO client-secret sealing
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentityProvider {
    id: Uuid,
    is_enabled: bool,
}

#[tokio::test]
async fn sso_client_secret_is_sealed_at_rest_and_bound_to_its_tenant() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let created_raw = f
        .app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/admin/sso",
            &f.admin_token,
            &json!({
                "kind": "oidc",
                "displayName": "Wave 2 IdP",
                "issuerUrl": "https://idp.example.test",
                "clientId": "rantai-client",
                "pendingDomain": "example.test",
            }),
        )?)
        .await?;
    assert_eq!(created_raw.status(), StatusCode::CREATED);
    let created: IdentityProvider = body_json(created_raw).await?;
    assert!(!created.is_enabled);

    let secret = "sso-super-secret-value-42";
    let patched = f
        .app
        .clone()
        .oneshot(request_json(
            Method::PATCH,
            &format!("/v1/admin/sso/{}", created.id),
            &f.admin_token,
            &json!({"clientSecret": secret}),
        )?)
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);
    let (_, _, patched_text) = body_text(patched).await?;
    assert!(
        !patched_text.contains(secret),
        "the write-only secret must never be echoed"
    );

    // At rest the column holds an AES-256-GCM envelope, never the plaintext.
    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    let stored_text: Option<String> = sqlx::query_scalar(
        "SELECT client_secret_envelope::text FROM identity_providers WHERE id = $1",
    )
    .bind(created.id)
    .fetch_optional(tx.conn())
    .await?
    .flatten();
    tx.commit().await?;
    let stored_text = stored_text.ok_or("client_secret_envelope was not written")?;
    assert!(
        !stored_text.contains(secret),
        "raw secret leaked into client_secret_envelope"
    );
    assert!(
        stored_text.contains("ciphertextB64") && stored_text.contains("wrappedDekB64"),
        "expected a sealed envelope, got: {stored_text}"
    );
    let stored: Value = serde_json::from_str(&stored_text)?;

    // The runtime read path opens it…
    let opened = agents_server::oauth_config::load_identity_provider_client_secret(
        &f.pool, f.tenant, created.id, None,
    )
    .await;
    assert_eq!(opened.as_deref(), Some(secret));

    // …while the AAD binding makes the ciphertext useless anywhere else.
    let other_tenant = TenantId::new();
    assert!(
        agents_server::oauth_config::open_stored_secret(
            "sso",
            None,
            other_tenant,
            "identity_providers",
            &created.id.to_string(),
            &stored,
        )
        .is_none(),
        "a ciphertext must not decrypt under another tenant's AAD"
    );
    assert!(
        agents_server::oauth_config::open_stored_secret(
            "sso",
            None,
            f.tenant,
            "identity_providers",
            &Uuid::now_v7().to_string(),
            &stored,
        )
        .is_none(),
        "a ciphertext must not decrypt under another row's AAD"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Contract surface
// ---------------------------------------------------------------------------

#[tokio::test]
async fn migration_0023_tables_are_tenant_isolated() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let tables = vec![
        "user_api_keys",
        "user_mfa_factors",
        "user_mfa_recovery_codes",
        "user_data_exports",
        "tenant_governance_policies",
        "billing_subscriptions",
        "billing_invoices",
        "consent_events",
    ];
    let flags: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname = ANY($1)",
    )
    .bind(&tables)
    .fetch_all(f.migrator.raw_pool())
    .await?;
    assert_eq!(flags.len(), tables.len(), "a Wave 2/3 table is missing");
    for (name, enabled, forced) in &flags {
        assert!(*enabled, "{name} must ENABLE ROW LEVEL SECURITY");
        assert!(
            *forced,
            "{name} must FORCE ROW LEVEL SECURITY so the owner is not exempt"
        );
    }
    let policies: Vec<(String, i64)> = sqlx::query_as(
        "SELECT tablename, COUNT(*) FROM pg_policies \
         WHERE schemaname = 'public' AND tablename = ANY($1) GROUP BY tablename",
    )
    .bind(&tables)
    .fetch_all(f.migrator.raw_pool())
    .await?;
    assert_eq!(
        policies.len(),
        tables.len(),
        "every Wave 2/3 table needs its tenant policy"
    );
    for table in &tables {
        let readable: bool =
            sqlx::query_scalar("SELECT has_table_privilege('rantai_app', $1, 'SELECT')")
                .bind(table)
                .fetch_one(f.migrator.raw_pool())
                .await?;
        assert!(readable, "rantai_app cannot read {table}");
    }

    // The SECURITY DEFINER helpers must pin search_path and never be executable by PUBLIC.
    let unsafe_functions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'public' \
           AND p.proname = ANY($1) \
           AND (p.prosecdef IS FALSE \
                OR p.proconfig IS NULL \
                OR EXISTS ( \
                  SELECT 1 FROM aclexplode(COALESCE(p.proacl, '{}'::aclitem[])) a \
                  WHERE a.grantee = 0 AND a.privilege_type = 'EXECUTE'))",
    )
    .bind(vec![
        "list_user_social_identities",
        "unlink_user_social_identity",
        "change_user_password",
    ])
    .fetch_one(f.migrator.raw_pool())
    .await?;
    assert_eq!(
        unsafe_functions, 0,
        "SECURITY DEFINER helpers must pin search_path and revoke PUBLIC"
    );
    Ok(())
}

#[tokio::test]
async fn rls_probe_detects_a_missing_force_flag() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    // Proves the isolation check above is real, not decorative: inside a transaction that is
    // rolled back, FORCE is dropped on one table and the catalog must report it.
    let mut tx = f.migrator.raw_pool().begin().await?;
    sqlx::query("ALTER TABLE consent_events NO FORCE ROW LEVEL SECURITY")
        .execute(&mut *tx)
        .await?;
    let forced: bool = sqlx::query_scalar(
        "SELECT relforcerowsecurity FROM pg_class WHERE relname = 'consent_events'",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert!(
        !forced,
        "the isolation check would not catch an unforced table"
    );
    tx.rollback().await?;
    let restored: bool = sqlx::query_scalar(
        "SELECT relforcerowsecurity FROM pg_class WHERE relname = 'consent_events'",
    )
    .fetch_one(f.migrator.raw_pool())
    .await?;
    assert!(restored, "the probe must roll back its own DDL");
    Ok(())
}

#[tokio::test]
async fn new_routes_are_registered_in_openapi() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    for path in [
        "/v1/me/password",
        "/v1/me/api-keys",
        "/v1/me/mfa",
        "/v1/me/linked-accounts",
        "/v1/me/exports",
        "/v1/me/governance",
        "/v1/me/consent-history",
        "/v1/usage/export.csv",
        "/v1/billing/subscription",
        "/v1/billing/invoices",
        "/v1/memories/command-preview",
    ] {
        assert!(
            f.openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }
    Ok(())
}
