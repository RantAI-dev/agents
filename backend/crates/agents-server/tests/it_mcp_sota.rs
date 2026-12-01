//! Live PostgreSQL 18 + real local Streamable-HTTP MCP server tests for MCP Waves 1 + 2.
//!
//! Covers: `initialize`/`Mcp-Session-Id` handshake, paginated `tools/list`, SSE `tools/call` that
//! returns before EOF, the 64 KiB response cap, fail-closed live schema discovery, catalog pruning,
//! sealed write-only credentials (tenant/actor isolation), durable `mcp_invocations` consent, RBAC
//! sharing for standard members, the Tool Playground, and admin MCP governance.

use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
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
// Mock MCP server (real HTTP, Streamable HTTP 2025-03-26 behaviour)
// -----------------------------------------------------------------------------

#[derive(Default)]
struct MockState {
    /// Mutates the `lookup_ticket` schema so live discovery disagrees with the approved hash.
    drift: AtomicBool,
    /// Drops `audit_status` from `tools/list` so sync must mark it `removed`.
    drop_status: AtomicBool,
    /// Every `Authorization` header the mock observed (`None` = header absent).
    auth_seen: Mutex<Vec<Option<String>>>,
}

fn lookup_schema(drift: bool) -> Value {
    if drift {
        json!({
            "type": "object",
            "properties": {
                "ticket_id": { "type": "string" },
                "extra_drifted_field": { "type": "string" }
            },
            "required": ["ticket_id"]
        })
    } else {
        json!({
            "type": "object",
            "properties": { "ticket_id": { "type": "string" } },
            "required": ["ticket_id"]
        })
    }
}

fn tool_listing(state: &MockState) -> Vec<Value> {
    let mut tools = vec![json!({
        "name": "lookup_ticket",
        "description": "Look up a support ticket",
        "inputSchema": lookup_schema(state.drift.load(Ordering::SeqCst))
    })];
    tools.push(json!({
        "name": "ping_status",
        "description": "Check service status",
        "inputSchema": {
            "type": "object",
            "properties": { "input": { "type": "string" } }
        }
    }));
    if !state.drop_status.load(Ordering::SeqCst) {
        tools.push(json!({
            "name": "audit_status",
            "description": "Audit service status",
            "inputSchema": {
                "type": "object",
                "properties": { "input": { "type": "string" } }
            }
        }));
    }
    tools
}

fn record_auth(state: &MockState, headers: &HeaderMap) {
    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if let Ok(mut guard) = state.auth_seen.lock() {
        guard.push(value);
    }
}

async fn mcp_handler(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    AxumJson(req): AxumJson<Value>,
) -> Response {
    record_auth(&state, &headers);
    let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize" => {
            let mut res = AxumJson(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "sota-mock", "version": "1.0.0" }
                }
            }))
            .into_response();
            res.headers_mut().insert(
                HeaderName::from_static("mcp-session-id"),
                HeaderValue::from_static("sota-session-1"),
            );
            res
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            let cursor = req
                .pointer("/params/cursor")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tools = tool_listing(&state);
            let (page, next) = if cursor == "page-2" {
                // Deliberate duplicate name: pagination must de-duplicate it.
                let mut page = vec![
                    tools
                        .first()
                        .cloned()
                        .unwrap_or_else(|| json!({"name": "lookup_ticket"})),
                ];
                page.extend(tools.iter().skip(1).cloned());
                (page, Value::Null)
            } else {
                (
                    tools.iter().take(2).cloned().collect::<Vec<_>>(),
                    json!("page-2"),
                )
            };
            let mut result = json!({ "tools": page });
            if !next.is_null()
                && let Some(object) = result.as_object_mut()
            {
                object.insert("nextCursor".to_owned(), next);
            }
            AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
        }
        "tools/call" => {
            // SSE: the matching frame arrives first, then >64 KiB of keepalive padding. The client
            // must return at the frame; waiting for EOF would trip the byte cap.
            let frame = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": false,
                    "content": [{ "type": "text", "text": "SSE_OK" }]
                }
            });
            let padding = ": keepalive\n\n".repeat(8000);
            let body = format!("event: message\ndata: {frame}\n\n{padding}");
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(body))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        _ => AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
    }
}

async fn huge_handler() -> Response {
    // > MAX_MCP_RESPONSE_BYTES (4 MiB): must surface as `ResponseTooLarge` → HTTP 502.
    let padding = "x".repeat(agents_mcp::MAX_MCP_RESPONSE_BYTES + 16 * 1024);
    AxumJson(json!({
        "jsonrpc": "2.0",
        "id": "1",
        "result": {
            "tools": [{
                "name": "huge",
                "description": padding,
                "inputSchema": { "type": "object" }
            }]
        }
    }))
    .into_response()
}

async fn spawn_mock() -> TestResult<(String, Arc<MockState>)> {
    let state = Arc::new(MockState::default());
    let app = Router::new()
        .route("/mcp", axum::routing::post(mcp_handler))
        .route("/mcp-huge", axum::routing::post(huge_handler))
        .with_state(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), state))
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
    peer: String,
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
        let member_id = UserId::new();
        let peer_id = UserId::new();
        let slug = format!("mcp-sota-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'MCP SOTA')")
            .bind(tenant.as_uuid())
            .bind(&slug)
            .execute(migrator.raw_pool())
            .await?;
        for (user, name) in [
            (owner_id, "Owner"),
            (member_id, "Member"),
            (peer_id, "Peer"),
        ] {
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
            // Owner + peer are admins with explicit roles; the member deliberately has *no*
            // `role_assignments` row so sharing must flow through `resource_grants`.
            for (user, role_slug, role) in [
                (owner_id, "admin", Some(admin)),
                (peer_id, "admin", Some(admin)),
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
        let peer = token(&pool, tenant, peer_id).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            allow_loopback_mcp_for_tests: true,
            preview_signing_secret: Some(Arc::from(b"mcp-sota-test-secret-0123456789".to_vec())),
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
            peer,
        }))
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, String)> {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
        let res = self.app.clone().oneshot(req).await?;
        let status = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        Ok((status, text))
    }

    async fn expect(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        let (actual, text) = self.request(method.clone(), path, token, body).await?;
        assert_eq!(actual, status, "{method} {path}: {text}");
        if text.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    async fn create_server(
        &self,
        name: &str,
        base: &str,
        credential_mode: &str,
    ) -> TestResult<(Uuid, Value)> {
        let created = self
            .expect(
                Method::POST,
                "/v1/mcp/servers",
                &self.owner,
                Some(json!({
                    "name": name,
                    "endpointUrl": format!("{base}/mcp"),
                    "credentialMode": credential_mode,
                })),
                StatusCode::CREATED,
            )
            .await?;
        Ok((id(&created)?, created))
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

fn tool<'a>(server: &'a Value, name: &str) -> TestResult<&'a Value> {
    server
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some(name))
        })
        .ok_or_else(|| format!("missing tool {name} in {server}").into())
}

fn tool_id(server: &Value, name: &str) -> TestResult<Uuid> {
    id(tool(server, name)?)
}

fn status_ok(value: &Value) -> bool {
    value.get("ok").and_then(Value::as_bool).unwrap_or(false)
}

// -----------------------------------------------------------------------------
// 1. Protocol, pagination, SSE early return, size cap, pruning, fail-closed drift
// -----------------------------------------------------------------------------

#[tokio::test]
async fn streamable_http_pagination_sse_cap_pruning_and_fail_closed_drift() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mock().await?;
    let (server_id, _) = f.create_server("SOTA", &base, "tenant_service").await?;

    let synced = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    // Two pages, one deliberately duplicated name → exactly three unique tools.
    let tools = synced
        .get("tools")
        .and_then(Value::as_array)
        .ok_or("missing tools")?;
    assert_eq!(tools.len(), 3, "pagination must de-duplicate: {synced}");
    assert_eq!(
        synced.get("lastSyncStatus").and_then(Value::as_str),
        Some("ok")
    );
    assert_eq!(
        synced.get("catalogGeneration").and_then(Value::as_i64),
        Some(1)
    );

    // Session support + tool count from the live connection test.
    let test = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/test"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(status_ok(&test), "{test}");
    assert_eq!(
        test.get("sessionSupported").and_then(Value::as_bool),
        Some(true),
        "{test}"
    );
    assert_eq!(test.get("toolCount").and_then(Value::as_i64), Some(3));

    let ping_id = tool_id(&synced, "ping_status")?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}/tools/{ping_id}"),
        &f.owner,
        Some(json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" })),
        StatusCode::OK,
    )
    .await?;

    // SSE `tools/call` must return the matching frame, not wait for EOF (>64 KiB follows it).
    let played = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/tools/{ping_id}/preview"),
            &f.owner,
            Some(json!({ "args": { "input": "hello" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        played.get("executed").and_then(Value::as_bool),
        Some(true),
        "{played}"
    );
    let output = played.get("output").ok_or("missing output")?;
    assert!(status_ok(output), "{played}");
    assert!(
        output.to_string().contains("SSE_OK"),
        "SSE frame missing: {played}"
    );

    // Drift: sync preserves the approved hash and flips the tool to `drift`.
    mock.drift.store(true, Ordering::SeqCst);
    let drifted = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let lookup = tool(&drifted, "lookup_ticket")?;
    assert_eq!(
        lookup.get("catalogState").and_then(Value::as_str),
        Some("drift")
    );
    assert_eq!(
        lookup.get("isDelegatedEnabled").and_then(Value::as_bool),
        Some(false)
    );
    assert_ne!(
        lookup.get("approvedSchemaSha256"),
        lookup.get("observedSchemaSha256")
    );
    let lookup_id = id(lookup)?;

    // FAIL CLOSED on tenant_service: execution refuses, even though the mock would answer.
    let blocked = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}/preview"),
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-1" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        blocked.to_string().contains("mcp_schema_drift_detected"),
        "drift must fail closed: {blocked}"
    );

    // Explicit re-approval restores execution and bumps the server security revision.
    let approved = f
        .expect(
            Method::PATCH,
            &format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}"),
            &f.owner,
            Some(json!({
                "approveObservedSchema": true,
                "approvalPolicy": "automatic",
                "capabilityClassification": "read_only"
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        approved.get("catalogState").and_then(Value::as_str),
        Some("active")
    );
    assert_eq!(
        approved.get("approvedSchemaSha256"),
        approved.get("observedSchemaSha256")
    );
    let listed = f
        .expect(
            Method::GET,
            "/v1/mcp/servers",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let listed_server = listed
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter()
                .find(|item| item.get("id") == Some(&json!(server_id)))
        })
        .ok_or("server missing from list")?;
    assert_eq!(
        listed_server
            .get("securityRevision")
            .and_then(Value::as_i64),
        Some(2)
    );

    let restored = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}/preview"),
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-1" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        restored.pointer("/output/ok").and_then(Value::as_bool),
        Some(true),
        "re-approved tool must execute: {restored}"
    );

    // Live discovery fails closed even while the catalog still says `active`: the upstream schema
    // silently changed, and no sync has run to record it yet.
    mock.drift.store(false, Ordering::SeqCst);
    let stale_live = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}/preview"),
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-2" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        stale_live.to_string().contains("mcp_schema_drift_detected"),
        "live discovery must refuse a silently drifted schema: {stale_live}"
    );
    let after_live_drift = f
        .expect(
            Method::GET,
            "/v1/mcp/servers",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let looked_up = after_live_drift
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter()
                .find(|item| item.get("id") == Some(&json!(server_id)))
        })
        .and_then(|item| item.get("tools"))
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some("lookup_ticket"))
        })
        .ok_or("lookup tool missing after live drift")?;
    assert_eq!(
        looked_up.get("catalogState").and_then(Value::as_str),
        Some("drift"),
        "live discovery must persist the drift"
    );

    // Re-sync + explicit approval restores the catalog for the pruning step.
    f.expect(
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/sync"),
        &f.owner,
        None,
        StatusCode::OK,
    )
    .await?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}"),
        &f.owner,
        Some(json!({ "approveObservedSchema": true })),
        StatusCode::OK,
    )
    .await?;

    // Pruning: a tool that disappears is marked `removed`, never silently deleted.
    mock.drop_status.store(true, Ordering::SeqCst);
    let pruned = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        tool(&pruned, "audit_status")?
            .get("catalogState")
            .and_then(Value::as_str),
        Some("removed")
    );

    // Oversized upstream response → 502, never a raw 500.
    let (huge_id, _) = f
        .create_server("Huge", &format!("{base}/mcp-huge"), "tenant_service")
        .await?;
    f.expect(
        Method::POST,
        &format!("/v1/mcp/servers/{huge_id}/test"),
        &f.owner,
        None,
        StatusCode::BAD_GATEWAY,
    )
    .await?;
    Ok(())
}

// -----------------------------------------------------------------------------
// 2. Sealed credentials: write-only, exact header, no cross-member leakage
// -----------------------------------------------------------------------------

#[tokio::test]
async fn sealed_credentials_are_write_only_and_never_cross_members() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mock().await?;
    let (server_id, _) = f.create_server("Personal", &base, "personal").await?;
    let synced = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let ping_id = tool_id(&synced, "ping_status")?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}/tools/{ping_id}"),
        &f.owner,
        Some(json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" })),
        StatusCode::OK,
    )
    .await?;

    let canary = format!("sk-canary-{}", Uuid::now_v7());
    let stored = f
        .expect(
            Method::PUT,
            &format!("/v1/mcp/servers/{server_id}/connection"),
            &f.owner,
            Some(json!({ "authKind": "bearer", "bearerToken": canary })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        stored.get("configured").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(stored.get("headerNames"), Some(&json!(["authorization"])));

    // The database holds ciphertext only — the raw canary must never appear.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner_id)).await?;
    let envelope: String = sqlx::query_scalar(
        "SELECT credential_envelope::text FROM mcp_connections \
         WHERE server_id = $1 AND user_id = $2",
    )
    .bind(server_id)
    .bind(f.owner_id.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(
        !envelope.contains(&canary),
        "credential leaked in clear: {envelope}"
    );

    // Reading the connection metadata never returns the secret either.
    let (_, connection_body) = f
        .request(
            Method::GET,
            &format!("/v1/mcp/servers/{server_id}/connection"),
            &f.owner,
            None,
        )
        .await?;
    assert!(!connection_body.contains(&canary), "{connection_body}");

    // Sync sends the negotiated header verbatim.
    if let Ok(mut guard) = mock.auth_seen.lock() {
        guard.clear();
    }
    f.expect(
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/sync"),
        &f.owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let seen = mock
        .auth_seen
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    assert!(
        seen.iter()
            .any(|value| value.as_deref() == Some(format!("Bearer {canary}").as_str())),
        "expected sealed bearer on sync: {seen:?}"
    );

    // Share with the standard member so they can call the tool themselves.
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

    if let Ok(mut guard) = mock.auth_seen.lock() {
        guard.clear();
    }
    let member_call = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/tools/{ping_id}/preview"),
            &f.member,
            Some(json!({ "args": { "input": "member" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        member_call.pointer("/output/ok").and_then(Value::as_bool),
        Some(true),
        "{member_call}"
    );
    let seen = mock
        .auth_seen
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    assert!(
        seen.iter().all(|value| value
            .as_deref()
            .is_none_or(|header| !header.contains(&canary))),
        "member must never receive the owner's token: {seen:?}"
    );

    // Forbidden transport headers are rejected before anything is stored.
    for header_name in ["Host", "Cookie", "X-Forwarded-For"] {
        f.expect(
            Method::PUT,
            &format!("/v1/mcp/servers/{server_id}/connection"),
            &f.owner,
            Some(json!({
                "authKind": "custom_headers",
                "customHeaders": [{ "name": header_name, "value": "evil" }]
            })),
            StatusCode::BAD_REQUEST,
        )
        .await?;
    }

    // Fail-closed drift applies to `personal` mode too.
    mock.drift.store(true, Ordering::SeqCst);
    let drifted = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let lookup_id = tool_id(&drifted, "lookup_ticket")?;
    let blocked = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}/preview"),
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-9" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        blocked.to_string().contains("mcp_schema_drift_detected"),
        "personal mode must fail closed on drift: {blocked}"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 3. Durable invocations: consent, idempotency, conflicts, actor isolation
// -----------------------------------------------------------------------------

#[tokio::test]
async fn durable_invocations_consent_conflicts_and_actor_isolation() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mock().await?;
    let (server_id, _) = f.create_server("Durable", &base, "tenant_service").await?;
    let synced = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let lookup_id = tool_id(&synced, "lookup_ticket")?;
    let preview_path = format!("/v1/mcp/servers/{server_id}/tools/{lookup_id}/preview");

    let first = f
        .expect(
            Method::POST,
            &preview_path,
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-1" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    let invocation_id: Uuid = serde_json::from_value(
        first
            .pointer("/output/approvalRequest/invocationId")
            .ok_or_else(|| format!("missing invocationId: {first}"))?
            .clone(),
    )?;

    let pending = f
        .expect(
            Method::GET,
            "/v1/mcp/requests?state=pending",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let row = pending
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter()
                .find(|item| item.get("id") == Some(&json!(invocation_id)))
        })
        .ok_or_else(|| format!("pending invocation missing: {pending}"))?;
    assert_eq!(row.get("decision").and_then(Value::as_str), Some("pending"));
    assert_eq!(
        row.get("executionState").and_then(Value::as_str),
        Some("awaiting_decision")
    );
    assert_eq!(
        row.get("serverName").and_then(Value::as_str),
        Some("Durable")
    );
    assert_eq!(
        row.get("originKind").and_then(Value::as_str),
        Some("playground")
    );

    let fetched = f
        .expect(
            Method::GET,
            &format!("/v1/mcp/requests/{invocation_id}"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(fetched.get("id"), Some(&json!(invocation_id)));

    let decided = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/requests/{invocation_id}/decision"),
            &f.owner,
            Some(json!({ "decision": "approved" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        decided.get("decision").and_then(Value::as_str),
        Some("approved")
    );
    assert_eq!(
        decided.get("executionState").and_then(Value::as_str),
        Some("ready")
    );

    // Same decision replays idempotently; a conflicting decision is a 409.
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/decision"),
        &f.owner,
        Some(json!({ "decision": "approved" })),
        StatusCode::OK,
    )
    .await?;
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/decision"),
        &f.owner,
        Some(json!({ "decision": "denied" })),
        StatusCode::CONFLICT,
    )
    .await?;

    // A stale `expectedRevision` must be rejected before touching state.
    let second = f
        .expect(
            Method::POST,
            &preview_path,
            &f.owner,
            Some(json!({ "args": { "ticket_id": "T-2" }, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    let second_id: Uuid = serde_json::from_value(
        second
            .pointer("/output/approvalRequest/invocationId")
            .ok_or("missing second invocationId")?
            .clone(),
    )?;
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{second_id}/decision"),
        &f.owner,
        Some(json!({ "decision": "approved", "expectedRevision": 999 })),
        StatusCode::CONFLICT,
    )
    .await?;

    // Peers cannot read or decide another actor's invocation (RLS actor isolation).
    f.expect(
        Method::GET,
        &format!("/v1/mcp/requests/{invocation_id}"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/decision"),
        &f.peer,
        Some(json!({ "decision": "approved" })),
        StatusCode::NOT_FOUND,
    )
    .await?;

    // The approved consent authorizes exactly that call, executed directly from the request id
    // with the sealed arguments — no second model turn and no re-sent arguments.
    let executed = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/requests/{invocation_id}/execute"),
            &f.owner,
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        executed.get("executionState").and_then(Value::as_str),
        Some("completed"),
        "{executed}"
    );
    assert_eq!(
        executed.pointer("/output/ok").and_then(Value::as_bool),
        Some(true),
        "{executed}"
    );
    // A spent consent can never be executed twice.
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/execute"),
        &f.owner,
        Some(json!({})),
        StatusCode::CONFLICT,
    )
    .await?;
    Ok(())
}

// -----------------------------------------------------------------------------
// 4. RBAC sharing for standard members, Tool Playground pins, admin governance
// -----------------------------------------------------------------------------

#[tokio::test]
async fn rbac_sharing_tool_playground_and_admin_mcp_policy() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mock().await?;
    let (server_id, _) = f.create_server("Shared", &base, "tenant_service").await?;
    let synced = f
        .expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let ping_id = tool_id(&synced, "ping_status")?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}/tools/{ping_id}"),
        &f.owner,
        Some(json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" })),
        StatusCode::OK,
    )
    .await?;

    // A standard member with no `role_assignments` sees nothing until the server is shared.
    let before = f
        .expect(
            Method::GET,
            "/v1/mcp/servers",
            &f.member,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(before.get("data"), Some(&json!([])), "{before}");

    let share_directory = f
        .expect(
            Method::GET,
            &format!("/v1/mcp/servers/{server_id}/share-directory"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(
        share_directory
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|data| data.iter().any(|entry| {
                entry.get("id") == Some(&json!(f.member_id.as_uuid()))
                    && entry.get("kind").and_then(Value::as_str) == Some("user")
            })),
        "{share_directory}"
    );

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

    let after = f
        .expect(
            Method::GET,
            "/v1/mcp/servers",
            &f.member,
            None,
            StatusCode::OK,
        )
        .await?;
    let shared = after
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter()
                .find(|item| item.get("id") == Some(&json!(server_id)))
        })
        .ok_or_else(|| format!("shared server not visible to member: {after}"))?;
    assert_eq!(
        shared.get("ownedByMe").and_then(Value::as_bool),
        Some(false)
    );

    // Playground merges server-pinned params and rejects override attempts.
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}/tools/{ping_id}"),
        &f.owner,
        Some(json!({ "pinnedParams": { "input": "fixed" } })),
        StatusCode::OK,
    )
    .await?;
    let preview_path = format!("/v1/mcp/servers/{server_id}/tools/{ping_id}/preview");
    let rejected = f
        .expect(
            Method::POST,
            &preview_path,
            &f.member,
            Some(json!({ "args": { "input": "override" } })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        rejected.get("valid").and_then(Value::as_bool),
        Some(false),
        "{rejected}"
    );
    assert!(
        rejected
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| error.contains("pinned parameter")),
        "{rejected}"
    );

    let valid = f
        .expect(
            Method::POST,
            &preview_path,
            &f.member,
            Some(json!({ "args": {} })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(valid.get("valid").and_then(Value::as_bool), Some(true));
    assert_eq!(
        valid.pointer("/preparedArgs/input").and_then(Value::as_str),
        Some("fixed"),
        "{valid}"
    );

    let executed = f
        .expect(
            Method::POST,
            &preview_path,
            &f.member,
            Some(json!({ "args": {}, "execute": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        executed.pointer("/output/ok").and_then(Value::as_bool),
        Some(true),
        "{executed}"
    );

    // Admin governance: reads are member-safe, writes are admin-only.
    let member_policy = f
        .expect(
            Method::GET,
            "/v1/mcp/policy",
            &f.member,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        member_policy
            .get("canManagePolicy")
            .and_then(Value::as_bool),
        Some(false)
    );
    f.expect(
        Method::PATCH,
        "/v1/admin/mcp-policy",
        &f.member,
        Some(json!({ "allowPersonalServers": false })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::GET,
        "/v1/admin/mcp-policy",
        &f.member,
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::PATCH,
        "/v1/admin/mcp-policy",
        &f.owner,
        Some(json!({ "allowPersonalServers": false })),
        StatusCode::OK,
    )
    .await?;
    // Personal servers are now refused by policy.
    f.expect(
        Method::POST,
        "/v1/mcp/servers",
        &f.owner,
        Some(json!({
            "name": "Personal blocked",
            "endpointUrl": "https://tools.example.test/mcp",
            "credentialMode": "personal"
        })),
        StatusCode::BAD_REQUEST,
    )
    .await?;

    f.expect(
        Method::PATCH,
        "/v1/admin/mcp-policy",
        &f.owner,
        Some(json!({ "allowedOrigins": ["https://allowed.example"] })),
        StatusCode::OK,
    )
    .await?;
    // A non-allowlisted origin is refused.
    f.expect(
        Method::POST,
        "/v1/mcp/servers",
        &f.owner,
        Some(json!({
            "name": "Disallowed origin",
            "endpointUrl": "https://tools.example.test/mcp",
            "credentialMode": "tenant_service"
        })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    // An allowlisted origin is accepted.
    f.expect(
        Method::POST,
        "/v1/mcp/servers",
        &f.owner,
        Some(json!({
            "name": "Allowed origin",
            "endpointUrl": "https://allowed.example/mcp",
            "credentialMode": "tenant_service"
        })),
        StatusCode::CREATED,
    )
    .await?;

    // Revoking the owner grant is rejected; revoking the member grant succeeds.
    f.expect(
        Method::DELETE,
        &format!(
            "/v1/mcp/servers/{server_id}/grants/{}",
            f.owner_id.as_uuid()
        ),
        &f.owner,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await?;
    f.expect(
        Method::DELETE,
        &format!(
            "/v1/mcp/servers/{server_id}/grants/{}",
            f.member_id.as_uuid()
        ),
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    let revoked = f
        .expect(
            Method::GET,
            &format!("/v1/mcp/servers/{server_id}/grants"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(
        !revoked
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|data| data
                .iter()
                .any(|entry| entry.get("principalId") == Some(&json!(f.member_id.as_uuid())))),
        "{revoked}"
    );
    Ok(())
}
