//! Live PostgreSQL 18 integration tests for the built-in MCP catalog and zero-config OAuth 2.1
//! discovery (RFC 9728 protected resource → RFC 8414 authorization server → RFC 7591 dynamic
//! client registration), including the admin catalog kill-switch, the PKCE callback round trip
//! with post-callback catalog sync, and the manual-token fallback for PAT-only servers.

use std::collections::HashMap;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Json as AxumJson, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

// -----------------------------------------------------------------------------
// Mock MCP + OAuth authorization server (real HTTP)
// -----------------------------------------------------------------------------

struct MockState {
    /// `false` simulates a PAT-only server that publishes no OAuth metadata at all.
    well_known: AtomicBool,
    base: String,
    /// Every token-endpoint form body the mock received, for exchange assertions.
    token_forms: Mutex<Vec<HashMap<String, String>>>,
    /// Every `Authorization` header the MCP endpoint observed.
    auth_seen: Mutex<Vec<Option<String>>>,
}

async fn protected_resource(State(state): State<Arc<MockState>>) -> Response {
    if !state.well_known.load(Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    AxumJson(json!({ "authorization_servers": [state.base.clone()] })).into_response()
}

async fn authorization_server(State(state): State<Arc<MockState>>) -> Response {
    if !state.well_known.load(Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    AxumJson(json!({
        "authorization_endpoint": format!("{}/authorize", state.base),
        "token_endpoint": format!("{}/token", state.base),
        "registration_endpoint": format!("{}/register", state.base),
        "code_challenge_methods_supported": ["S256"],
        "scopes_supported": ["issues:read"]
    }))
    .into_response()
}

async fn register() -> Response {
    AxumJson(json!({ "client_id": "dcr-client-123" })).into_response()
}

async fn token(State(state): State<Arc<MockState>>, body: Bytes) -> Response {
    let text = String::from_utf8_lossy(&body);
    let form: HashMap<String, String> = text
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    if let Ok(mut guard) = state.token_forms.lock() {
        guard.push(form.clone());
    }
    let valid = form.get("code").map(String::as_str) == Some("auth-code-1")
        && form.get("client_id").map(String::as_str) == Some("dcr-client-123")
        && form
            .get("code_verifier")
            .is_some_and(|value| !value.is_empty());
    if !valid {
        return (
            StatusCode::BAD_REQUEST,
            AxumJson(json!({ "error": "invalid_grant" })),
        )
            .into_response();
    }
    AxumJson(json!({
        "access_token": "tok-live-1",
        "refresh_token": "ref-1",
        "token_type": "Bearer",
        "expires_in": 3600
    }))
    .into_response()
}

async fn mcp(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    AxumJson(req): AxumJson<Value>,
) -> Response {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if let Ok(mut guard) = state.auth_seen.lock() {
        guard.push(auth.clone());
    }
    if auth.as_deref() != Some("Bearer tok-live-1") {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            AxumJson(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
    match req.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => {
            let mut res = AxumJson(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "easy-connect-mock", "version": "1.0.0" }
                }
            }))
            .into_response();
            res.headers_mut().insert(
                HeaderName::from_static("mcp-session-id"),
                HeaderValue::from_static("easy-connect-session"),
            );
            res
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => AxumJson(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [{
                    "name": "list_issues",
                    "description": "List issues",
                    "inputSchema": { "type": "object" }
                }]
            }
        }))
        .into_response(),
        _ => AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
    }
}

async fn spawn_mock(well_known: bool) -> TestResult<(String, Arc<MockState>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base = format!("http://{addr}");
    let state = Arc::new(MockState {
        well_known: AtomicBool::new(well_known),
        base: base.clone(),
        token_forms: Mutex::new(Vec::new()),
        auth_seen: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            axum::routing::get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            axum::routing::get(authorization_server),
        )
        .route("/register", axum::routing::post(register))
        .route("/token", axum::routing::post(token))
        .route("/mcp", axum::routing::post(mcp))
        .with_state(Arc::clone(&state));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((base, state))
}

// -----------------------------------------------------------------------------
// Fixture
// -----------------------------------------------------------------------------

struct Fixture {
    app: Router,
    owner: String,
}

impl Fixture {
    async fn new() -> TestResult<Option<Self>> {
        let (Ok(migrator_url), Ok(app_url)) = (
            std::env::var("MIGRATOR_DATABASE_URL"),
            std::env::var("DATABASE_URL"),
        ) else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 6).await?;
        let tenant = TenantId::new();
        let owner_id = UserId::new();
        let slug = format!("mcp-easy-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'MCP Easy Connect')")
            .bind(tenant.as_uuid())
            .bind(&slug)
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
            .bind(owner_id.as_uuid())
            .bind(format!("{}-{slug}@example.test", owner_id.as_uuid()))
            .execute(migrator.raw_pool())
            .await?;
        {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let admin =
                RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, 'admin')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(owner_id.as_uuid())
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, owner_id, admin, None).await?;
            tx.commit().await?;
        }
        let owner = SessionService::issue_bearer_session(
            &pool,
            tenant,
            owner_id,
            ClientKind::Mobile,
            "ios",
        )
        .await?
        .access_token;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            allow_loopback_mcp_for_tests: true,
            preview_signing_secret: Some(Arc::from(b"mcp-easy-connect-secret-0123456789".to_vec())),
            ..AppState::default()
        });
        Ok(Some(Self { app, owner }))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        extra: &[(&str, String)],
    ) -> TestResult<(StatusCode, HeaderMap, String)> {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.owner));
        for (name, value) in extra {
            builder = builder.header(*name, value.as_str());
        }
        let req =
            builder.body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
        let res = self.app.clone().oneshot(req).await?;
        let status = res.status();
        let headers = res.headers().clone();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        Ok((status, headers, text))
    }

    async fn expect(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        let (actual, _, text) = self.send(method.clone(), path, body, &[]).await?;
        assert_eq!(actual, status, "{method} {path}: {text}");
        if text.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    async fn create_server(&self, name: &str, base: &str, mode: &str) -> TestResult<Uuid> {
        let created = self
            .expect(
                Method::POST,
                "/v1/mcp/servers",
                Some(json!({
                    "name": name,
                    "endpointUrl": format!("{base}/mcp"),
                    "credentialMode": mode,
                })),
                StatusCode::CREATED,
            )
            .await?;
        Ok(serde_json::from_value(
            created.get("id").cloned().ok_or("missing id")?,
        )?)
    }

    /// Starts an OAuth flow and returns `(state, binding cookie)` from the *same* response, which
    /// is the only pair the callback will accept.
    async fn start_oauth(&self, server: Uuid) -> TestResult<(Value, String)> {
        let (status, headers, text) = self
            .send(
                Method::POST,
                &format!("/v1/mcp/servers/{server}/oauth/start"),
                Some(json!({})),
                &[],
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{text}");
        let body: Value = serde_json::from_str(&text)?;
        let cookie = headers
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .ok_or("missing mcp_oauth_binding cookie")?
            .split(';')
            .next()
            .ok_or("empty cookie")?
            .trim()
            .to_owned();
        Ok((body, cookie))
    }
}

fn catalog_item<'a>(catalog: &'a Value, id: &str) -> TestResult<&'a Value> {
    catalog
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        })
        .ok_or_else(|| format!("missing catalog entry {id}").into())
}

fn enabled(item: &Value) -> bool {
    item.get("enabledByAdmin")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn server_id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value.get("id").cloned().ok_or("missing id")?,
    )?)
}

// -----------------------------------------------------------------------------
// 1. Catalog listing + admin disable enforcement + idempotent connect
// -----------------------------------------------------------------------------

#[tokio::test]
async fn catalog_lists_builtins_and_admin_disable_blocks_connect() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };

    let catalog = f
        .expect(Method::GET, "/v1/mcp/catalog", None, StatusCode::OK)
        .await?;
    for id in [
        "linear",
        "github",
        "notion",
        "cloudflare",
        "sentry",
        "stripe",
        "figma",
        "atlassian",
    ] {
        let item = catalog_item(&catalog, id)?;
        assert!(enabled(item), "{id} must start enabled: {item}");
        assert_eq!(
            item.get("connectionStatus").and_then(Value::as_str),
            Some("not_connected")
        );
    }
    let cloudflare = catalog_item(&catalog, "cloudflare")?;
    assert_eq!(
        cloudflare.get("authMode").and_then(Value::as_str),
        Some("none")
    );

    // An admin switches one entry off for the whole tenant.
    let patched = f
        .expect(
            Method::PATCH,
            "/v1/admin/mcp-policy",
            Some(json!({ "disabledCatalogIds": ["linear"] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        patched.get("disabledCatalogIds"),
        Some(&json!(["linear"])),
        "{patched}"
    );

    let catalog = f
        .expect(Method::GET, "/v1/mcp/catalog", None, StatusCode::OK)
        .await?;
    assert!(
        !enabled(catalog_item(&catalog, "linear")?),
        "linear must be disabled"
    );
    assert!(
        enabled(catalog_item(&catalog, "github")?),
        "github stays enabled"
    );

    f.expect(
        Method::POST,
        "/v1/mcp/catalog/linear/connect",
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/mcp/catalog/nope/connect",
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;

    // Re-enabling restores connect, and connecting twice reuses the same server row.
    f.expect(
        Method::PATCH,
        "/v1/admin/mcp-policy",
        Some(json!({ "disabledCatalogIds": [] })),
        StatusCode::OK,
    )
    .await?;
    let first = f
        .expect(
            Method::POST,
            "/v1/mcp/catalog/github/connect",
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        first.get("catalogId").and_then(Value::as_str),
        Some("github")
    );
    let second = f
        .expect(
            Method::POST,
            "/v1/mcp/catalog/github/connect",
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        server_id(&first)?,
        server_id(&second)?,
        "connect must be idempotent"
    );

    let catalog = f
        .expect(Method::GET, "/v1/mcp/catalog", None, StatusCode::OK)
        .await?;
    let github = catalog_item(&catalog, "github")?;
    assert_eq!(
        github.get("connectedServerId").and_then(Value::as_str),
        Some(server_id(&first)?.to_string().as_str())
    );
    assert_eq!(
        github.get("connectionStatus").and_then(Value::as_str),
        Some("needs_auth")
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 2. Zero-config discovery + DCR + PKCE callback + auto-sync
// -----------------------------------------------------------------------------

#[tokio::test]
async fn zero_config_oauth_discovery_dcr_callback_and_auto_sync() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mock(true).await?;
    let id = f.create_server("Discovered", &base, "personal").await?;

    // Empty body: every endpoint must come from discovery + RFC 7591 registration.
    let (started, cookie) = f.start_oauth(id).await?;
    assert_eq!(
        started.get("mode").and_then(Value::as_str),
        Some("oauth_redirect"),
        "{started}"
    );
    let authorize_url = started
        .get("authorizeRedirectUrl")
        .and_then(Value::as_str)
        .ok_or("missing authorizeRedirectUrl")?;
    assert!(
        authorize_url.contains("client_id=dcr-client-123"),
        "DCR client id missing: {authorize_url}"
    );
    assert!(
        authorize_url.contains("code_challenge_method=S256"),
        "PKCE S256 missing: {authorize_url}"
    );
    // One cookie per transaction, so two concurrent sign-in tabs cannot overwrite each other.
    assert!(cookie.starts_with("mcp_oauth_binding_"), "{cookie}");
    let state = started
        .get("state")
        .and_then(Value::as_str)
        .ok_or("missing state")?
        .to_owned();

    let (status, headers, body) = f
        .send(
            Method::GET,
            &format!("/v1/mcp/oauth/callback?code=auth-code-1&state={state}"),
            None,
            &[("cookie", cookie)],
        )
        .await?;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let location = headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or("missing Location")?;
    // The SPA serves the Tools view at `/tools`; the callback lands there directly.
    assert_eq!(location, format!("/tools?mcp_connected={id}"));

    let connection = f
        .expect(
            Method::GET,
            &format!("/v1/mcp/servers/{id}/connection"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        connection.get("configured"),
        Some(&json!(true)),
        "{connection}"
    );
    assert_eq!(
        connection.get("authKind").and_then(Value::as_str),
        Some("oauth2")
    );
    assert_eq!(
        connection.get("status").and_then(Value::as_str),
        Some("connected")
    );

    // The callback syncs the catalog, so the Tools view is populated on arrival.
    let servers = f
        .expect(Method::GET, "/v1/mcp/servers", None, StatusCode::OK)
        .await?;
    let listed = servers
        .get("data")
        .and_then(Value::as_array)
        .and_then(|servers| {
            servers
                .iter()
                .find(|server| server.get("id") == Some(&json!(id)))
        })
        .ok_or("server missing from list")?;
    let names: Vec<&str> = listed
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("toolName").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        names,
        vec!["list_issues"],
        "callback must auto-sync tools: {listed}"
    );

    // The exchange really used the discovered token endpoint and the registered client id.
    let forms = mock
        .token_forms
        .lock()
        .map_err(|_| "token forms poisoned")?;
    let form = forms.first().ok_or("token endpoint never called")?;
    assert_eq!(
        form.get("client_id").map(String::as_str),
        Some("dcr-client-123")
    );
    assert_eq!(form.get("code").map(String::as_str), Some("auth-code-1"));
    assert!(
        form.get("code_verifier")
            .is_some_and(|value| !value.is_empty()),
        "PKCE verifier missing: {form:?}"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 3. Graceful manual-token fallback for PAT-only servers
// -----------------------------------------------------------------------------

#[tokio::test]
async fn server_without_oauth_metadata_falls_back_to_manual_token() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mock(false).await?;
    let id = f.create_server("PatOnly", &base, "personal").await?;

    let started = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{id}/oauth/start"),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        started.get("mode").and_then(Value::as_str),
        Some("manual_token"),
        "{started}"
    );
    assert!(
        started
            .get("authorizeRedirectUrl")
            .is_some_and(Value::is_null)
    );
    assert!(
        started
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("API token")),
        "{started}"
    );
    Ok(())
}
