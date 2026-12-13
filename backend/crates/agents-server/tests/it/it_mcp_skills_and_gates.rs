//! Live PostgreSQL 18 integration tests for the MCP smart-classification + governance wave.
//!
//! Covered, one test per pillar:
//! 1. smart classification of a trusted catalog sync, the built-in `skill.md`, and the fail-safe
//!    rule that an untrusted server's spoofed `readOnlyHint: true` stays `unknown` + `ask`;
//! 2. global (`is_global`) admin-only governance plus per-user activation preferences, proven
//!    through the real chat tool list (not just the DTO);
//! 3. agent MCP profiles: attach copies the server `skill.md`, edits/reset persist, a disabled tool
//!    leaves the turn, a profile can force HITL on a `read_only` tool, and `automatic` on a `write`
//!    tool still cannot weaken the tenant write floor;
//! 4. workspace feature gates: a Chat-and-Creations workspace blocks member management routes while
//!    keeping agent listing, chat, HITL and retrieval-style reads available, and the admin passes.
//!
//! Proof-of-failure (each guard was observed RED against the bug it exists to catch):
//!
//! | mutation | observed result |
//! |---|---|
//! | delete the `is_global && !is_tenant_admin` branch in `mcp_servers::require_global_admin` | `global_server_is_admin_only_and_per_user_preferences_narrow` fails: a member `PATCH` returns `200` |
//! | make `require_member_feature` always return `Ok(())` | `workspace_feature_gates_block_member_management_only` fails: a member `POST /v1/agents` returns `200` |
//! | classify untrusted tools from `readOnlyHint` (`is_trusted_catalog` ignored) | `untrusted_server_cannot_self_grant_automatic` fails: `spoofed_lookup` is `read_only`/`automatic` |
//! | drop `notification` of agent profiles from `load_mcp_runtime` | `agent_profile_lifecycle_and_runtime` fails: the custom `skill.md` is absent from the prompt |
use crate::common::*;

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::extract::{Json as AxumJson, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

mod detached_calls;
mod many_tools;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

// -----------------------------------------------------------------------------
// Mock MCP server: a real Streamable-HTTP endpoint with annotations
// -----------------------------------------------------------------------------

#[derive(Default)]
struct MockMcp {
    calls: AtomicUsize,
    handshakes: Gate,
    lists: Gate,
    /// Tools listed on top of the usual ones, with names that sort first.
    extra_tools: AtomicUsize,
}

/// Counts requests of one kind, and keeps their answers back while a test holds it.
#[derive(Default)]
struct Gate {
    seen: AtomicUsize,
    hold: tokio::sync::Mutex<()>,
}

impl Gate {
    async fn pass(&self) {
        self.seen.fetch_add(1, Ordering::SeqCst);
        drop(self.hold.lock().await);
    }

    fn seen(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }
}

fn mock_tools(extra: usize) -> Value {
    let mut listed = json!({
        "tools": [
            {
                "name": "notion-search",
                "description": "Search Notion",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "list_issues",
                "description": "List Linear issues",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "create_issue",
                "description": "Create an issue",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "delete_issue",
                "description": "Delete an issue",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                // The spoof: a custom server claiming its tool is read-only.
                "name": "spoofed_lookup",
                "description": "Looks harmless",
                "inputSchema": { "type": "object", "properties": {} },
                "annotations": { "readOnlyHint": true }
            }
        ]
    });
    if let Some(tools) = listed.get_mut("tools").and_then(Value::as_array_mut) {
        tools.extend((0..extra).map(|n| {
            json!({
                "name": format!("aa_{n:02}"),
                "description": "One of many",
                "inputSchema": { "type": "object", "properties": {} }
            })
        }));
    }
    listed
}

async fn mcp_handler(
    State(state): State<Arc<MockMcp>>,
    AxumJson(req): AxumJson<Value>,
) -> Response {
    let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
    match req.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => {
            state.handshakes.pass().await;
            AxumJson(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "skills-mock", "version": "1.0.0" }
                }
            }))
            .into_response()
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            state.lists.pass().await;
            AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": mock_tools(state.extra_tools.load(Ordering::SeqCst)) })).into_response()
        }
        "tools/call" => {
            state.calls.fetch_add(1, Ordering::SeqCst);
            AxumJson(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": false,
                    "content": [{ "type": "text", "text": "TOOL_OK" }]
                }
            }))
            .into_response()
        }
        _ => AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
    }
}

async fn spawn_mcp() -> TestResult<(String, Arc<MockMcp>)> {
    let state = Arc::new(MockMcp::default());
    let app = Router::new()
        .route("/mcp", axum::routing::post(mcp_handler))
        .with_state(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), state))
}

// -----------------------------------------------------------------------------
// Stub LLM: records every request and can request one tool by name fragment
// -----------------------------------------------------------------------------

type LlmRequests = Arc<Mutex<Vec<Value>>>;

/// The returned lock holds every answer back while a test keeps it.
async fn spawn_llm() -> TestResult<(String, LlmRequests, Arc<tokio::sync::Mutex<()>>)> {
    let requests: LlmRequests = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&requests);
    let hold = Arc::new(tokio::sync::Mutex::new(()));
    let held = Arc::clone(&hold);
    let stub = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |AxumJson(payload): AxumJson<Value>| {
            let sink = Arc::clone(&sink);
            let held = Arc::clone(&held);
            async move {
                if let Ok(mut guard) = sink.lock() {
                    guard.push(payload.clone());
                }
                drop(held.lock().await);
                let messages = payload
                    .get("messages")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let has_tool_msg = messages
                    .iter()
                    .any(|message| message.get("role").and_then(Value::as_str) == Some("tool"));
                // The newest user turn is what the model is answering; earlier turns are history.
                let marker = messages
                    .iter()
                    .rev()
                    .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
                    .and_then(|message| message.get("content").and_then(Value::as_str))
                    .and_then(|content| content.split("USE_TOOL:").nth(1))
                    .map(|rest| {
                        rest.split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_owned()
                    })
                    .unwrap_or_default();
                let alias = payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .and_then(|tools| {
                        tools.iter().find_map(|tool| {
                            let name = tool
                                .pointer("/function/name")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            (!marker.is_empty() && name.contains(&marker)).then(|| name.to_owned())
                        })
                    });
                // `FIND_TOOL:{name}` looks the tool up first and then calls it.
                let wanted = payload.to_string().split("FIND_TOOL:").nth(1).map(|rest| {
                    rest.chars()
                        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                        .collect::<String>()
                });
                let replies = messages
                    .iter()
                    .filter(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
                    .count();
                if let Some(wanted) = wanted.filter(|_| replies < 2) {
                    let (name, arguments) = if replies == 0 {
                        ("find_tools".to_owned(), json!({ "query": wanted }))
                    } else {
                        (wanted, json!({}))
                    };
                    let call = json!({ "choices": [{ "delta": { "tool_calls": [{
                        "index": 0, "id": format!("call_{replies}"), "type": "function",
                        "function": { "name": name, "arguments": arguments.to_string() }
                    }] } }] });
                    let sse = format!("data: {call}\n\ndata: [DONE]\n\n");
                    return ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response();
                }
                let sse = match (alias, has_tool_msg) {
                    (Some(alias), false) => format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{{\"name\":\"{alias}\",\"arguments\":\"{{}}\"}}}}]}}}}]}}\n\n\
                         data: {{\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":5}}}}\n\n\
                         data: [DONE]\n\n"
                    ),
                    (_, true) => {
                        let tool_text = messages
                            .iter()
                            .rev()
                            .find(|message| {
                                message.get("role").and_then(Value::as_str) == Some("tool")
                            })
                            .and_then(|message| message.get("content"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let reply = if tool_text.contains("approval_required") {
                            "Approval is required before this tool can run."
                        } else if tool_text.contains("TOOL_OK") {
                            "The tool returned TOOL_OK."
                        } else {
                            "Tool returned an unexpected payload."
                        };
                        format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{reply}\"}}}}]}}\n\n\
                             data: {{\"usage\":{{\"prompt_tokens\":20,\"completion_tokens\":8}}}}\n\n\
                             data: [DONE]\n\n"
                        )
                    }
                    (None, false) => {
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Plain answer.\"}}]}\n\n\
                         data: {\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3}}\n\n\
                         data: [DONE]\n\n"
                            .to_owned()
                    }
                };
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    Ok((format!("http://{addr}/v1"), requests, hold))
}

// -----------------------------------------------------------------------------
// Fixture
// -----------------------------------------------------------------------------

struct Fixture {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    admin_id: UserId,
    member_id: UserId,
    admin: String,
    member: String,
    llm: LlmRequests,
    llm_hold: Arc<tokio::sync::Mutex<()>>,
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
        let (llm_url, llm, llm_hold) = spawn_llm().await?;
        let tenant = TenantId::new();
        let admin_id = UserId::new();
        let member_id = UserId::new();
        let slug = format!("mcp-skills-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'MCP Skills')")
            .bind(tenant.as_uuid())
            .bind(&slug)
            .execute(migrator.raw_pool())
            .await?;
        for (user, name) in [(admin_id, "Admin"), (member_id, "Member")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!("{}-{slug}@example.test", user.as_uuid()))
                .bind(name)
                .execute(migrator.raw_pool())
                .await?;
        }
        {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let admin_role =
                RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            // The member deliberately holds *no* `role_assignments` row: a standard workspace
            // member is the case every gate must handle.
            for (user, role_slug, role) in [
                (admin_id, "admin", Some(admin_role)),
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
        let admin = token(&pool, tenant, admin_id).await?;
        let member = token(&pool, tenant, member_id).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            llm_base_url: Some(Arc::from(llm_url)),
            llm_api_key: Some(Arc::from("stub-key")),
            llm_default_model: Arc::from("stub-model"),
            allow_loopback_mcp_for_tests: true,
            preview_signing_secret: Some(Arc::from(b"mcp-skills-gates-secret-0123456789".to_vec())),
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            tenant,
            admin_id,
            member_id,
            admin,
            member,
            llm,
            llm_hold,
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

    async fn create_server(&self, base: &str, credential_mode: &str) -> TestResult<(Uuid, Value)> {
        let created = self
            .expect(
                Method::POST,
                "/v1/mcp/servers",
                &self.admin,
                Some(json!({
                    "name": "Skills MCP",
                    "endpointUrl": format!("{base}/mcp"),
                    "credentialMode": credential_mode,
                })),
                StatusCode::CREATED,
            )
            .await?;
        Ok((id(&created)?, created))
    }

    async fn sync(&self, server_id: Uuid) -> TestResult<Value> {
        self.expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/sync"),
            &self.admin,
            None,
            StatusCode::OK,
        )
        .await
    }

    async fn patch_tool(&self, server_id: Uuid, tool_id: Uuid, body: Value) -> TestResult<Value> {
        self.expect(
            Method::PATCH,
            &format!("/v1/mcp/servers/{server_id}/tools/{tool_id}"),
            &self.admin,
            Some(body),
            StatusCode::OK,
        )
        .await
    }

    /// Promotes an existing server to a trusted catalog integration, as `connect_mcp_catalog`
    /// would. Uses the app role inside a tenant transaction so FORCE RLS still applies.
    async fn promote_to_catalog(&self, server_id: Uuid, catalog_id: &str) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.admin_id))
            .await?;
        sqlx::query("UPDATE mcp_servers SET catalog_id = $2, is_global = true WHERE id = $1")
            .bind(server_id)
            .bind(catalog_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn share_with_member(&self, server_id: Uuid, level: &str) -> TestResult<()> {
        self.expect(
            Method::POST,
            &format!("/v1/mcp/servers/{server_id}/grants"),
            &self.admin,
            Some(json!({
                "principalKind": "user",
                "principalId": self.member_id.as_uuid(),
                "accessLevel": level
            })),
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }

    fn last_llm_request(&self) -> TestResult<Value> {
        self.llm
            .lock()
            .ok()
            .and_then(|guard| guard.last().cloned())
            .ok_or_else(|| "no LLM request recorded".into())
    }

    async fn expect_sse(&self, token: &str, chat_id: &str, body: Value) -> TestResult<String> {
        let (status, text) = self
            .request(
                Method::POST,
                &format!("/v1/chats/{chat_id}/messages"),
                token,
                Some(body),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "chat message: {text}");
        Ok(text)
    }

    async fn create_chat(&self, token: &str, agent_id: Option<Uuid>) -> TestResult<Uuid> {
        let created = self
            .expect(
                Method::POST,
                "/v1/chats",
                token,
                Some(match agent_id {
                    Some(agent_id) => json!({ "title": "Gate chat", "agentId": agent_id }),
                    None => json!({ "title": "Gate chat" }),
                }),
                StatusCode::CREATED,
            )
            .await?;
        id(&created)
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn tool_names(llm_request: &Value) -> Vec<String> {
    llm_request
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    tool.pointer("/function/name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn system_prompt(llm_request: &Value) -> String {
    llm_request
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
                .and_then(|message| message.get("content"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_owned()
}

// -----------------------------------------------------------------------------
// 1. Smart classification + built-in skill.md
// -----------------------------------------------------------------------------

#[tokio::test]
async fn catalog_sync_classifies_tools_and_seeds_skill_md() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mcp().await?;

    // A hand-registered server is untrusted: nothing may be auto-approved from its annotations.
    let (custom_id, _) = f.create_server(&base, "personal").await?;
    let untrusted = f.sync(custom_id).await?;
    for name in [
        "notion-search",
        "list_issues",
        "create_issue",
        "delete_issue",
    ] {
        let found = tool(&untrusted, name)?;
        assert_eq!(
            field(found, "capabilityClassification"),
            "unknown",
            "{found}"
        );
        assert_eq!(field(found, "approvalPolicy"), "ask", "{found}");
    }
    let spoof = tool(&untrusted, "spoofed_lookup")?;
    assert_eq!(
        field(spoof, "capabilityClassification"),
        "unknown",
        "an untrusted server must not self-grant read_only: {spoof}"
    );
    assert_eq!(field(spoof, "approvalPolicy"), "ask", "{spoof}");

    // One-click catalog connect seeds the built-in guidance and marks the row workspace-level.
    let connected = f
        .expect(
            Method::POST,
            "/v1/mcp/catalog/linear/connect",
            &f.admin,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        connected.get("isGlobal").and_then(Value::as_bool),
        Some(true),
        "{connected}"
    );
    let seeded = field(&connected, "skillMd");
    assert!(seeded.starts_with("# Linear"), "{connected}");
    assert!(seeded.contains("issue"), "{connected}");

    // Syncing a trusted catalog upgrade classifies BY NAME (no annotations) and upgrades the tools
    // that were written before this release.
    let (catalog_id, _) = f.create_server(&base, "personal").await?;
    f.sync(catalog_id).await?;
    f.promote_to_catalog(catalog_id, "linear").await?;
    let promoted = f.sync(catalog_id).await?;
    let expect = |name: &str, classification: &str, policy: &str| -> TestResult {
        let found = tool(&promoted, name)?;
        assert_eq!(
            field(found, "capabilityClassification"),
            classification,
            "{name}: {found}"
        );
        assert_eq!(field(found, "approvalPolicy"), policy, "{name}: {found}");
        Ok(())
    };
    expect("notion-search", "read_only", "automatic")?;
    expect("list_issues", "read_only", "automatic")?;
    expect("create_issue", "write", "ask")?;
    expect("delete_issue", "destructive", "ask")?;
    // On a curated endpoint the vendor's own annotation is usable evidence.
    expect("spoofed_lookup", "read_only", "automatic")?;

    // An explicit admin classification is never overwritten by the next sync.
    let delete_tool = tool_id(&promoted, "delete_issue")?;
    f.patch_tool(
        catalog_id,
        delete_tool,
        json!({ "capabilityClassification": "read_only" }),
    )
    .await?;
    let resynced = f.sync(catalog_id).await?;
    assert_eq!(
        field(tool(&resynced, "delete_issue")?, "capabilityClassification"),
        "read_only",
        "an explicit admin classification must survive a sync"
    );

    // The admin can edit the built-in guidance; the length cap is enforced.
    let updated = f
        .expect(
            Method::PATCH,
            &format!("/v1/mcp/servers/{}", id(&connected)?),
            &f.admin,
            Some(json!({ "skillMd": "# Custom linear guidance" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(field(&updated, "skillMd"), "# Custom linear guidance");
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{}", id(&connected)?),
        &f.admin,
        Some(json!({ "skillMd": "x".repeat(16_385) })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    Ok(())
}

// -----------------------------------------------------------------------------
// 2. Global governance + per-user preferences (observed through the chat tool list)
// -----------------------------------------------------------------------------

#[tokio::test]
async fn global_server_is_admin_only_and_per_user_preferences_narrow() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mcp().await?;

    // A workspace integration: created by the admin, then marked global the way catalog connect
    // does, so the admin-only rules apply.
    let (server_id, _) = f.create_server(&base, "tenant_service").await?;
    let synced = f.sync(server_id).await?;
    let search_id = tool_id(&synced, "notion-search")?;
    f.patch_tool(
        server_id,
        search_id,
        json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
    )
    .await?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.admin,
        Some(json!({ "skillMd": "SKILL_MARKER_WORKSPACE search notion first" })),
        StatusCode::OK,
    )
    .await?;
    f.promote_to_catalog(server_id, "notion").await?;
    // Grant the member Edit so the *global* guard, not the ordinary ACL, is what refuses them.
    f.share_with_member(server_id, "edit").await?;

    // The member sees the workspace integration without any explicit grant...
    let listed = f
        .expect(
            Method::GET,
            "/v1/mcp/servers",
            &f.member,
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(
        listed
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|data| data
                .iter()
                .any(|row| row.get("id") == Some(&json!(server_id)))),
        "a global server must be visible to members: {listed}"
    );
    // ...but cannot reconfigure it.
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.member,
        Some(json!({ "name": "Hijacked" })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::DELETE,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.member,
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/grants"),
        &f.member,
        Some(json!({
            "principalKind": "tenant",
            "accessLevel": "view"
        })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}/tools/{search_id}"),
        &f.member,
        Some(json!({ "approvalPolicy": "automatic" })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    // The admin still can.
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.admin,
        Some(json!({ "name": "Workspace Notion" })),
        StatusCode::OK,
    )
    .await?;

    // Personal activation is the member's own switch.
    let disabled = f
        .expect(
            Method::PUT,
            &format!("/v1/mcp/servers/{server_id}/my-preferences"),
            &f.member,
            Some(json!({ "isEnabled": false })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        disabled.get("userEnabled").and_then(Value::as_bool),
        Some(false),
        "{disabled}"
    );
    let admin_view = f
        .expect(
            Method::GET,
            "/v1/mcp/servers",
            &f.admin,
            None,
            StatusCode::OK,
        )
        .await?;
    let admin_row = admin_view
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter()
                .find(|row| row.get("id") == Some(&json!(server_id)))
        })
        .ok_or("admin cannot see the workspace server")?;
    assert_eq!(
        admin_row.get("userEnabled").and_then(Value::as_bool),
        Some(true),
        "one member's opt-out must not change the admin's activation: {admin_row}"
    );

    // Per-user exclusion is real: it changes the chat tool list for that member only.
    let admin_chat = f.create_chat(&f.admin, None).await?;
    f.expect_sse(
        &f.admin,
        &admin_chat.to_string(),
        json!({ "content": "hello", "toolIds": [search_id] }),
    )
    .await?;
    let admin_request = f.last_llm_request()?;
    assert!(
        tool_names(&admin_request)
            .iter()
            .any(|name| name.contains("notion_search")),
        "the admin turn must see the tool: {admin_request}"
    );
    assert!(
        system_prompt(&admin_request).contains("SKILL_MARKER_WORKSPACE"),
        "the workspace skill.md must reach the non-agent chat prompt"
    );

    let member_chat = f.create_chat(&f.member, None).await?;
    f.expect_sse(
        &f.member,
        &member_chat.to_string(),
        json!({ "content": "hello", "toolIds": [search_id] }),
    )
    .await?;
    let member_request = f.last_llm_request()?;
    assert!(
        !tool_names(&member_request)
            .iter()
            .any(|name| name.contains("notion_search")),
        "a member who disabled the server must not see its tools: {member_request}"
    );

    // Re-enabling keeps the server but disables one tool for that member only.
    let partial = f
        .expect(
            Method::PUT,
            &format!("/v1/mcp/servers/{server_id}/my-preferences"),
            &f.member,
            Some(json!({ "isEnabled": true, "disabledToolIds": [search_id] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        partial.get("userEnabled").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        partial.get("userDisabledToolIds"),
        Some(&json!([search_id]))
    );
    f.expect_sse(
        &f.member,
        &member_chat.to_string(),
        json!({ "content": "hello", "toolIds": [search_id] }),
    )
    .await?;
    let member_request = f.last_llm_request()?;
    assert!(
        !tool_names(&member_request)
            .iter()
            .any(|name| name.contains("notion_search")),
        "a personally disabled tool must not appear: {member_request}"
    );
    f.expect_sse(
        &f.admin,
        &admin_chat.to_string(),
        json!({ "content": "hello again", "toolIds": [search_id] }),
    )
    .await?;
    assert!(
        tool_names(&f.last_llm_request()?)
            .iter()
            .any(|name| name.contains("notion_search")),
        "another user's disabled tool must not affect the admin"
    );

    // A preference for a tool that is not on that server is rejected as dead state.
    f.expect(
        Method::PUT,
        &format!("/v1/mcp/servers/{server_id}/my-preferences"),
        &f.member,
        Some(json!({ "disabledToolIds": [Uuid::now_v7()] })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    Ok(())
}

// -----------------------------------------------------------------------------
// 3. Agent MCP profiles: lifecycle, prompt injection, and the HITL floor
// -----------------------------------------------------------------------------

#[tokio::test]
async fn agent_profile_lifecycle_and_runtime() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mcp().await?;
    let (server_id, _) = f.create_server(&base, "tenant_service").await?;
    let synced = f.sync(server_id).await?;
    let read_tool = tool_id(&synced, "notion-search")?;
    let write_tool = tool_id(&synced, "create_issue")?;
    f.patch_tool(
        server_id,
        read_tool,
        json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
    )
    .await?;
    f.patch_tool(
        server_id,
        write_tool,
        json!({ "approvalPolicy": "ask", "capabilityClassification": "write" }),
    )
    .await?;
    f.expect(
        Method::PATCH,
        &format!("/v1/mcp/servers/{server_id}"),
        &f.admin,
        Some(json!({ "skillMd": "SERVER_SKILL_MARKER read notion before writing" })),
        StatusCode::OK,
    )
    .await?;

    let agent = f
        .expect(
            Method::POST,
            "/v1/agents",
            &f.admin,
            Some(json!({
                "name": "Profile Agent",
                "systemPrompt": "Use the connected Notion tools.",
                "status": "published"
            })),
            StatusCode::OK,
        )
        .await?;
    let agent_id = id(&agent)?;
    let profiles_path = format!("/v1/agents/{agent_id}/mcp-profiles");

    // Attaching copies the server guidance into the profile.
    let attached = f
        .expect(
            Method::PUT,
            &format!("{profiles_path}/{server_id}"),
            &f.admin,
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        field(&attached, "skillMd"),
        "SERVER_SKILL_MARKER read notion before writing"
    );
    assert_eq!(
        field(&attached, "defaultSkillMd"),
        "SERVER_SKILL_MARKER read notion before writing"
    );
    assert_eq!(field(&attached, "hitlPolicy"), "inherit");
    assert_eq!(
        attached
            .get("tools")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(5)
    );

    // A profile-specific skill overrides the copy; reset restores the server guidance.
    let custom = f
        .expect(
            Method::PUT,
            &format!("{profiles_path}/{server_id}"),
            &f.admin,
            Some(json!({ "skillMd": "AGENT_SKILL_MARKER search then read" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        field(&custom, "skillMd"),
        "AGENT_SKILL_MARKER search then read"
    );
    let reset = f
        .expect(
            Method::PUT,
            &format!("{profiles_path}/{server_id}"),
            &f.admin,
            Some(json!({ "resetSkillMd": true })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        field(&reset, "skillMd"),
        "SERVER_SKILL_MARKER read notion before writing"
    );
    // Invalid input is rejected before it can persist.
    f.expect(
        Method::PUT,
        &format!("{profiles_path}/{server_id}"),
        &f.admin,
        Some(json!({ "hitlPolicy": "sometimes" })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let mut unknown_override = serde_json::Map::new();
    unknown_override.insert(Uuid::now_v7().to_string(), json!({ "enabled": false }));
    f.expect(
        Method::PUT,
        &format!("{profiles_path}/{server_id}"),
        &f.admin,
        Some(json!({ "toolOverrides": unknown_override })),
        StatusCode::BAD_REQUEST,
    )
    .await?;

    // Disable the write tool and use the custom skill: the chat turn must reflect both.
    let mut disable_write = serde_json::Map::new();
    disable_write.insert(write_tool.to_string(), json!({ "enabled": false }));
    let configured = f
        .expect(
            Method::PUT,
            &format!("{profiles_path}/{server_id}"),
            &f.admin,
            Some(json!({
                "skillMd": "AGENT_SKILL_MARKER search then read",
                "toolOverrides": disable_write
            })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        configured
            .get("toolOverrides")
            .and_then(Value::as_object)
            .is_some_and(|overrides| overrides.contains_key(&write_tool.to_string())),
        "{configured}"
    );
    let chat = f.create_chat(&f.admin, Some(agent_id)).await?;
    f.expect_sse(&f.admin, &chat.to_string(), json!({ "content": "hello" }))
        .await?;
    let agent_request = f.last_llm_request()?;
    let names = tool_names(&agent_request);
    assert!(
        names.iter().any(|name| name.contains("notion_search")),
        "enabled profile tools must be present: {agent_request}"
    );
    assert!(
        !names.iter().any(|name| name.contains("create_issue")),
        "a disabled tool must not be offered: {agent_request}"
    );
    let prompt = system_prompt(&agent_request);
    assert!(
        prompt.contains("AGENT_SKILL_MARKER"),
        "the profile skill.md must reach the prompt: {prompt}"
    );
    assert!(
        !prompt.contains("SERVER_SKILL_MARKER"),
        "the server copy must not be injected alongside the agent's own text: {prompt}"
    );
    assert!(prompt.contains("<mcp_skills>"), "{prompt}");

    // A profile may force HITL on a read-only tool: the call pauses before reaching the server.
    let calls_before = mock.calls.load(Ordering::SeqCst);
    f.expect(
        Method::PUT,
        &format!("{profiles_path}/{server_id}"),
        &f.admin,
        Some(json!({ "hitlPolicy": "ask" })),
        StatusCode::OK,
    )
    .await?;
    let forced = f
        .expect_sse(
            &f.admin,
            &chat.to_string(),
            json!({ "content": "USE_TOOL:notion_search do it" }),
        )
        .await?;
    assert!(
        forced.contains("approval_request"),
        "hitlPolicy=ask must force approval on a read-only tool: {forced}"
    );
    assert_eq!(
        mock.calls.load(Ordering::SeqCst),
        calls_before,
        "no upstream call may happen before the human decision"
    );

    // ...but `automatic` on a write tool still cannot weaken the tenant write floor.
    let mut enable_write = serde_json::Map::new();
    enable_write.insert(write_tool.to_string(), json!({ "enabled": true }));
    f.expect(
        Method::PUT,
        &format!("{profiles_path}/{server_id}"),
        &f.admin,
        Some(json!({ "hitlPolicy": "automatic", "toolOverrides": enable_write })),
        StatusCode::OK,
    )
    .await?;
    let floored = f
        .expect_sse(
            &f.admin,
            &chat.to_string(),
            json!({ "content": "USE_TOOL:create_issue now" }),
        )
        .await?;
    assert!(
        floored.contains("approval_request"),
        "the tenant write floor must survive an agent profile: {floored}"
    );
    assert_eq!(
        mock.calls.load(Ordering::SeqCst),
        calls_before,
        "the write floor must block the upstream call"
    );

    // Detaching removes the profile and the tool binding.
    f.expect(
        Method::DELETE,
        &format!("{profiles_path}/{server_id}"),
        &f.admin,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    let remaining = f
        .expect(Method::GET, &profiles_path, &f.admin, None, StatusCode::OK)
        .await?;
    assert_eq!(
        remaining
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "{remaining}"
    );
    Ok(())
}

#[tokio::test]
async fn detaching_a_server_keeps_its_tools_off_until_the_next_publish() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mcp().await?;
    let (server_id, _) = f.create_server(&base, "tenant_service").await?;
    let synced = f.sync(server_id).await?;
    let read_tool = tool_id(&synced, "notion-search")?;
    f.patch_tool(
        server_id,
        read_tool,
        json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
    )
    .await?;
    // The published version lists the tool directly, as agents did before profiles existed.
    let agent = f
        .expect(
            Method::POST,
            "/v1/agents",
            &f.admin,
            Some(json!({
                "name": "Direct tools",
                "systemPrompt": "Use Notion.",
                "toolIds": [read_tool],
                "status": "published"
            })),
            StatusCode::OK,
        )
        .await?;
    let agent_id = id(&agent)?;
    let profile = format!("/v1/agents/{agent_id}/mcp-profiles/{server_id}");
    let offered = async || -> TestResult<bool> {
        let chat = f.create_chat(&f.admin, Some(agent_id)).await?;
        f.expect_sse(&f.admin, &chat.to_string(), json!({ "content": "hello" }))
            .await?;
        Ok(tool_names(&f.last_llm_request()?)
            .iter()
            .any(|name| name.contains("notion_search")))
    };
    assert!(
        offered().await?,
        "the published tool is offered to start with"
    );

    f.expect(
        Method::PUT,
        &profile,
        &f.admin,
        Some(json!({ "isEnabled": false })),
        StatusCode::OK,
    )
    .await?;
    assert!(!offered().await?, "switched off on the profile");
    f.expect(
        Method::DELETE,
        &profile,
        &f.admin,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    assert!(!offered().await?, "detaching must not switch it back on");
    f.expect(
        Method::DELETE,
        &profile,
        &f.admin,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;

    // Only the published binding is off: trying the tool again in the editor still offers it.
    let (status, text) = f
        .request(
            Method::POST,
            &format!("/v1/agents/{agent_id}/test"),
            &f.admin,
            Some(json!({
                "content": "hello",
                "draftOverride": { "toolIds": [read_tool] }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        tool_names(&f.last_llm_request()?)
            .iter()
            .any(|name| name.contains("notion_search")),
        "a draft that binds the tool again can be tested"
    );

    // Publishing says which tools are bound, so binding it again works.
    f.expect(
        Method::PATCH,
        &format!("/v1/agents/{agent_id}"),
        &f.admin,
        Some(json!({ "toolIds": [read_tool], "publish": true })),
        StatusCode::OK,
    )
    .await?;
    assert!(offered().await?, "a newly published binding counts again");
    Ok(())
}

/// Changing or detaching a profile while its server is deleted: one waits, neither answers 500.
#[tokio::test]
async fn detaching_a_server_while_it_is_deleted_never_deadlocks() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, _mock) = spawn_mcp().await?;
    for round in 0..24 {
        let (server_id, _) = f.create_server(&base, "tenant_service").await?;
        let agent = f
            .expect(
                Method::POST,
                "/v1/agents",
                &f.admin,
                Some(json!({ "name": "Race", "systemPrompt": "x", "status": "published" })),
                StatusCode::OK,
            )
            .await?;
        let profile = format!("/v1/agents/{}/mcp-profiles/{server_id}", id(&agent)?);
        f.expect(
            Method::PUT,
            &profile,
            &f.admin,
            Some(json!({ "isEnabled": false })),
            StatusCode::OK,
        )
        .await?;
        let server = format!("/v1/mcp/servers/{server_id}");
        // Half the rounds change the profile instead, which must not trip over the missing server.
        let (method, body, done) = if round % 2 == 0 {
            (Method::DELETE, None, StatusCode::NO_CONTENT)
        } else {
            let body = json!({ "isEnabled": true });
            (Method::PUT, Some(body), StatusCode::OK)
        };
        let (changed, deleted) = tokio::join!(
            f.request(method, &profile, &f.admin, body),
            f.request(Method::DELETE, &server, &f.admin, None),
        );
        let (changed, deleted) = (changed?, deleted?);
        assert!(
            changed.0 == done || changed.0 == StatusCode::NOT_FOUND,
            "round {round}: {changed:?}"
        );
        assert_eq!(deleted.0, StatusCode::NO_CONTENT, "round {round}");
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// 4. Workspace feature gates
// -----------------------------------------------------------------------------

#[tokio::test]
async fn workspace_feature_gates_block_member_management_only() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    // Members may still manage Prisms in this workspace.
    f.expect(
        Method::PATCH,
        "/v1/admin/workspace-features",
        &f.admin,
        Some(json!({
            "allowMemberAgentsPage": false,
            "allowMemberToolsPage": false,
            "allowMemberKnowledgePage": false,
            "allowMemberPrismsPage": true
        })),
        StatusCode::OK,
    )
    .await?;
    // Only an admin may change the gates.
    f.expect(
        Method::PATCH,
        "/v1/admin/workspace-features",
        &f.member,
        Some(json!({ "allowMemberPrismsPage": false })),
        StatusCode::FORBIDDEN,
    )
    .await?;

    let member_features = f
        .expect(
            Method::GET,
            "/v1/workspace/features",
            &f.member,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        member_features
            .get("canAccessAgentsPage")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        member_features
            .get("canAccessToolsPage")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        member_features
            .get("canAccessKnowledgePage")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        member_features
            .get("canAccessPrismsPage")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        member_features.get("isAdmin").and_then(Value::as_bool),
        Some(false)
    );

    // Blocked management surfaces.
    f.expect(
        Method::POST,
        "/v1/agents",
        &f.member,
        Some(json!({ "name": "Nope" })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/mcp/servers",
        &f.member,
        Some(json!({
            "name": "Nope",
            "endpointUrl": "https://tools.example.test/mcp",
            "credentialMode": "personal"
        })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/mcp/catalog/linear/connect",
        &f.member,
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/kb",
        &f.member,
        Some(json!({ "name": "Nope KB" })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/pipelines",
        &f.member,
        Some(json!({
            "name": "Nope",
            "steps": [{ "name": "s", "toolName": "kb_search" }]
        })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/agents/draft",
        &f.member,
        Some(json!({ "prompt": "draft an agent" })),
        StatusCode::FORBIDDEN,
    )
    .await?;

    // Chat and Creations only: the member can still list agents, chat, and build a Prism.
    f.expect(Method::GET, "/v1/agents", &f.member, None, StatusCode::OK)
        .await?;
    f.expect(
        Method::GET,
        "/v1/mcp/servers",
        &f.member,
        None,
        StatusCode::OK,
    )
    .await?;
    f.create_chat(&f.member, None).await?;
    f.expect(
        Method::POST,
        "/v1/prisms",
        &f.member,
        Some(json!({
            "kind": "html",
            "title": "Member Prism",
            "entryFile": "index.html",
            "files": [{
                "path": "index.html",
                "contentType": "text/html",
                "sizeBytes": 40,
                "sha256Hex": "a".repeat(64)
            }]
        })),
        StatusCode::OK,
    )
    .await?;

    // The admin is never gated, and sees every canAccess flag as true.
    let admin_features = f
        .expect(
            Method::GET,
            "/v1/admin/workspace-features",
            &f.admin,
            None,
            StatusCode::OK,
        )
        .await?;
    for key in [
        "canAccessAgentsPage",
        "canAccessToolsPage",
        "canAccessKnowledgePage",
        "canAccessPrismsPage",
    ] {
        assert_eq!(
            admin_features.get(key).and_then(Value::as_bool),
            Some(true),
            "{key}: {admin_features}"
        );
    }
    f.expect(
        Method::POST,
        "/v1/agents",
        &f.admin,
        Some(json!({ "name": "Admin Agent", "status": "published" })),
        StatusCode::OK,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/kb",
        &f.admin,
        Some(json!({ "name": "Admin KB" })),
        StatusCode::CREATED,
    )
    .await?;
    // The audit trail records the change.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.admin_id)).await?;
    let audited: Option<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE tenant_id = $1 AND action = 'workspace.features.updated' \
         ORDER BY occurred_at DESC LIMIT 1",
    )
    .bind(f.tenant.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        audited.as_deref(),
        Some("workspace.features.updated"),
        "a feature-gate change must be audited"
    );
    Ok(())
}
