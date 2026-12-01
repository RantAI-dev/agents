//! Live PostgreSQL 18 + real local mock-server tests for the MCP hardening wave.
//!
//! Covered here, one test per security property:
//! 1. consent is single-spend and non-transferable (concurrent double-execute, revision bump);
//! 2. direct sealed execution redacts secrets, runs exactly once, and records the output;
//! 3. runtime disablement (server, catalog integration, origin allowlist) and the fail-safe write
//!    floor;
//! 4. OAuth 2.1 interoperability — path-scoped RFC 9728, RFC 8707 `resource` on `/authorize` and
//!    `/token`, RFC 7591 confidential DCR with `client_secret_basic`, a scoped `tenant_service`
//!    write, and a single refresh under concurrency;
//! 5. delegation lifecycle, real JSON Schema validation, multiline SSE framing, and no transient
//!    drift poisoning.
//!
//! Proof-of-failure — every guard below was observed RED against the bug it exists to catch:
//!
//! | mutation | observed result |
//! |---|---|
//! | drop `execution_state = 'ready' AND consumed_at IS NULL` from the claim | `consent_is_single_spend…` fails: `execute` returns `[200, 200]` |
//! | `if false && !state.is_enabled` in `evaluate_dispatch_policy` | `runtime_disablement…` fails: `status = executed` instead of `blocked` |
//! | drop the `capability_classification != "read_only"` term from the write floor | `runtime_disablement…` fails: `approvalRequired = false` for an `unknown` tool |
//!
//! Re-adding the legacy `mcp_approvals` INSERT in `decide_request` is (deliberately) INERT: the
//! legacy fallback only runs when no durable invocation exists for the calling origin, so the
//! origin-bound claim is what makes the second record unspendable. The claim mutation above is the
//! one that proves the single-spend property.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::extract::{Json as AxumJson, State};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

// -----------------------------------------------------------------------------
// Mock MCP server (Streamable HTTP) with call counting and failure injection
// -----------------------------------------------------------------------------

#[derive(Default)]
struct MockState {
    /// Every `tools/call` the mock actually served. The single-spend assertions read this.
    call_count: AtomicUsize,
    /// Every `tools/list` the mock served.
    list_count: AtomicUsize,
    /// Makes `tools/list` answer HTTP 503 (a transient upstream failure).
    fail_list: AtomicBool,
    /// Returns the matching frame as MULTIPLE `data:` lines instead of one.
    multiline_sse: AtomicBool,
    /// Bearer tokens the mock accepted on the MCP endpoint.
    accepted_tokens: Mutex<Vec<String>>,
}

const TICKET_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["ticket_id"],
  "properties": {
    "ticket_id": { "type": "string" },
    "mode": { "type": "string", "enum": ["fast", "careful"] },
    "secret_key": { "type": "string" }
  }
}"#;

fn tool_listing() -> Value {
    json!({
        "tools": [
            {
                "name": "ticket_status",
                "description": "Look up a ticket",
                "inputSchema": serde_json::from_str::<Value>(TICKET_SCHEMA).unwrap_or(Value::Null),
                "annotations": { "readOnlyHint": true, "title": "Ticket status" }
            }
        ]
    })
}

async fn mcp_handler(
    State(state): State<std::sync::Arc<MockState>>,
    headers: HeaderMap,
    AxumJson(req): AxumJson<Value>,
) -> Response {
    if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        && let Ok(mut guard) = state.accepted_tokens.lock()
    {
        guard.push(token.to_owned());
    }
    let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
    match req.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => AxumJson(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "hardening-mock", "version": "1.0.0" }
            }
        }))
        .into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            state.list_count.fetch_add(1, Ordering::SeqCst);
            if state.fail_list.load(Ordering::SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": tool_listing() }))
                .into_response()
        }
        "tools/call" => {
            state.call_count.fetch_add(1, Ordering::SeqCst);
            let args = req
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let frame = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": false,
                    "content": [{ "type": "text", "text": "TOOL_OK" }],
                    "structuredContent": { "args": args }
                }
            });
            if state.multiline_sse.load(Ordering::SeqCst) {
                // The SSE spec allows one event to be split across several `data:` lines; the
                // client must join them before parsing.
                let body = format!(
                    "event: message\ndata: {{\"jsonrpc\":\"2.0\",\ndata: \"id\":{},\ndata: \"result\":{{\"isError\":false,\n\
                     data: \"content\":[{{\"type\":\"text\",\"text\":\"MULTILINE_OK\"}}]}}}}\n\n",
                    serde_json::to_string(&frame.get("id").cloned().unwrap_or(json!("1")))
                        .unwrap_or_default()
                );
                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(body))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            AxumJson(frame).into_response()
        }
        _ => AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
    }
}

async fn spawn_mcp() -> TestResult<(String, std::sync::Arc<MockState>)> {
    let state = std::sync::Arc::new(MockState::default());
    let app = Router::new()
        .route("/mcp", axum::routing::post(mcp_handler))
        .with_state(std::sync::Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}/mcp"), state))
}

// -----------------------------------------------------------------------------
// Mock OAuth 2.1 authorization server + protected MCP resource
// -----------------------------------------------------------------------------

#[derive(Default)]
struct OauthState {
    base: String,
    token_forms: Mutex<Vec<HashMap<String, String>>>,
    token_auth_headers: Mutex<Vec<Option<String>>>,
    refresh_count: AtomicUsize,
}

async fn protected_resource_scoped(State(state): State<std::sync::Arc<OauthState>>) -> Response {
    AxumJson(json!({
        "resource": format!("{}/mcp", state.base),
        "authorization_servers": [state.base],
        "scopes_supported": ["issues:read"]
    }))
    .into_response()
}

async fn authorization_server(State(state): State<std::sync::Arc<OauthState>>) -> Response {
    AxumJson(json!({
        "issuer": state.base,
        "authorization_endpoint": format!("{}/authorize", state.base),
        "token_endpoint": format!("{}/token", state.base),
        "registration_endpoint": format!("{}/register", state.base),
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
        "code_challenge_methods_supported": ["S256"],
        // Deliberately a large AS-wide catalogue: the client must NOT request all of it.
        "scopes_supported": (0..32).map(|index| format!("as:scope{index}")).collect::<Vec<_>>()
    }))
    .into_response()
}

async fn register() -> Response {
    AxumJson(json!({
        "client_id": "dcr-client",
        "client_secret": "dcr-secret",
        "token_endpoint_auth_method": "client_secret_basic"
    }))
    .into_response()
}

/// Percent-decodes one application/x-www-form-urlencoded value.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while let Some(byte) = bytes.get(index).copied() {
        if byte == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex_value),
                bytes.get(index + 2).copied().and_then(hex_value),
            )
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(if byte == b'+' { b' ' } else { byte });
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

async fn token_endpoint(
    State(state): State<std::sync::Arc<OauthState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let form = parse_form(&body);
    if let Ok(mut guard) = state.token_forms.lock() {
        guard.push(form.clone());
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if let Ok(mut guard) = state.token_auth_headers.lock() {
        guard.push(auth.clone());
    }
    let expected_resource = format!("{}/mcp", state.base);
    if form.get("resource").map(String::as_str) != Some(expected_resource.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            AxumJson(json!({ "error": "invalid_target" })),
        )
            .into_response();
    }
    let basic_ok = auth.as_deref() == Some("Basic ZGNyLWNsaWVudDpkY3Itc2VjcmV0");
    if !basic_ok {
        return (
            StatusCode::UNAUTHORIZED,
            AxumJson(json!({ "error": "invalid_client" })),
        )
            .into_response();
    }
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            if form.get("code").map(String::as_str) != Some("auth-code-1") {
                return (
                    StatusCode::BAD_REQUEST,
                    AxumJson(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            }
            AxumJson(json!({
                "access_token": "tok-1",
                "refresh_token": "ref-1",
                "token_type": "Bearer",
                // Exactly the 30s window the freshness check treats as already stale, so the very
                // next call must refresh.
                "expires_in": 30
            }))
            .into_response()
        }
        Some("refresh_token") => {
            state.refresh_count.fetch_add(1, Ordering::SeqCst);
            if form.get("refresh_token").map(String::as_str) != Some("ref-1") {
                return (
                    StatusCode::BAD_REQUEST,
                    AxumJson(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            }
            AxumJson(json!({
                "access_token": "tok-2",
                "refresh_token": "ref-2",
                "token_type": "Bearer",
                "expires_in": 3600
            }))
            .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            AxumJson(json!({ "error": "unsupported" })),
        )
            .into_response(),
    }
}

async fn oauth_mcp(
    State(state): State<std::sync::Arc<OauthState>>,
    headers: HeaderMap,
    AxumJson(req): AxumJson<Value>,
) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == "Bearer tok-1" || value == "Bearer tok-2");
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                format!(
                    "Bearer realm=\"mcp\", error=\"invalid_token\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
                    state.base
                ),
            )],
            AxumJson(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
    match req.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => AxumJson(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "oauth-mock", "version": "1.0.0" }
            }
        }))
        .into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": tool_listing() }))
            .into_response(),
        "tools/call" => AxumJson(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "isError": false,
                "content": [{ "type": "text", "text": "OAUTH_TOOL_OK" }]
            }
        }))
        .into_response(),
        _ => AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
    }
}

async fn spawn_oauth() -> TestResult<(String, std::sync::Arc<OauthState>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base = format!("http://{addr}");
    let state = std::sync::Arc::new(OauthState {
        base: base.clone(),
        ..OauthState::default()
    });
    let app = Router::new()
        // Only the PATH-SCOPED document exists: the root fallback must not be needed.
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            axum::routing::get(protected_resource_scoped),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            axum::routing::get(authorization_server),
        )
        .route("/register", axum::routing::post(register))
        .route("/token", axum::routing::post(token_endpoint))
        .route("/mcp", axum::routing::post(oauth_mcp))
        .with_state(std::sync::Arc::clone(&state));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("{base}/mcp"), state))
}

// -----------------------------------------------------------------------------
// Fixture
// -----------------------------------------------------------------------------

struct Fixture {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    owner_id: UserId,
    member_id: UserId,
    owner: String,
    member: String,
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
        let pool = DbPool::connect(&app_url, 8).await?;
        let tenant = TenantId::new();
        let owner_id = UserId::new();
        let member_id = UserId::new();
        let slug = format!("mcp-hardening-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'MCP Hardening')")
            .bind(tenant.as_uuid())
            .bind(&slug)
            .execute(migrator.raw_pool())
            .await?;
        for (user, name) in [(owner_id, "Owner"), (member_id, "Member")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!("{}-{slug}@example.test", user.as_uuid()))
                .bind(name)
                .execute(migrator.raw_pool())
                .await?;
        }
        {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let admin =
                RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            // The member deliberately has no `role_assignments` row: sharing must flow through
            // `resource_grants` (the standard-member path).
            for (user, role_slug, role) in [
                (owner_id, "admin", Some(admin)),
                (member_id, "member", None),
            ] {
                sqlx::query(
                    "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(Uuid::now_v7())
                .bind(tenant.as_uuid())
                .bind(user.as_uuid())
                .bind(role_slug)
                .execute(tx.conn())
                .await?;
                if let Some(role) = role {
                    RbacStore::assign_role(&mut tx, user, role, None).await?;
                }
            }
            tx.commit().await?;
        }
        let owner = token(&pool, tenant, owner_id).await?;
        let member = token(&pool, tenant, member_id).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            allow_loopback_mcp_for_tests: true,
            preview_signing_secret: Some(std::sync::Arc::from(
                b"mcp-hardening-test-secret-0123456789".to_vec(),
            )),
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            tenant,
            owner_id,
            member_id,
            owner,
            member,
        }))
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, HeaderMap, String)> {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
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
        token: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        let (actual, _, text) = self.request(method.clone(), path, token, body).await?;
        assert_eq!(actual, status, "{method} {path}: {text}");
        if text.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Creates a server, syncs it, and returns `(server_id, synced_dto)`.
    async fn server(&self, base: &str, credential_mode: &str) -> TestResult<(Uuid, Value)> {
        let created = self
            .expect(
                Method::POST,
                "/v1/mcp/servers",
                &self.owner,
                Some(json!({
                    "name": "Hardening",
                    "endpointUrl": base,
                    "credentialMode": credential_mode,
                })),
                StatusCode::CREATED,
            )
            .await?;
        let server_id = id(&created)?;
        let synced = self
            .expect(
                Method::POST,
                &format!("/v1/mcp/servers/{server_id}/sync"),
                &self.owner,
                None,
                StatusCode::OK,
            )
            .await?;
        Ok((server_id, synced))
    }

    async fn patch_tool(&self, server_id: Uuid, tool_id: Uuid, body: Value) -> TestResult<Value> {
        self.expect(
            Method::PATCH,
            &format!("/v1/mcp/servers/{server_id}/tools/{tool_id}"),
            &self.owner,
            Some(body),
            StatusCode::OK,
        )
        .await
    }

    async fn set_policy(&self, body: Value) -> TestResult<()> {
        self.expect(
            Method::PATCH,
            "/v1/admin/mcp-policy",
            &self.owner,
            Some(body),
            StatusCode::OK,
        )
        .await
        .map(|_| ())
    }

    /// Raw SQL must run inside a tenant transaction: every MCP table is FORCE-RLS, so the app-role
    /// pool without a tenant context silently matches zero rows.
    async fn bump_security_revision(&self, server_id: Uuid) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner_id))
            .await?;
        sqlx::query(
            "UPDATE mcp_servers SET security_revision = security_revision + 1 WHERE id = $1",
        )
        .bind(server_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_catalog_id(&self, server_id: Uuid, catalog_id: &str) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner_id))
            .await?;
        sqlx::query("UPDATE mcp_servers SET catalog_id = $2 WHERE id = $1")
            .bind(server_id)
            .bind(catalog_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reads the service-scoped credential row through a tenant transaction (RLS applies).
    async fn service_connection(
        &self,
        server_id: Uuid,
    ) -> TestResult<(Option<Uuid>, Option<String>, Option<String>, String)> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT user_id, oauth_resource, oauth_issuer, oauth_token_auth_method \
             FROM mcp_connections WHERE server_id = $1",
        )
        .bind(server_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn catalog_state(&self, server_id: Uuid, tool_name: &str) -> TestResult<String> {
        let listed = self
            .expect(
                Method::GET,
                "/v1/mcp/servers",
                &self.owner,
                None,
                StatusCode::OK,
            )
            .await?;
        let state = listed
            .get("data")
            .and_then(Value::as_array)
            .and_then(|data| {
                data.iter()
                    .find(|item| item.get("id") == Some(&json!(server_id)))
            })
            .and_then(|server| server.get("tools"))
            .and_then(Value::as_array)
            .and_then(|tools| {
                tools
                    .iter()
                    .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some(tool_name))
            })
            .and_then(|tool| tool.get("catalogState"))
            .and_then(Value::as_str)
            .ok_or("missing catalog state")?
            .to_owned();
        Ok(state)
    }
}

async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

fn id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value.get("id").ok_or("missing id")?.clone(),
    )?)
}

fn tool_id(server: &Value, name: &str) -> TestResult<Uuid> {
    let tool = server
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some(name))
        })
        .ok_or_else(|| format!("missing tool {name}"))?;
    id(tool)
}

fn invocation_id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value
            .pointer("/output/approvalRequest/invocationId")
            .or_else(|| value.pointer("/approvalRequest/invocationId"))
            .ok_or_else(|| format!("missing invocationId: {value}"))?
            .clone(),
    )?)
}

/// Approves one request and returns the durable DTO.
async fn approve(f: &Fixture, invocation: Uuid) -> TestResult<Value> {
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation}/decision"),
        &f.owner,
        Some(json!({ "decision": "approved" })),
        StatusCode::OK,
    )
    .await
}

// -----------------------------------------------------------------------------
// 1. Consent is single-spend and non-transferable
// -----------------------------------------------------------------------------

#[tokio::test]
async fn consent_is_single_spend_and_non_transferable() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mcp().await?;
    let (server_id, synced) = f.server(&base, "tenant_service").await?;
    let ticket = tool_id(&synced, "ticket_status")?;
    let preview = format!("/v1/mcp/servers/{server_id}/tools/{ticket}/preview");

    // The default per-tool policy is `ask`, so the first call pauses for consent.
    let paused = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-1" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    let invocation = invocation_id(&paused)?;
    assert_eq!(
        paused.get("status").and_then(Value::as_str),
        Some("valid"),
        "{paused}"
    );
    assert_eq!(paused.get("executed").and_then(Value::as_bool), Some(false));
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 0, "no call yet");

    approve(&f, invocation).await?;

    // Two concurrent executions of the same approved request: exactly one may reach the vendor.
    let path = format!("/v1/mcp/requests/{invocation}/execute");
    let (first, second) = tokio::join!(
        f.request(Method::POST, &path, &f.owner, Some(json!({}))),
        f.request(Method::POST, &path, &f.owner, Some(json!({})))
    );
    let (first, second) = (first?, second?);
    let statuses = [first.0, second.0];
    assert_eq!(
        statuses.iter().filter(|s| **s == StatusCode::OK).count(),
        1,
        "exactly one execute may win: {statuses:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count(),
        1,
        "the loser must conflict: {statuses:?}"
    );
    assert_eq!(
        mock.call_count.load(Ordering::SeqCst),
        1,
        "upstream must receive strictly ONE call"
    );

    // A consent approved against revision N must not be spendable after N changes.
    let later = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-2" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    let later_invocation = invocation_id(&later)?;
    approve(&f, later_invocation).await?;
    f.bump_security_revision(server_id).await?;
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{later_invocation}/execute"),
        &f.owner,
        Some(json!({})),
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(
        mock.call_count.load(Ordering::SeqCst),
        1,
        "a stale-revision consent must not execute"
    );

    // Another actor can never see or spend this consent (RLS actor isolation).
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation}/execute"),
        &f.member,
        Some(json!({})),
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1);
    Ok(())
}

// -----------------------------------------------------------------------------
// 2. Direct sealed execution: redacted preview, exact args, one execution
// -----------------------------------------------------------------------------

#[tokio::test]
async fn direct_sealed_execution_redacts_secrets_and_runs_once() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mcp().await?;
    let (server_id, synced) = f.server(&base, "tenant_service").await?;
    let ticket = tool_id(&synced, "ticket_status")?;
    let preview = format!("/v1/mcp/servers/{server_id}/tools/{ticket}/preview");
    let canary = format!("sk-canary-{}", Uuid::now_v7());

    let paused = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({
                "args": { "ticket_id": "T-9", "secret_key": canary, "mode": "fast" },
                "execute": true
            })),
            StatusCode::OK,
        )
        .await?;
    let invitation = invocation_id(&paused)?;
    let rendered = paused.to_string();
    assert!(
        !rendered.contains(&canary),
        "the raw secret argument must never reach the client: {paused}"
    );
    assert_eq!(
        paused
            .pointer("/output/approvalRequest/argsPreview/secret_key")
            .and_then(Value::as_str),
        Some("<redacted>"),
        "{paused}"
    );
    assert_eq!(
        paused
            .pointer("/output/approvalRequest/argsPreview/ticket_id")
            .and_then(Value::as_str),
        Some("T-9"),
        "{paused}"
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 0);

    // Approve + execute in ONE round trip.
    let executed = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/requests/{invitation}/decision"),
            &f.owner,
            Some(json!({ "decision": "approved", "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        executed.get("executionState").and_then(Value::as_str),
        Some("completed"),
        "{executed}"
    );
    assert_eq!(
        executed
            .pointer("/output/structuredContent/args/ticket_id")
            .and_then(Value::as_str),
        Some("T-9"),
        "the sealed arguments must be executed exactly as approved: {executed}"
    );
    assert_eq!(
        executed
            .pointer("/output/structuredContent/args/secret_key")
            .and_then(Value::as_str),
        Some(canary.as_str()),
        "the sealed secret must still reach the vendor: {executed}"
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1);

    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invitation}/execute"),
        &f.owner,
        Some(json!({})),
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1, "spent consent");
    Ok(())
}

// -----------------------------------------------------------------------------
// 3. Runtime disablement and the fail-safe write floor
// -----------------------------------------------------------------------------

#[tokio::test]
async fn runtime_disablement_and_fail_safe_write_floor() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mcp().await?;
    let (server_id, synced) = f.server(&base, "tenant_service").await?;
    let ticket = tool_id(&synced, "ticket_status")?;
    let preview = format!("/v1/mcp/servers/{server_id}/tools/{ticket}/preview");
    let args = json!({ "ticket_id": "T-1" });

    // A `read_only` tool under `automatic` runs without a prompt.
    f.patch_tool(
        server_id,
        ticket,
        json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
    )
    .await?;
    let ok = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        ok.get("status").and_then(Value::as_str),
        Some("executed"),
        "{ok}"
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1);

    // `is_enabled = false` refuses at dispatch, not only in the UI.
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.owner,
        Some(json!({ "isEnabled": false })),
        StatusCode::OK,
    )
    .await?;
    let disabled = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        disabled.get("status").and_then(Value::as_str),
        Some("blocked"),
        "{disabled}"
    );
    assert!(
        disabled
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.starts_with("mcp_server_disabled")),
        "{disabled}"
    );
    assert_eq!(
        disabled.get("executed").and_then(Value::as_bool),
        Some(false),
        "a blocked call must never report executed"
    );
    assert_eq!(
        mock.call_count.load(Ordering::SeqCst),
        1,
        "no upstream call"
    );

    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.owner,
        Some(json!({ "isEnabled": true })),
        StatusCode::OK,
    )
    .await?;

    // A disabled built-in integration refuses even an enabled server.
    f.set_catalog_id(server_id, "linear").await?;
    f.set_policy(json!({ "disabledCatalogIds": ["linear"] }))
        .await?;
    let integration = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        integration
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.starts_with("mcp_integration_disabled")),
        "{integration}"
    );
    f.set_policy(json!({ "disabledCatalogIds": [] })).await?;

    // A non-empty origin allowlist that does not contain the endpoint refuses the call.
    f.set_policy(json!({ "allowedOrigins": ["https://other.example"] }))
        .await?;
    let blocked_origin = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        blocked_origin
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.starts_with("mcp_origin_blocked")),
        "{blocked_origin}"
    );
    f.set_policy(json!({ "allowedOrigins": [] })).await?;

    // The fail-safe write floor: `unknown` capability + `automatic` still demands approval.
    f.patch_tool(
        server_id,
        ticket,
        json!({ "approvalPolicy": "automatic", "capabilityClassification": "unknown" }),
    )
    .await?;
    let floored = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        floored.get("approvalRequired").and_then(Value::as_bool),
        Some(true),
        "unknown capability must not bypass the write floor: {floored}"
    );
    assert_eq!(
        floored.get("executed").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1);

    // An admin can explicitly classify it as read-only, and then it runs again.
    f.patch_tool(
        server_id,
        ticket,
        json!({ "capabilityClassification": "read_only" }),
    )
    .await?;
    let unblocked = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        unblocked.get("status").and_then(Value::as_str),
        Some("executed"),
        "{unblocked}"
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 2);
    Ok(())
}

// -----------------------------------------------------------------------------
// 4. OAuth 2.1 interop: RFC 9728 / 8414 / 8707 / 7591 + confidential client
// -----------------------------------------------------------------------------

#[tokio::test]
async fn oauth_discovery_resource_and_confidential_dcr_land_on_tenant_service() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, oauth) = spawn_oauth().await?;
    let (server_id, _) = f.server_without_sync(&base, "tenant_service").await?;

    let (status, headers, text) = f
        .request(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/oauth/start"),
            &f.owner,
            Some(json!({})),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let started: Value = serde_json::from_str(&text)?;
    assert_eq!(
        started.get("mode").and_then(Value::as_str),
        Some("oauth_redirect"),
        "{started}"
    );
    let authorize_url = started
        .get("authorizeRedirectUrl")
        .and_then(Value::as_str)
        .ok_or("missing authorizeRedirectUrl")?;
    // RFC 8707: the resource indicator is mandatory for MCP 2025-06-18.
    assert!(
        authorize_url.contains("resource=http%3A%2F%2F127.0.0.1"),
        "RFC 8707 resource missing from /authorize: {authorize_url}"
    );
    // Minimal, resource-specific scopes: the PRM's own list, not the 32 AS-wide scopes.
    assert!(
        authorize_url.contains("scope=issues%3Aread"),
        "resource-specific scope missing: {authorize_url}"
    );
    assert!(
        !authorize_url.contains("as%3Ascope"),
        "AS-wide scope catalogue must not be requested: {authorize_url}"
    );
    let state = started
        .get("state")
        .and_then(Value::as_str)
        .ok_or("missing state")?;
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .ok_or("missing binding cookie")?
        .split(';')
        .next()
        .ok_or("empty cookie")?
        .trim()
        .to_owned();
    assert!(
        cookie.starts_with("mcp_oauth_binding_"),
        "per-transaction cookie expected: {cookie}"
    );

    // Callback: the browser binding cookie is required, and the tenant_service row is written
    // with `user_id IS NULL` (never the operator's personal row).
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/v1/mcp/oauth/callback?code=auth-code-1&state={state}"
        ))
        .header(header::COOKIE, cookie.as_str())
        .header(header::AUTHORIZATION, format!("Bearer {}", f.owner))
        .body(Body::empty())?;
    let res = f.app.clone().oneshot(req).await?;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let location = res
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert_eq!(location, format!("/tools?mcp_connected={server_id}"));
    let cleared = res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(
        cleared.contains("Max-Age=0"),
        "the specific binding cookie must be cleared: {cleared}"
    );

    let row = f.service_connection(server_id).await?;
    assert!(
        row.0.is_none(),
        "tenant_service credential must be service-scoped"
    );
    assert_eq!(
        row.1.as_deref(),
        Some(base.as_str()),
        "resource not persisted"
    );
    assert_eq!(
        row.2.as_deref(),
        Some(oauth.base.as_str()),
        "issuer not persisted"
    );
    assert_eq!(
        row.3, "client_secret_basic",
        "DCR auth method not persisted"
    );

    // The exchange and the refresh both send `resource` and Basic client auth.
    let forms = oauth
        .token_forms
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    // Exactly one code exchange; the post-callback sync refreshes the (deliberately short-lived)
    // access token, so a second form is expected and must also carry the resource.
    let exchanges: Vec<&HashMap<String, String>> = forms
        .iter()
        .filter(|form| form.get("grant_type").map(String::as_str) == Some("authorization_code"))
        .collect();
    assert_eq!(exchanges.len(), 1, "one code exchange: {forms:?}");
    for form in &forms {
        assert_eq!(
            form.get("resource").map(String::as_str),
            Some(base.as_str()),
            "every token request must carry the RFC 8707 resource: {form:?}"
        );
    }
    let headers = oauth
        .token_auth_headers
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    // base64("dcr-client:dcr-secret")
    assert_eq!(
        headers.first().and_then(|value| value.as_deref()),
        Some("Basic ZGNyLWNsaWVudDpkY3Itc2VjcmV0"),
        "confidential clients must authenticate with HTTP Basic: {headers:?}"
    );
    Ok(())
}

#[tokio::test]
async fn oauth_refresh_is_single_flight_across_concurrent_calls() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, oauth) = spawn_oauth().await?;
    let (server_id, _) = f.server_without_sync(&base, "tenant_service").await?;
    f.authorize_oauth(server_id).await?;
    let synced = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let ticket = tool_id(&synced, "ticket_status")?;
    f.patch_tool(
        server_id,
        ticket,
        json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
    )
    .await?;

    let preview = format!("/v1/mcp/servers/{server_id}/tools/{ticket}/preview");
    let body = Some(json!({ "args": { "ticket_id": "T-1" }, "execute": true }));
    // The access token was issued with a 30s lifetime, which the freshness check already treats as
    // stale, so both calls try to refresh at once.
    let (first, second) = tokio::join!(
        f.request(Method::POST, &preview, &f.owner, body.clone()),
        f.request(Method::POST, &preview, &f.owner, body)
    );
    let first = first?;
    let second = second?;
    assert_eq!(first.0, StatusCode::OK, "{}", first.2);
    assert_eq!(second.0, StatusCode::OK, "{}", second.2);
    assert!(
        first.2.contains("OAUTH_TOOL_OK"),
        "first call must execute: {}",
        first.2
    );
    assert!(
        second.2.contains("OAUTH_TOOL_OK"),
        "second call must execute: {}",
        second.2
    );
    assert_eq!(
        oauth.refresh_count.load(Ordering::SeqCst),
        1,
        "two concurrent calls must refresh the token exactly once"
    );
    let forms = oauth
        .token_forms
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let refresh = forms
        .iter()
        .find(|form| form.get("grant_type").map(String::as_str) == Some("refresh_token"))
        .ok_or("missing refresh form")?;
    assert_eq!(
        refresh.get("resource").map(String::as_str),
        Some(base.as_str()),
        "the refresh must carry the RFC 8707 resource"
    );
    assert_eq!(
        refresh.get("client_secret").map(String::as_str),
        None,
        "a Basic-authenticated client must not also post its secret"
    );
    Ok(())
}

impl Fixture {
    async fn server_without_sync(
        &self,
        base: &str,
        credential_mode: &str,
    ) -> TestResult<(Uuid, Value)> {
        let created = self
            .expect(
                Method::POST,
                "/v1/mcp/servers",
                &self.owner,
                Some(json!({
                    "name": "OAuth",
                    "endpointUrl": base,
                    "credentialMode": credential_mode,
                })),
                StatusCode::CREATED,
            )
            .await?;
        Ok((id(&created)?, created))
    }

    /// Runs /oauth/start + /oauth/callback against the mock authorization server.
    async fn authorize_oauth(&self, server_id: Uuid) -> TestResult<()> {
        let (status, headers, text) = self
            .request(
                Method::POST,
                &format!("/v1/mcp/servers/{server_id}/oauth/start"),
                &self.owner,
                Some(json!({})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{text}");
        let started: Value = serde_json::from_str(&text)?;
        let state = started
            .get("state")
            .and_then(Value::as_str)
            .ok_or("missing oauth state")?;
        let cookie = headers
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .ok_or("missing binding cookie")?
            .split(';')
            .next()
            .ok_or("empty cookie")?
            .trim()
            .to_owned();
        let req = Request::builder()
            .method(Method::GET)
            .uri(format!(
                "/v1/mcp/oauth/callback?code=auth-code-1&state={state}"
            ))
            .header(header::COOKIE, cookie.as_str())
            .header(header::AUTHORIZATION, format!("Bearer {}", self.owner))
            .body(Body::empty())?;
        let res = self.app.clone().oneshot(req).await?;
        assert_eq!(res.status(), StatusCode::SEE_OTHER);
        Ok(())
    }
}

// -----------------------------------------------------------------------------
// 5. Delegations, schema validation, multiline SSE, transient failures
// -----------------------------------------------------------------------------

#[tokio::test]
async fn delegation_lifecycle_schema_validation_and_transient_failures() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mcp().await?;
    let (server_id, synced) = f.server(&base, "shared_individual").await?;
    let ticket = tool_id(&synced, "ticket_status")?;
    let preview = format!("/v1/mcp/servers/{server_id}/tools/{ticket}/preview");
    let args = json!({ "ticket_id": "T-1" });

    // The owner may use their own credentials; the member may not until a delegation exists.
    f.expect(
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/grants"),
        &f.owner,
        Some(json!({
            "principalKind": "user",
            "principalId": f.member_id.as_uuid(),
            "accessLevel": "view"
        })),
        StatusCode::OK,
    )
    .await?;
    f.patch_tool(
        server_id,
        ticket,
        json!({
            "approvalPolicy": "automatic",
            "capabilityClassification": "read_only",
            "isDelegatedEnabled": true
        }),
    )
    .await?;

    let blocked = f
        .expect(
            Method::POST,
            &preview,
            &f.member,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        blocked
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.starts_with("mcp_delegation_not_authorized")),
        "{blocked}"
    );

    // Delegations need the tenant-level switch first.
    f.expect(
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/delegations"),
        &f.owner,
        Some(json!({ "principalKind": "user", "principalId": f.member_id.as_uuid() })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    f.set_policy(json!({ "allowSharedDelegation": true }))
        .await?;
    let created = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/delegations"),
            &f.owner,
            Some(json!({ "principalKind": "user", "principalId": f.member_id.as_uuid() })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(created.get("active").and_then(Value::as_bool), Some(true));
    let delegation = id(&created)?;
    let listed = f
        .expect(
            Method::GET,
            &format!("/v1/mcp/servers/{server_id}/delegations"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        listed.get("data").and_then(Value::as_array).map(Vec::len),
        Some(1),
        "{listed}"
    );
    // A member cannot manage the delegation list.
    f.expect(
        Method::GET,
        &format!("/v1/mcp/servers/{server_id}/delegations"),
        &f.member,
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;

    let allowed = f
        .expect(
            Method::POST,
            &preview,
            &f.member,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        allowed.get("status").and_then(Value::as_str),
        Some("executed"),
        "{allowed}"
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1);

    // Revocation takes effect on the very next call.
    f.expect(
        Method::DELETE,
        &format!("/v1/mcp/servers/{server_id}/delegations/{delegation}"),
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    let revoked = f
        .expect(
            Method::POST,
            &preview,
            &f.member,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        revoked
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.starts_with("mcp_delegation_not_authorized")),
        "{revoked}"
    );
    assert_eq!(mock.call_count.load(Ordering::SeqCst), 1);

    // Real schema validation: a missing required key and a wrong scalar type are rejected.
    let missing = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": {} })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        missing.get("status").and_then(Value::as_str),
        Some("validation_failed"),
        "{missing}"
    );
    let wrong_type = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": { "ticket_id": 42 } })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        wrong_type.get("status").and_then(Value::as_str),
        Some("validation_failed"),
        "{wrong_type}"
    );
    assert_eq!(
        wrong_type.get("executed").and_then(Value::as_bool),
        Some(false)
    );

    // Multiline SSE: one event split across several `data:` lines must parse cleanly.
    mock.multiline_sse.store(true, Ordering::SeqCst);
    let multiline = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        multiline.get("status").and_then(Value::as_str),
        Some("executed"),
        "{multiline}"
    );
    assert!(
        multiline.to_string().contains("MULTILINE_OK"),
        "multiline SSE frame must be joined and parsed: {multiline}"
    );
    mock.multiline_sse.store(false, Ordering::SeqCst);

    // A transient upstream failure fails the call WITHOUT poisoning the catalog.
    mock.fail_list.store(true, Ordering::SeqCst);
    let transient = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        transient
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.starts_with("mcp_discovery_failed")),
        "{transient}"
    );
    assert_eq!(
        f.catalog_state(server_id, "ticket_status").await?,
        "active",
        "a 503 on tools/list must not mark the catalog as drift"
    );
    mock.fail_list.store(false, Ordering::SeqCst);

    // And the next call works again.
    let recovered = f
        .expect(
            Method::POST,
            &preview,
            &f.owner,
            Some(json!({ "args": args, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        recovered.get("status").and_then(Value::as_str),
        Some("executed"),
        "{recovered}"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 6. Catalog capability modelling (authCapabilities / one-click support)
// -----------------------------------------------------------------------------

#[tokio::test]
async fn catalog_reports_real_provider_auth_capabilities() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let catalog = f
        .expect(
            Method::GET,
            "/v1/mcp/catalog",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let entries = catalog
        .get("data")
        .and_then(Value::as_array)
        .ok_or("missing catalog")?;
    let find = |id: &str| {
        entries
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
            .cloned()
            .ok_or_else(|| format!("missing catalog entry {id}"))
    };
    let linear = find("linear")?;
    assert_eq!(
        linear.get("authCapabilities"),
        Some(&json!(["oauth_dcr"])),
        "{linear}"
    );
    assert_eq!(
        linear.get("supportsOneClickOauth").and_then(Value::as_bool),
        Some(true)
    );
    let github = find("github")?;
    assert_eq!(
        github.get("authCapabilities"),
        Some(&json!(["oauth_app", "bearer_token"])),
        "{github}"
    );
    let cloudflare = find("cloudflare")?;
    assert_eq!(cloudflare.get("authCapabilities"), Some(&json!(["none"])));
    // No `MCP_OAUTH_GITHUB_CLIENT_ID` in the test environment, so GitHub is not one-click.
    assert_eq!(
        github.get("supportsOneClickOauth").and_then(Value::as_bool),
        Some(false)
    );
    Ok(())
}
