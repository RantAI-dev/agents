//! Live PostgreSQL 18 contract tests for the Settings surface.
//!
//! Proves end-to-end:
//! - `preferencesJson` is merged, not replaced: a PATCH naming one key keeps every other key, so
//!   two tabs (or a phone and a laptop) saving at once both survive; non-objects are rejected.
//! - Account `workType` and Personalization `displayRole` are one value in both directions.
//! - A mobile session whose short-lived access token expired but whose refresh token is still
//!   valid stays visible, while a fully expired family is hidden, and
//!   `DELETE /v1/me/sessions` revokes every other session without signing the caller out.
//!
//! Skips only when the DB URLs are absent outside CI (same guard as `tests/it_workspace.rs`).

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct Fx {
    pool: DbPool,
    tenant: TenantId,
    user: UserId,
    /// Bearer token of the session that owns this fixture.
    token: String,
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

async fn body_json<T: for<'de> Deserialize<'de>>(res: Response) -> TestResult<T> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

async fn call_with_token(
    f: &Fx,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<&Value>,
) -> TestResult<Response> {
    let req = match body {
        Some(value) => request_json(method, uri, token, value)?,
        None => request(method, uri, token)?,
    };
    Ok(f.app.clone().oneshot(req).await?)
}

async fn call(f: &Fx, method: Method, uri: &str, body: Option<&Value>) -> TestResult<Response> {
    call_with_token(f, method, uri, &f.token, body).await
}

async fn json_call<T: for<'de> Deserialize<'de>>(
    f: &Fx,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> TestResult<T> {
    body_json(call(f, method, uri, body).await?).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Personalization {
    display_role: String,
    work_type: String,
    preferences_json: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeProfile {
    work_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionRow {
    id: Uuid,
    client_kind: String,
    is_current: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sessions {
    data: Vec<SessionRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokedSessions {
    revoked_count: i64,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    code: String,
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

    let tenant = TenantId::new();
    let user = UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Settings SOTA')")
        .bind(tenant.as_uuid())
        .bind(format!("settings-sota-{tenant}"))
        .execute(pool.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Settings User')")
        .bind(user.as_uuid())
        .bind(format!("settings-sota-{user}@example.test"))
        .execute(pool.raw_pool())
        .await?;
    {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'member')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let token = SessionService::issue_bearer_session(
        &pool,
        tenant,
        user,
        ClientKind::Mobile,
        "settings-sota-current",
    )
    .await?
    .access_token;
    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });

    Ok(Some(Fx {
        pool,
        tenant,
        user,
        token,
        app,
        openapi,
    }))
}

fn pref_str<'a>(prefs: &'a Value, key: &str) -> Option<&'a str> {
    prefs.get(key).and_then(Value::as_str)
}

fn pref_bool(prefs: &Value, key: &str) -> Option<bool> {
    prefs.get(key).and_then(Value::as_bool)
}

#[tokio::test]
async fn preferences_json_merges_and_rejects_non_objects() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };

    let first: Personalization = json_call(
        &f,
        Method::PATCH,
        "/v1/me/personalization",
        Some(&json!({"preferencesJson": {"chatWidth": "wide"}})),
    )
    .await?;
    assert_eq!(pref_str(&first.preferences_json, "chatWidth"), Some("wide"));

    // The second save names a single key. A wholesale replace would drop `chatWidth`, which is
    // exactly the two-devices-lose-a-setting bug this merge exists to prevent.
    let second: Personalization = json_call(
        &f,
        Method::PATCH,
        "/v1/me/personalization",
        Some(&json!({"preferencesJson": {"prisms": false}})),
    )
    .await?;
    assert_eq!(
        pref_str(&second.preferences_json, "chatWidth"),
        Some("wide")
    );
    assert_eq!(pref_bool(&second.preferences_json, "prisms"), Some(false));

    let stored: Personalization =
        json_call(&f, Method::GET, "/v1/me/personalization", None).await?;
    assert_eq!(
        pref_str(&stored.preferences_json, "chatWidth"),
        Some("wide")
    );
    assert_eq!(pref_bool(&stored.preferences_json, "prisms"), Some(false));

    // Two concurrent saves from different devices touch different keys; both must land.
    let charts_off = json!({"preferencesJson": {"charts": false}});
    let files_off = json!({"preferencesJson": {"createFiles": false}});
    let (left, right) = tokio::join!(
        call(
            &f,
            Method::PATCH,
            "/v1/me/personalization",
            Some(&charts_off)
        ),
        call(
            &f,
            Method::PATCH,
            "/v1/me/personalization",
            Some(&files_off)
        )
    );
    assert_eq!(left?.status(), StatusCode::OK);
    assert_eq!(right?.status(), StatusCode::OK);
    let merged: Personalization =
        json_call(&f, Method::GET, "/v1/me/personalization", None).await?;
    assert_eq!(pref_bool(&merged.preferences_json, "charts"), Some(false));
    assert_eq!(
        pref_bool(&merged.preferences_json, "createFiles"),
        Some(false)
    );
    assert_eq!(
        pref_str(&merged.preferences_json, "chatWidth"),
        Some("wide")
    );
    assert_eq!(pref_bool(&merged.preferences_json, "prisms"), Some(false));

    // A JSON array cannot be merged with JSONB `||`, so it is rejected instead of wiping the blob.
    let array = call(
        &f,
        Method::PATCH,
        "/v1/me/personalization",
        Some(&json!({"preferencesJson": [1, 2]})),
    )
    .await?;
    assert_eq!(array.status(), StatusCode::BAD_REQUEST);
    let err: ErrorEnvelope = body_json(array).await?;
    assert_eq!(err.error.code, "invalid_request");

    // Oversized blobs are rejected too: the row is read on every personalization fetch.
    let oversized = call(
        &f,
        Method::PATCH,
        "/v1/me/personalization",
        Some(&json!({"preferencesJson": {"blob": "x".repeat(4096)}})),
    )
    .await?;
    assert_eq!(oversized.status(), StatusCode::BAD_REQUEST);

    // Rejected writes leave the stored blob untouched.
    let after: Personalization = json_call(&f, Method::GET, "/v1/me/personalization", None).await?;
    assert_eq!(pref_str(&after.preferences_json, "chatWidth"), Some("wide"));
    assert_eq!(pref_bool(&after.preferences_json, "prisms"), Some(false));
    Ok(())
}

#[tokio::test]
async fn work_type_and_display_role_stay_in_sync() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };

    let account: MeProfile = json_call(
        &f,
        Method::PATCH,
        "/v1/me",
        Some(&json!({"workType": "Old Role"})),
    )
    .await?;
    assert_eq!(account.work_type, "Old Role");
    let mirrored: Personalization =
        json_call(&f, Method::GET, "/v1/me/personalization", None).await?;
    assert_eq!(mirrored.display_role, "Old Role");

    let personalization: Personalization = json_call(
        &f,
        Method::PATCH,
        "/v1/me/personalization",
        Some(&json!({"displayRole": "Staff Engineer"})),
    )
    .await?;
    assert_eq!(personalization.display_role, "Staff Engineer");
    assert_eq!(personalization.work_type, "Staff Engineer");

    let profile: MeProfile = json_call(&f, Method::GET, "/v1/me", None).await?;
    assert_eq!(profile.work_type, "Staff Engineer");

    // And the other direction, so neither pane can drift from the other.
    let account: MeProfile = json_call(
        &f,
        Method::PATCH,
        "/v1/me",
        Some(&json!({"workType": "Head of Platform"})),
    )
    .await?;
    assert_eq!(account.work_type, "Head of Platform");
    let mirrored: Personalization =
        json_call(&f, Method::GET, "/v1/me/personalization", None).await?;
    assert_eq!(mirrored.display_role, "Head of Platform");
    assert_eq!(mirrored.work_type, "Head of Platform");
    Ok(())
}

#[tokio::test]
async fn renewable_mobile_sessions_are_listed_and_revoked_in_bulk() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };

    // Both verbs on one path: list devices, and sign out every other device.
    let sessions_path = f
        .openapi
        .paths
        .paths
        .get("/v1/me/sessions")
        .ok_or("missing OpenAPI path /v1/me/sessions")?;
    assert!(sessions_path.get.is_some(), "GET /v1/me/sessions missing");
    assert!(
        sessions_path.delete.is_some(),
        "DELETE /v1/me/sessions missing"
    );

    let listed: Sessions = json_call(&f, Method::GET, "/v1/me/sessions", None).await?;
    assert_eq!(listed.data.len(), 1);
    let current = listed.data.first().ok_or("missing current session")?;
    assert!(current.is_current);
    let current_id = current.id;

    let phone = SessionService::issue_bearer_session(
        &f.pool,
        f.tenant,
        f.user,
        ClientKind::Mobile,
        "pixel-9",
    )
    .await?;
    let retired = SessionService::issue_bearer_session(
        &f.pool,
        f.tenant,
        f.user,
        ClientKind::Mobile,
        "retired-phone",
    )
    .await?;
    {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.user)).await?;
        // A real mobile client: the 15-minute access token is long gone, the rotating refresh
        // token is still valid, so the device is signed in and must stay listed.
        sqlx::query(
            "UPDATE user_sessions \
             SET access_expires_at = now() - interval '1 hour', \
                 refresh_expires_at = now() + interval '30 days' \
             WHERE id = $1",
        )
        .bind(phone.session_id.as_uuid())
        .execute(tx.conn())
        .await?;
        // Fully expired family: neither access nor refresh is alive any more.
        sqlx::query(
            "UPDATE user_sessions \
             SET access_expires_at = now() - interval '2 days', \
                 refresh_expires_at = now() - interval '1 day' \
             WHERE id = $1",
        )
        .bind(retired.session_id.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let listed: Sessions = json_call(&f, Method::GET, "/v1/me/sessions", None).await?;
    let phone_row = listed
        .data
        .iter()
        .find(|row| row.id == phone.session_id.as_uuid())
        .ok_or("renewable mobile session is not listed")?;
    assert!(!phone_row.is_current);
    assert_eq!(phone_row.client_kind, "mobile");
    // Positive control for the visibility filter: a dead family is not listed, so the assertion
    // above cannot pass just because every row is returned.
    assert!(
        listed
            .data
            .iter()
            .all(|row| row.id != retired.session_id.as_uuid()),
        "expired session leaked into the active list"
    );

    let revoked: RevokedSessions = json_call(&f, Method::DELETE, "/v1/me/sessions", None).await?;
    // Both other families are closed, including the expired one, so no stale refresh path survives.
    assert_eq!(revoked.revoked_count, 2);

    let after: Sessions = json_call(&f, Method::GET, "/v1/me/sessions", None).await?;
    assert_eq!(after.data.len(), 1);
    let remaining = after.data.first().ok_or("current session vanished")?;
    assert_eq!(remaining.id, current_id);
    assert!(remaining.is_current);

    // The revoked phone can no longer authenticate; the caller's own token still works.
    assert_eq!(
        call_with_token(&f, Method::GET, "/v1/me", &phone.access_token, None)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&f, Method::GET, "/v1/me", None).await?.status(),
        StatusCode::OK
    );
    Ok(())
}
