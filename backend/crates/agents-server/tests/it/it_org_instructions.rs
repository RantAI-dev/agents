//! Organization instructions, end to end (`docs/design/organization-instructions.md` §7).
//!
//! One stub LLM records every request, so the assertions are on the wire: which marker text each
//! tenant's answer prompt carried, and that the router's decision requests carried none. Both
//! tenants sit at the same policy version in the tenancy test, which is what makes a process-wide
//! cache keyed only by version observable.
use crate::common::*;

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_core::ai_policy::AiPolicy;
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const MARKER_A: &str = "ORG-A-MARKER-7f3";
const MARKER_B: &str = "ORG-B-MARKER-9c1";

fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn sse_tool_calls(calls: &[(&str, &str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (id, name, args)) in calls.iter().enumerate() {
        let chunk = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": idx,
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    }]
                }
            }]
        });
        out.push_str("data: ");
        out.push_str(&chunk.to_string());
        out.push_str("\n\n");
    }
    out.push_str("data: [DONE]\n\n");
    out
}

struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<VecDeque<String>>>,
    chat_script: Arc<Mutex<VecDeque<String>>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let decisions: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let chat_script: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let (sink, dec, script) = (
            Arc::clone(&requests),
            Arc::clone(&decisions),
            Arc::clone(&chat_script),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let Some(body) = read_http_body(&mut stream).await else {
                    continue;
                };
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(body.clone());
                }
                let frame = if body.contains("\"response_format\"") {
                    let payload = dec
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(default_decision);
                    sse_text(&payload)
                } else {
                    script
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(|| sse_text("stub answer"))
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    frame.len(),
                    frame
                );
                if stream.write_all(response.as_bytes()).await.is_ok() {
                    let _ = stream.flush().await;
                }
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            requests,
            decisions,
            chat_script,
        })
    }

    fn enqueue_decision(&self) -> TestResult<()> {
        let mut q = self.decisions.lock().map_err(|_| "decision queue lock")?;
        q.push_back(default_decision());
        Ok(())
    }

    fn enqueue_chat(&self, frame: String) -> TestResult<()> {
        let mut q = self.chat_script.lock().map_err(|_| "chat queue lock")?;
        q.push_back(frame);
        Ok(())
    }

    fn all_requests(&self) -> TestResult<Vec<String>> {
        Ok(self.requests.lock().map_err(|_| "requests lock")?.clone())
    }

    fn decision_requests(&self) -> TestResult<Vec<String>> {
        Ok(self
            .all_requests()?
            .into_iter()
            .filter(|b| b.contains("\"response_format\""))
            .collect())
    }

    fn chat_requests(&self) -> TestResult<Vec<String>> {
        Ok(self
            .all_requests()?
            .into_iter()
            .filter(|b| !b.contains("\"response_format\""))
            .collect())
    }

    fn chat_since(&self, offset: usize) -> TestResult<Vec<String>> {
        let all = self.chat_requests()?;
        Ok(all.into_iter().skip(offset).collect())
    }

    fn chat_count(&self) -> TestResult<usize> {
        Ok(self.chat_requests()?.len())
    }
}

fn default_decision() -> String {
    json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
    .to_string()
}

struct Fixture {
    admin_a: String,
    admin_b: String,
    member_a: String,
    state: AppState,
    tenant_a: TenantId,
}

async fn make_user(
    pool: &DbPool,
    tenant: TenantId,
    label: &str,
    role_slug: &str,
    wildcard: bool,
) -> TestResult<String> {
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user.as_uuid())
        .bind(format!("{label}-{user}@example.test"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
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
    if wildcard {
        let role =
            RbacStore::create_role(&mut tx, label, "Org instructions test", &["*".to_owned()])
                .await?;
        RbacStore::assign_role(&mut tx, user, role, None).await?;
    }
    tx.commit().await?;
    token(pool, tenant, user).await
}

async fn fixture() -> TestResult<Option<(Fixture, Stub, Router)>> {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 6).await?;
    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    for tenant in [tenant_a, tenant_b] {
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Org Instructions')")
            .bind(tenant.as_uuid())
            .bind(format!("org-instr-{tenant}"))
            .execute(migrator.raw_pool())
            .await?;
    }
    let admin_a = make_user(&pool, tenant_a, "org-admin-a", "admin", true).await?;
    let admin_b = make_user(&pool, tenant_b, "org-admin-b", "admin", true).await?;
    let member_a = make_user(&pool, tenant_a, "org-member-a", "member", false).await?;
    let stub = Stub::spawn().await?;
    let state = AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(stub.base_url.as_str())),
        llm_default_model: Arc::from("stub-model"),
        ..AppState::default()
    };
    let (app, _) = build_router_and_openapi(state.clone());
    Ok(Some((
        Fixture {
            admin_a,
            admin_b,
            member_a,
            state,
            tenant_a,
        },
        stub,
        app,
    )))
}

async fn get_policy(app: &Router, token: &str) -> TestResult<Value> {
    json_expect(
        app,
        Method::GET,
        "/v1/admin/ai-policy",
        token,
        None,
        StatusCode::OK,
    )
    .await
}

async fn patch_policy_raw(
    app: &Router,
    token: &str,
    policy: &Value,
    expected_version: i64,
) -> TestResult<(StatusCode, Value)> {
    let res = call(
        app,
        Method::PATCH,
        "/v1/admin/ai-policy",
        token,
        Some(json!({"policy": policy, "expectedVersion": expected_version})),
    )
    .await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let value: Value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text)?
    };
    Ok((status, value))
}

fn policy_with_instructions(text: &str) -> TestResult<Value> {
    let mut policy = serde_json::to_value(AiPolicy::default())?;
    if let Some(obj) = policy.as_object_mut() {
        obj.insert("instructions".to_owned(), json!({"text": text}));
    }
    Ok(policy)
}

fn policy_text(policy: &Value) -> TestResult<String> {
    Ok(policy
        .pointer("/policy/instructions/text")
        .and_then(Value::as_str)
        .ok_or("missing policy.instructions.text")?
        .to_owned())
}

async fn set_instructions(
    app: &Router,
    token: &str,
    text: &str,
    expected_version: i64,
) -> TestResult<Value> {
    let (status, body) = patch_policy_raw(
        app,
        token,
        &policy_with_instructions(text)?,
        expected_version,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PATCH instructions: {body}");
    Ok(body)
}

async fn create_chat(app: &Router, token: &str, body: Value) -> TestResult<Uuid> {
    let chat = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        token,
        Some(body),
        StatusCode::CREATED,
    )
    .await?;
    Ok(serde_json::from_value(
        chat.get("id").cloned().ok_or("missing chat id")?,
    )?)
}

async fn post_message(app: &Router, token: &str, chat: Uuid, body: Value) -> TestResult<String> {
    let res = call(
        app,
        Method::POST,
        &format!("/v1/chats/{chat}/messages"),
        token,
        Some(body),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    Ok(text)
}

#[tokio::test]
async fn admin_api_saves_normalises_keeps_on_omission_clears_and_bounds() -> TestResult {
    let Some((f, _stub, app)) = fixture().await? else {
        return Ok(());
    };

    // Admin saves; CRLF/CR normalise and the text trims (§2).
    let saved = set_instructions(
        &app,
        &f.admin_a,
        &format!("  \r\n{MARKER_A}\r\nline2\r  "),
        0,
    )
    .await?;
    assert_eq!(saved.get("version"), Some(&json!(1)));
    let got = get_policy(&app, &f.admin_a).await?;
    assert_eq!(policy_text(&got)?, format!("{MARKER_A}\nline2"));

    // A plain member is refused (positive control is the admin saves above).
    let (status, _) =
        patch_policy_raw(&app, &f.member_a, &policy_with_instructions("x")?, 1).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Omission keeps the stored text.
    let mut omitted = serde_json::to_value(AiPolicy::default())?;
    if let Some(obj) = omitted.as_object_mut() {
        obj.remove("instructions");
    }
    let (status, body) = patch_policy_raw(&app, &f.admin_a, &omitted, 1).await?;
    assert_eq!(status, StatusCode::OK, "omission PATCH: {body}");
    assert_eq!(policy_text(&body)?, format!("{MARKER_A}\nline2"));
    let got = get_policy(&app, &f.admin_a).await?;
    assert_eq!(policy_text(&got)?, format!("{MARKER_A}\nline2"));

    // {"text": ""} clears it.
    let cleared = set_instructions(&app, &f.admin_a, "", 2).await?;
    assert_eq!(policy_text(&cleared)?, "");
    let got = get_policy(&app, &f.admin_a).await?;
    assert_eq!(policy_text(&got)?, "");

    // 3,001 characters is a 400 at /policy/instructions/text.
    let long = "x".repeat(3001);
    let (status, body) =
        patch_policy_raw(&app, &f.admin_a, &policy_with_instructions(&long)?, 3).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "3001 chars: {body}");
    assert!(
        body.to_string().contains("/policy/instructions/text"),
        "pointer must name /policy/instructions/text: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn same_version_tenants_never_cross_contaminate() -> TestResult {
    let Some((f, stub, app)) = fixture().await? else {
        return Ok(());
    };
    let saved_a = set_instructions(&app, &f.admin_a, MARKER_A, 0).await?;
    let saved_b = set_instructions(&app, &f.admin_b, MARKER_B, 0).await?;
    assert_eq!(saved_a.get("version"), Some(&json!(1)));
    assert_eq!(
        saved_b.get("version"),
        Some(&json!(1)),
        "both tenants at version 1"
    );

    let chat_a = create_chat(&app, &f.admin_a, json!({"title": "A"})).await?;
    let chat_b = create_chat(&app, &f.admin_b, json!({"title": "B"})).await?;

    // Interleave turns; each new chat request must carry only its own tenant's marker.
    for (token, chat, own, other) in [
        (&f.admin_a, chat_a, MARKER_A, MARKER_B),
        (&f.admin_b, chat_b, MARKER_B, MARKER_A),
        (&f.admin_a, chat_a, MARKER_A, MARKER_B),
        (&f.admin_b, chat_b, MARKER_B, MARKER_A),
    ] {
        stub.enqueue_decision()?;
        let before = stub.chat_count()?;
        let sse = post_message(&app, token, chat, json!({"content": "hello"})).await?;
        assert!(sse.contains("event: done"), "turn did not finish: {sse}");
        let fresh = stub.chat_since(before)?;
        assert!(!fresh.is_empty(), "no chat request recorded");
        for req in &fresh {
            assert!(req.contains(own), "request missing own marker {own}: {req}");
            assert!(
                !req.contains(other),
                "request leaked other marker {other}: {req}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn router_decision_call_never_sees_org_instructions() -> TestResult {
    let Some((f, stub, app)) = fixture().await? else {
        return Ok(());
    };
    set_instructions(&app, &f.admin_a, MARKER_A, 0).await?;
    let chat = create_chat(&app, &f.admin_a, json!({"title": "Router"})).await?;
    stub.enqueue_decision()?;
    let before = stub.decision_requests()?.len();
    let sse = post_message(
        &app,
        &f.admin_a,
        chat,
        json!({"content": "hello router", "routing": "auto"}),
    )
    .await?;
    assert!(sse.contains("event: done"), "{sse}");
    let decisions = stub.decision_requests()?;
    assert!(
        decisions.len() > before,
        "positive control: decision stub received no request"
    );
    for req in &decisions {
        assert!(
            !req.contains(MARKER_A),
            "decision request leaked org instructions: {req}"
        );
        assert!(
            !req.contains("<organization_instructions>"),
            "decision request leaked org block: {req}"
        );
    }
    // And the answer request did carry it, so the absence above is not vacuous.
    let chats = stub.chat_requests()?;
    assert!(
        chats.iter().any(|r| r.contains(MARKER_A)),
        "chat request should carry the marker"
    );
    Ok(())
}

#[tokio::test]
async fn org_instructions_reach_every_answer_path() -> TestResult {
    let Some((f, stub, app)) = fixture().await? else {
        return Ok(());
    };
    set_instructions(&app, &f.admin_a, MARKER_A, 0).await?;

    // Normal turn.
    let chat = create_chat(&app, &f.admin_a, json!({"title": "Normal"})).await?;
    stub.enqueue_decision()?;
    let before = stub.chat_count()?;
    post_message(&app, &f.admin_a, chat, json!({"content": "hello normal"})).await?;
    assert!(
        stub.chat_since(before)?
            .iter()
            .any(|r| r.contains(MARKER_A)),
        "normal turn missing marker"
    );

    // Incognito turn.
    let incog = create_chat(
        &app,
        &f.admin_a,
        json!({"title": "Incog", "isIncognito": true}),
    )
    .await?;
    stub.enqueue_decision()?;
    let before = stub.chat_count()?;
    post_message(
        &app,
        &f.admin_a,
        incog,
        json!({"content": "hello incognito"}),
    )
    .await?;
    assert!(
        stub.chat_since(before)?
            .iter()
            .any(|r| r.contains(MARKER_A)),
        "incognito turn missing marker"
    );

    // KB tool loop: first chat step requests kb_search, second synthesises.
    let kb = json_expect(
        &app,
        Method::POST,
        "/v1/kb",
        &f.admin_a,
        Some(json!({"name": "Org KB", "description": "kb loop"})),
        StatusCode::CREATED,
    )
    .await?;
    let kb_id: Uuid = serde_json::from_value(kb.get("id").cloned().ok_or("kb id")?)?;
    stub.enqueue_chat(sse_tool_calls(&[(
        "c1",
        "kb_search",
        r#"{"query":"hello"}"#,
    )]))?;
    stub.enqueue_chat(sse_text("kb answer"))?;
    let kb_chat = create_chat(&app, &f.admin_a, json!({"title": "KB loop"})).await?;
    stub.enqueue_decision()?;
    let before = stub.chat_count()?;
    let sse = post_message(
        &app,
        &f.admin_a,
        kb_chat,
        json!({"content": "search please", "mode": "knowledge-chat", "kbIds": [kb_id]}),
    )
    .await?;
    assert!(
        sse.contains("kb answer"),
        "KB loop did not synthesise: {sse}"
    );
    let kb_reqs = stub.chat_since(before)?;
    assert!(
        kb_reqs.len() >= 2,
        "KB loop should make >=2 chat calls: {}",
        kb_reqs.len()
    );
    assert!(
        kb_reqs.iter().all(|r| r.contains(MARKER_A)),
        "every KB-loop request must carry the marker"
    );

    // Agent test.
    let agent = json_expect(
        &app,
        Method::POST,
        "/v1/agents",
        &f.admin_a,
        Some(json!({
            "name": "Path Agent",
            "description": "path agent",
            "systemPrompt": "You are PATH-AGENT."
        })),
        StatusCode::OK,
    )
    .await?;
    let agent_id: Uuid = serde_json::from_value(agent.get("id").cloned().ok_or("agent id")?)?;
    let before = stub.chat_count()?;
    let res = call(
        &app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/test"),
        &f.admin_a,
        Some(json!({"content": "test hello"})),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let _ = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let test_reqs = stub.chat_since(before)?;
    assert!(
        test_reqs
            .iter()
            .any(|r| r.contains(MARKER_A) && r.contains("PATH-AGENT")),
        "agent test missing marker: {test_reqs:?}"
    );

    // Eval run.
    json_expect(
        &app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/evals/cases"),
        &f.admin_a,
        Some(json!({
            "name": "case1",
            "prompt": "eval hello",
            "expectedContains": ["stub"]
        })),
        StatusCode::CREATED,
    )
    .await?;
    let before = stub.chat_count()?;
    let res = call(
        &app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/evals/run"),
        &f.admin_a,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let _ = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    // The run executes on the job queue now; process it deterministically.
    assert!(
        agents_server::routes_prisms_billing::run_next_eval_job_in_tenant(
            &f.state,
            Some(f.tenant_a)
        )
        .await?,
        "eval job should be claimed"
    );
    let eval_reqs = stub.chat_since(before)?;
    assert!(
        eval_reqs.iter().any(|r| r.contains(MARKER_A)),
        "eval run missing marker: {eval_reqs:?}"
    );
    Ok(())
}
