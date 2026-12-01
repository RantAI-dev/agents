//! Live PostgreSQL 18 contract tests for Agents Phase B + Phase C:
//! - Live Streamable-HTTP MCP server discovery (`POST /v1/mcp/servers/{id}/sync`), schema drift
//!   detection, `pinned_params` enforcement, and single-use human approval flow in chat.
//! - Tenant-scoped Eval Suite (`GET/POST/DELETE /v1/agents/{id}/evals*`, `/evals/run`) and
//!   revision-keyed Publish Gate (`409 Conflict` when evals have not passed for current draft).
//! - Privacy-preserving per-agent/per-version Analytics (`GET /v1/agents/{id}/analytics`) with
//!   `agent_tool_events` telemetry and zero prompt leakage.
//! - Real Pipeline step execution (`kb_search` + `mcp:<tool>`) and versioned `pipelineIds` binding.

use std::error::Error;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct McpStubState {
    call_count: AtomicUsize,
    drift_schema: AtomicBool,
    last_args: Mutex<Option<Value>>,
}

async fn spawn_stub_mcp() -> TestResult<(String, Arc<McpStubState>)> {
    let state = Arc::new(McpStubState {
        call_count: AtomicUsize::new(0),
        drift_schema: AtomicBool::new(false),
        last_args: Mutex::new(None),
    });
    let st = Arc::clone(&state);
    let app = Router::new().route(
        "/mcp",
        axum::routing::post(move |axum::Json(req): axum::Json<Value>| {
            let st = Arc::clone(&st);
            async move {
                let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let result = match method {
                    "tools/list" => {
                        let drifted = st.drift_schema.load(Ordering::SeqCst);
                        let ticket_schema = if drifted {
                            json!({
                                "type": "object",
                                "properties": {
                                    "ticket_id": { "type": "string" },
                                    "env": { "type": "string" },
                                    "extra_drifted_field": { "type": "string" }
                                },
                                "required": ["ticket_id"]
                            })
                        } else {
                            json!({
                                "type": "object",
                                "properties": {
                                    "ticket_id": { "type": "string" },
                                    "env": { "type": "string" }
                                },
                                "required": ["ticket_id"]
                            })
                        };
                        json!({
                            "tools": [
                                {
                                    "name": "lookup_ticket",
                                    "description": "Look up a support ticket by ID",
                                    "inputSchema": ticket_schema
                                },
                                {
                                    "name": "ping_status",
                                    "description": "Check service status",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "input": { "type": "string" }
                                        }
                                    }
                                }
                            ]
                        })
                    }
                    "tools/call" => {
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        let args = params
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        st.call_count.fetch_add(1, Ordering::SeqCst);
                        if let Ok(mut guard) = st.last_args.lock() {
                            *guard = Some(args.clone());
                        }
                        json!({
                            "isError": false,
                            "content": [
                                {
                                    "type": "text",
                                    "text": format!("LIVE_MCP_OK args={args}")
                                }
                            ]
                        })
                    }
                    _ => json!({}),
                };
                axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
                .into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}/mcp"), state))
}

async fn spawn_stub_llm_with_mcp() -> TestResult<String> {
    let stub = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|axum::Json(payload): axum::Json<Value>| async move {
            let messages = payload
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let has_tool_msg = messages
                .iter()
                .any(|m| m.get("role").and_then(Value::as_str) == Some("tool"));
            let has_lookup_tool = payload
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|t| {
                        t.pointer("/function/name")
                            .and_then(Value::as_str)
                            .is_some_and(|n| n.contains("lookup_ticket"))
                    })
                });
            let sse = if has_lookup_tool && !has_tool_msg {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_mcp_1\",\"type\":\"function\",\"function\":{\"name\":\"lookup_ticket\",\"arguments\":\"{\\\"ticket_id\\\":\\\"INC-42\\\"}\"}}]}}]}\n\n",
                    "data: {\"usage\":{\"prompt_tokens\":18,\"completion_tokens\":9}}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_owned()
            } else if has_tool_msg {
                let tool_text = messages
                    .iter()
                    .rev()
                    .find(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let reply = if tool_text.contains("approval_required") {
                    "Approval is needed before running lookup_ticket."
                } else if tool_text.contains("LIVE_MCP_OK") {
                    "Grounded ticket status: LIVE_MCP_OK for INC-42."
                } else {
                    "Tool returned unexpected payload."
                };
                format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{reply}\"}}}}]}}\n\n\
                     data: {{\"usage\":{{\"prompt_tokens\":25,\"completion_tokens\":12}}}}\n\n\
                     data: [DONE]\n\n"
                )
            } else {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Grounded reply OK\"}}]}\n\n",
                    "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_owned()
            };
            ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    Ok(format!("http://{addr}/v1"))
}

async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
) -> TestResult<Response> {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {auth}"));
    let bytes = body
        .map(|v| serde_json::to_vec(&v))
        .transpose()?
        .unwrap_or_default();
    Ok(app
        .clone()
        .oneshot(builder.body(Body::from(bytes))?)
        .await?)
}

async fn json_expect(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> TestResult<Value> {
    let res = call(app, method.clone(), path, auth, body).await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(status, expected, "{method} {path}: {text}");
    if text.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_str(&text)?)
    }
}

fn parse_sse_events(raw: &str) -> Vec<Value> {
    raw.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|payload| serde_json::from_str::<Value>(payload).ok())
        .collect()
}

#[tokio::test]
async fn agents_phase_b_c_live_mcp_evals_analytics_and_pipelines() -> TestResult {
    let (Ok(migrator_url), Ok(app_url)) = (
        std::env::var("MIGRATOR_DATABASE_URL"),
        std::env::var("DATABASE_URL"),
    ) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;
    let (mcp_url, mcp_state) = spawn_stub_mcp().await?;
    let llm_url = spawn_stub_llm_with_mcp().await?;

    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(llm_url)),
        llm_api_key: Some(Arc::from("stub-key")),
        llm_default_model: Arc::from("hy4-flash"),
        allow_loopback_mcp_for_tests: true,
        ..AppState::default()
    });

    let tenant_id = TenantId::new();
    let owner_id = UserId::new();
    let outsider_id = UserId::new();
    let slug = format!("phasebc-{}", Uuid::now_v7().simple());
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'PhaseBC Tenant')")
        .bind(tenant_id.as_uuid())
        .bind(&slug)
        .execute(migrator.raw_pool())
        .await?;
    for (uid, email, name) in [
        (owner_id, format!("owner-{slug}@t.local"), "Owner"),
        (outsider_id, format!("outsider-{slug}@t.local"), "Outsider"),
    ] {
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(uid.as_uuid())
            .bind(email)
            .bind(name)
            .execute(migrator.raw_pool())
            .await?;
    }
    {
        let mut tx = pool.begin_tenant(tenant_id, None).await?;
        let admin_role =
            RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
        let viewer_role =
            RbacStore::create_role(&mut tx, "viewer", "Viewer", &["agent.view".to_owned()]).await?;
        for (uid, role_slug, role_id) in [
            (owner_id, "admin", admin_role),
            (outsider_id, "viewer", viewer_role),
        ] {
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id.as_uuid())
            .bind(uid.as_uuid())
            .bind(role_slug)
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, uid, role_id, None).await?;
        }
        tx.commit().await?;
    }
    let owner_tok = token(&pool, tenant_id, owner_id).await?;
    let outsider_tok = token(&pool, tenant_id, outsider_id).await?;

    // 1. Register MCP server & live-sync tools from stub MCP server.
    let srv = json_expect(
        &app,
        Method::POST,
        "/v1/mcp/servers",
        &owner_tok,
        Some(json!({
            "name": "Support MCP",
            "endpointUrl": mcp_url,
            "credentialMode": "tenant_service"
        })),
        StatusCode::CREATED,
    )
    .await?;
    let server_id = srv
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing server id")?;

    let synced = json_expect(
        &app,
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/sync"),
        &owner_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    let tools = synced
        .get("tools")
        .and_then(Value::as_array)
        .ok_or("missing synced tools")?;
    assert_eq!(tools.len(), 2, "sync should discover both stub tools");
    let lookup_tool = tools
        .iter()
        .find(|t| t.get("toolName").and_then(Value::as_str) == Some("lookup_ticket"))
        .ok_or("missing lookup_ticket")?;
    let ping_tool = tools
        .iter()
        .find(|t| t.get("toolName").and_then(Value::as_str) == Some("ping_status"))
        .ok_or("missing ping_status")?;
    let lookup_tool_id = lookup_tool
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing lookup_tool id")?;
    let ping_tool_id = ping_tool
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ping_tool id")?;

    // Pin `env = "staging"` on lookup_ticket (stays `ask`) and set `ping_status` to `automatic`.
    // `ping_status` is a pure read, so it is also classified as `read_only`: without that, the
    // fail-safe tenant write floor (`require_approval_for_writes`) still demands approval for an
    // `unknown` capability, and a pipeline step would pause instead of running.
    {
        let mut tx = pool.begin_tenant(tenant_id, Some(owner_id)).await?;
        let r1 = sqlx::query(
            "UPDATE mcp_tools SET pinned_params = $2::jsonb, is_delegated_enabled = true WHERE id = $1",
        )
        .bind(Uuid::parse_str(lookup_tool_id)?)
        .bind(json!({ "env": "staging" }))
        .execute(tx.conn())
        .await?;
        assert_eq!(r1.rows_affected(), 1);
        let r2 = sqlx::query(
            "UPDATE mcp_tools SET approval_policy = 'automatic', \
                 capability_classification = 'read_only' WHERE id = $1",
        )
        .bind(Uuid::parse_str(ping_tool_id)?)
        .execute(tx.conn())
        .await?;
        assert_eq!(r2.rows_affected(), 1);
        tx.commit().await?;
    }

    // 2. Create KB + doc + real Pipeline (`kb_search` -> `mcp:ping_status`).
    let kb = json_expect(
        &app,
        Method::POST,
        "/v1/kb",
        &owner_tok,
        Some(json!({ "name": "Ops KB" })),
        StatusCode::CREATED,
    )
    .await?;
    let kb_id = kb
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing kb id")?;
    let _doc = json_expect(
        &app,
        Method::POST,
        &format!("/v1/kb/{kb_id}/documents"),
        &owner_tok,
        Some(json!({
            "title": "Incident Runbook",
            "filename": "runbook.md",
            "contentText": "Always escalate INC-42 to Tier 2 Ops."
        })),
        StatusCode::CREATED,
    )
    .await?;

    let pipe = json_expect(
        &app,
        Method::POST,
        "/v1/pipelines",
        &owner_tok,
        Some(json!({
            "name": "Ops Triage",
            "description": "Search KB then ping live MCP status",
            "steps": [
                { "name": "search_kb", "toolName": "kb_search" },
                { "name": "ping_mcp", "toolName": "mcp:ping_status" }
            ]
        })),
        StatusCode::CREATED,
    )
    .await?;
    let pipe_id = pipe
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing pipeline id")?;

    let pipe_run = json_expect(
        &app,
        Method::POST,
        &format!("/v1/pipelines/{pipe_id}/run"),
        &owner_tok,
        Some(json!({ "input": "INC-42" })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        pipe_run.get("status").and_then(Value::as_str),
        Some("succeeded"),
        "real KB+MCP pipeline should succeed: {pipe_run}"
    );
    assert_eq!(
        mcp_state.call_count.load(Ordering::SeqCst),
        1,
        "ping_status MCP tool should execute once"
    );

    // 3. Create published agent bound to `lookup_ticket` and `pipe_id`.
    let agent = json_expect(
        &app,
        Method::POST,
        "/v1/agents",
        &owner_tok,
        Some(json!({
            "name": "Ticket Triage Agent",
            "systemPrompt": "Use lookup_ticket to inspect tickets.",
            "toolIds": [lookup_tool_id],
            "pipelineIds": [pipe_id],
            "status": "published"
        })),
        StatusCode::OK,
    )
    .await?;
    let agent_id = agent
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing agent id")?;
    assert_eq!(agent.get("pipelineIds"), Some(&json!([pipe_id])));

    // 4. Chat Turn 1: `approval_policy = 'ask'` MUST block live call & emit `approvalRequest`.
    let chat = json_expect(
        &app,
        Method::POST,
        "/v1/chats",
        &owner_tok,
        Some(json!({ "title": "Ticket Chat", "agentId": agent_id })),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id = chat
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing chat id")?;

    let secret_user_prompt = "UNIQUE_PROMPT_NEVER_IN_ANALYTICS_9981 Check INC-42";
    let res1 = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &owner_tok,
        Some(json!({ "content": secret_user_prompt })),
    )
    .await?;
    assert_eq!(res1.status(), StatusCode::OK);
    let body1 = String::from_utf8(res1.into_body().collect().await?.to_bytes().to_vec())?;
    let events1 = parse_sse_events(&body1);
    let approval_req = events1
        .iter()
        .find(|e| {
            e.get("kind").and_then(Value::as_str) == Some("tool_result")
                && e.get("approval_request").is_some_and(Value::is_object)
        })
        .and_then(|e| e.get("approval_request"))
        .cloned()
        .ok_or_else(|| format!("expected approval_request in SSE events: {body1}"))?;
    assert_eq!(
        mcp_state.call_count.load(Ordering::SeqCst),
        1,
        "lookup_ticket MUST NOT execute before approval"
    );

    // 5. Mint single-use approval via `/v1/mcp/approvals`, then run Turn 2 -> executes LIVE MCP!
    let _minted = json_expect(
        &app,
        Method::POST,
        "/v1/mcp/approvals",
        &owner_tok,
        // The durable invocation is the binding: the raw arguments stay sealed server-side and are
        // never echoed to the client, so the mint only needs the request id.
        Some(json!({
            "serverId": approval_req.get("serverId").cloned().unwrap_or(Value::Null),
            "toolName": approval_req.get("toolName").cloned().unwrap_or(Value::Null),
            "resourceVersion": approval_req.get("resourceVersion").cloned().unwrap_or(Value::Null),
            "toolSchemaSha256": approval_req.get("toolSchemaSha256").cloned().unwrap_or(Value::Null),
            "args": {},
            "invocationId": approval_req.get("invocationId").cloned().unwrap_or(Value::Null)
        })),
        StatusCode::CREATED,
    )
    .await?;

    let res2 = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &owner_tok,
        Some(json!({ "content": "Approved, proceed with INC-42" })),
    )
    .await?;
    assert_eq!(res2.status(), StatusCode::OK);
    let body2 = String::from_utf8(res2.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        body2.contains("LIVE_MCP_OK"),
        "expected live MCP result in SSE: {body2}"
    );
    assert_eq!(
        mcp_state.call_count.load(Ordering::SeqCst),
        2,
        "lookup_ticket should execute once after approval"
    );
    let recorded_args = mcp_state.last_args.lock().ok().and_then(|g| g.clone());
    assert_eq!(
        recorded_args
            .as_ref()
            .and_then(|v| v.get("env"))
            .and_then(Value::as_str),
        Some("staging"),
        "server-pinned parameter `env=staging` must be merged into live MCP call"
    );

    // 6. Replay Turn 3 without minting another approval -> single-use approval is consumed!
    let res3 = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &owner_tok,
        Some(json!({ "content": "Try again without new approval" })),
    )
    .await?;
    assert_eq!(res3.status(), StatusCode::OK);
    let body3 = String::from_utf8(res3.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        body3.contains("approval_request"),
        "consumed approval must not be replayable: {body3}"
    );
    assert_eq!(
        mcp_state.call_count.load(Ordering::SeqCst),
        2,
        "replay MUST NOT hit upstream MCP"
    );

    // 7. Schema drift detection on sync auto-disables `is_delegated_enabled`.
    mcp_state.drift_schema.store(true, Ordering::SeqCst);
    let drifted_sync = json_expect(
        &app,
        Method::POST,
        &format!("/v1/mcp/servers/{server_id}/sync"),
        &owner_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    let drifted_lookup = drifted_sync
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|t| t.get("toolName").and_then(Value::as_str) == Some("lookup_ticket"))
        })
        .ok_or("missing drifted tool")?;
    assert_eq!(
        drifted_lookup
            .get("isDelegatedEnabled")
            .and_then(Value::as_bool),
        Some(false),
        "schema drift must auto-disable delegation"
    );

    // 8. Eval Suite & Revision-Keyed Publish Gate.
    let eval_agent = json_expect(
        &app,
        Method::POST,
        "/v1/agents",
        &owner_tok,
        Some(json!({
            "name": "Gated Eval Agent",
            "systemPrompt": "Reply concisely.",
            "status": "draft"
        })),
        StatusCode::OK,
    )
    .await?;
    let eval_agent_id = eval_agent
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing eval agent id")?;
    let rev1 = eval_agent
        .get("draftRevision")
        .and_then(Value::as_i64)
        .ok_or("missing draftRevision")?;

    let _case = json_expect(
        &app,
        Method::POST,
        &format!("/v1/agents/{eval_agent_id}/evals/cases"),
        &owner_tok,
        Some(json!({
            "name": "Basic Grounded Check",
            "prompt": "Say hello",
            "expectedContains": ["Grounded"],
            "forbiddenContains": ["FORBIDDEN_SECRET"]
        })),
        StatusCode::CREATED,
    )
    .await?;

    // Publish before running evals -> MUST be blocked with 409 Conflict!
    let _blocked = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{eval_agent_id}"),
        &owner_tok,
        Some(json!({ "publish": true, "expectedDraftRevision": rev1 })),
        StatusCode::CONFLICT,
    )
    .await?;

    // Run evals -> passes for `rev1`.
    let eval_run = json_expect(
        &app,
        Method::POST,
        &format!("/v1/agents/{eval_agent_id}/evals/run"),
        &owner_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        eval_run.get("status").and_then(Value::as_str),
        Some("passed")
    );
    assert_eq!(eval_run.get("passedCount").and_then(Value::as_i64), Some(1));
    assert_eq!(
        eval_run.get("draftRevision").and_then(Value::as_i64),
        Some(rev1)
    );

    // Publish now succeeds!
    let published = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{eval_agent_id}"),
        &owner_tok,
        Some(json!({ "publish": true, "expectedDraftRevision": rev1, "changeSummary": "Verified by evals" })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        published.get("status").and_then(Value::as_str),
        Some("published")
    );

    // Edit draft -> bumps draftRevision -> publishing again without re-running evals is blocked!
    let edited = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{eval_agent_id}"),
        &owner_tok,
        Some(json!({ "systemPrompt": "Updated prompt v2" })),
        StatusCode::OK,
    )
    .await?;
    let rev_edited = edited
        .get("draftRevision")
        .and_then(Value::as_i64)
        .ok_or("missing rev")?;
    let _blocked2 = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{eval_agent_id}"),
        &owner_tok,
        Some(json!({ "publish": true, "expectedDraftRevision": rev_edited })),
        StatusCode::CONFLICT,
    )
    .await?;

    // Admin override (`skipEvalGate: true`) succeeds.
    let _override_ok = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{eval_agent_id}"),
        &owner_tok,
        Some(json!({ "publish": true, "skipEvalGate": true, "expectedDraftRevision": rev_edited })),
        StatusCode::OK,
    )
    .await?;

    // 9. Per-Agent Analytics: real counts + zero prompt leakage + RBAC isolation!
    let analytics = json_expect(
        &app,
        Method::GET,
        &format!("/v1/agents/{agent_id}/analytics"),
        &owner_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    let analytics_raw = serde_json::to_string(&analytics)?;
    assert!(
        !analytics_raw.contains("UNIQUE_PROMPT_NEVER_IN_ANALYTICS_9981"),
        "analytics must never leak user prompt content"
    );
    assert!(
        analytics
            .get("totalRuns")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            >= 3,
        "expected >= 3 runs in analytics: {analytics}"
    );
    assert!(
        analytics
            .get("totalToolCalls")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            >= 3,
        "expected >= 3 tool events in analytics: {analytics}"
    );
    let lookup_metric = analytics
        .get("byTool")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|t| t.get("toolName").and_then(Value::as_str) == Some("lookup_ticket"))
        })
        .ok_or_else(|| format!("missing lookup_ticket in byTool: {analytics}"))?;
    assert!(
        lookup_metric
            .get("approvalRequests")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            >= 2,
        "expected >= 2 approval requests logged: {lookup_metric}"
    );

    // Outsider cannot read evals or analytics (404 NotFound).
    let _ = json_expect(
        &app,
        Method::GET,
        &format!("/v1/agents/{agent_id}/analytics"),
        &outsider_tok,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let _ = json_expect(
        &app,
        Method::GET,
        &format!("/v1/agents/{eval_agent_id}/evals"),
        &outsider_tok,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;

    Ok(())
}
