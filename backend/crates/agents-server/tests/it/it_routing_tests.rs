//! Routing tests end to end (`docs/design/routing-tests.md`): try, saved cases, tenancy and
//! permission negative controls with owner positive controls, the one-active-run race fired
//! concurrently, outcome classification (`passed`/`wrong_agent`/`blocked`/`no_answer`/
//! `unavailable`), pool exclusions, and the routing job kind's lease/cancel fences. The stub
//! streams every reply over several frames, like a real provider.

use crate::common::*;

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, DenyTopic, GuardMode, TopicPolicy};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_workspace::routing_test_runner::run_next_routing_job_in_tenant;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct Member {
    token: String,
    user_id: UserId,
}

struct Fixture {
    pool: DbPool,
    state: AppState,
    app: Router,
    tenant: TenantId,
}

impl Fixture {
    async fn new(migrator_url: &str, app_url: &str, stub: &Stub) -> TestResult<Self> {
        let migrator = DbPool::connect(migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(app_url, 8).await?;
        let tenant = TenantId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Routing tests')")
            .bind(tenant.as_uuid())
            .bind(format!("routing-tests-{tenant}"))
            .execute(migrator.raw_pool())
            .await?;
        let state = AppState {
            db: Some(pool.clone()),
            llm_base_url: Some(Arc::from(stub.base_url.as_str())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state.clone());
        Ok(Self {
            pool,
            state,
            app,
            tenant,
        })
    }

    async fn member(&self, label: &str, admin: bool) -> TestResult<Member> {
        let user = UserId::new();
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(user.as_uuid())
            .bind(format!("{label}-{user}@example.test"))
            .bind(label)
            .execute(self.pool.raw_pool())
            .await?;
        let role_slug = if admin { "admin" } else { "member" };
        let mut tx = self.pool.begin_tenant(self.tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(user.as_uuid())
        .bind(role_slug)
        .execute(tx.conn())
        .await?;
        if admin {
            let role =
                RbacStore::create_role(&mut tx, label, "Routing tests", &["*".to_owned()]).await?;
            RbacStore::assign_role(&mut tx, user, role, None).await?;
        }
        tx.commit().await?;
        let token = SessionService::issue_bearer_session(
            &self.pool,
            self.tenant,
            user,
            ClientKind::Mobile,
            "ios",
        )
        .await?
        .access_token;
        Ok(Member {
            token,
            user_id: user,
        })
    }

    async fn seed_policy(&self, policy: &AiPolicy) -> TestResult {
        let document = serde_json::to_value(policy)?;
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1) \
             ON CONFLICT (tenant_id) DO UPDATE SET policy = EXCLUDED.policy, version = 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(document)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn default_agent_id(&self) -> TestResult<Uuid> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM agents WHERE intended_purpose = 'default:just-chat' AND deleted_at IS NULL",
        )
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn usage_count(&self, purpose: &str) -> TestResult<i64> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM usage_events WHERE purpose = $1")
                .bind(purpose)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        Ok(count)
    }
}

// ---------------------------------------------------------------------------
// Stub LLM: decision replies from a queue, streamed over several frames
// ---------------------------------------------------------------------------

struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<VecDeque<(String, u64)>>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&requests);
        let decisions: Arc<Mutex<VecDeque<(String, u64)>>> = Arc::new(Mutex::new(VecDeque::new()));
        let queue = Arc::clone(&decisions);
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
                let is_decision = body.contains("\"response_format\"");
                let (payload, delay_ms) = if is_decision {
                    queue
                        .lock()
                        .ok()
                        .and_then(|mut queue| queue.pop_front())
                        .unwrap_or_else(|| ("{}".to_owned(), 0))
                } else {
                    ("stub answer".to_owned(), 0)
                };
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                // Several frames, like a real provider: a single-frame stub hid a real hang.
                let chars: Vec<char> = payload.chars().collect();
                let mut frame = String::new();
                if chars.is_empty() {
                    let envelope = json!({"choices": [{"index": 0, "delta": {"content": ""}}]});
                    frame.push_str(&format!("data: {envelope}\n\n"));
                } else {
                    let third = chars.len().div_ceil(3);
                    for chunk in chars.chunks(third) {
                        let piece: String = chunk.iter().collect();
                        let envelope =
                            json!({"choices": [{"index": 0, "delta": {"content": piece}}]});
                        frame.push_str(&format!("data: {envelope}\n\n"));
                    }
                }
                frame.push_str(
                    "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n\
                     data: [DONE]\n\n",
                );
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
        })
    }

    fn enqueue_decision(&self, value: &Value, delay_ms: u64) {
        if let Ok(mut queue) = self.decisions.lock() {
            queue.push_back((value.to_string(), delay_ms));
        }
    }

    fn enqueue_raw_decision(&self, raw: &str, delay_ms: u64) {
        if let Ok(mut queue) = self.decisions.lock() {
            queue.push_back((raw.to_owned(), delay_ms));
        }
    }

    fn decision_requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .map(|bodies| {
                bodies
                    .iter()
                    .filter(|body| body.contains("\"response_format\""))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn allow_naming(agent: Uuid, confidence: f64) -> Value {
    json!({
        "standaloneQuery": "standalone",
        "route": {
            "candidates": [{"agent": agent.to_string(), "confidence": confidence}],
            "switch": true
        },
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
}

fn default_allow() -> Value {
    json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
}

fn blocking(category: &str) -> Value {
    json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "block", "categories": [category], "confidence": 0.9}
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedAgent {
    id: Uuid,
}

async fn create_agent(app: &Router, token: &str, body: Value) -> TestResult<CreatedAgent> {
    let res = app
        .clone()
        .oneshot(request_json(Method::POST, "/v1/agents", token, body)?)
        .await?;
    let status = res.status();
    let body = body_json::<Value>(res).await?;
    assert_eq!(status, StatusCode::OK, "creating the agent failed: {body}");
    Ok(serde_json::from_value(body)?)
}

/// Sends one request and returns (status, parsed body or Null); never asserts on status.
async fn call_status(
    app: &Router,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> TestResult<(StatusCode, Value)> {
    let req = match body {
        Some(value) => request_json(method, path, token, value)?,
        None => request(method, path, token)?,
    };
    let res = app.clone().oneshot(req).await?;
    let status = res.status();
    let text = body_text(res).await?;
    let parsed = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::Null)
    };
    Ok((status, parsed))
}

async fn create_case(
    app: &Router,
    token: &str,
    message: &str,
    expected: Value,
) -> TestResult<Value> {
    let (status, body) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/tests",
        token,
        Some(json!({"messages": [message], "expected": expected})),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "creating the case failed: {body}"
    );
    Ok(body
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first().cloned())
        .ok_or("created case missing")?)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn membership_gates_every_route_and_tenants_never_leak() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let plain = fixture.member("plain", false).await?;
    let app = &fixture.app;

    // Positive control: the owner (admin) can list and create.
    let (status, _) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/tests",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let case = create_case(
        app,
        &owner.token,
        "Kapan cuti diambil?",
        json!({"kind": "default"}),
    )
    .await?;
    let case_id = case
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(!case_id.is_empty());

    // A member without the AI-policy permission gets 403 on every route.
    let checks: Vec<(Method, String, Option<Value>)> = vec![
        (
            Method::POST,
            "/v1/admin/routing/try".into(),
            Some(json!({"message": "halo"})),
        ),
        (Method::GET, "/v1/admin/routing/tests".into(), None),
        (
            Method::POST,
            "/v1/admin/routing/tests".into(),
            Some(json!({"messages": ["x"], "expected": {"kind": "default"}})),
        ),
        (
            Method::PATCH,
            format!("/v1/admin/routing/tests/{case_id}"),
            Some(json!({"message": "y"})),
        ),
        (
            Method::DELETE,
            format!("/v1/admin/routing/tests/{case_id}"),
            None,
        ),
        (
            Method::POST,
            "/v1/admin/routing/runs".into(),
            Some(json!({})),
        ),
        (Method::GET, "/v1/admin/routing/runs".into(), None),
        (
            Method::GET,
            format!("/v1/admin/routing/runs/{case_id}"),
            None,
        ),
        (
            Method::POST,
            format!("/v1/admin/routing/runs/{case_id}/cancel"),
            None,
        ),
    ];
    for (method, path, body) in checks {
        let (status, parsed) = call_status(app, method.clone(), &path, &plain.token, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {parsed}");
        assert_eq!(
            parsed.pointer("/error/code").and_then(Value::as_str),
            Some("permission_denied"),
            "{method} {path}: {parsed}"
        );
    }

    // Tenant isolation: a second tenant's owner sees empty lists and 404s for this tenant's ids.
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let other_owner = other.member("other", true).await?;
    let (status, page) = call_status(
        &other.app,
        Method::GET,
        "/v1/admin/routing/tests",
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let (status, _) = call_status(
        &other.app,
        Method::PATCH,
        &format!("/v1/admin/routing/tests/{case_id}"),
        &other_owner.token,
        Some(json!({"message": "y"})),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_status(
        &other.app,
        Method::DELETE,
        &format!("/v1/admin/routing/tests/{case_id}"),
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The owner's case is untouched by the other tenant's attempts.
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/tests",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn try_evaluates_without_writing_and_cases_obey_the_storage_rules() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;

    // Try: routes, reports the pick, writes no chat/message/decision rows, files `eval` usage.
    stub.enqueue_decision(&allow_naming(hr.id, 0.92), 0);
    let (status, picked) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "halo, soal cuti"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{picked}");
    assert_eq!(
        picked.pointer("/pickedAgentId").and_then(Value::as_str),
        Some(hr.id.to_string().as_str())
    );
    assert_eq!(
        picked.pointer("/blocked").and_then(Value::as_bool),
        Some(false)
    );
    {
        let mut tx = fixture.pool.begin_tenant(fixture.tenant, None).await?;
        let decisions: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM decision_events")
            .fetch_one(tx.conn())
            .await?;
        let chats: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM chat_sessions")
            .fetch_one(tx.conn())
            .await?;
        tx.commit().await?;
        assert_eq!(decisions, 0, "a try wrote a decision row");
        assert_eq!(chats, 0, "a try wrote a chat");
    }
    assert_eq!(
        fixture.usage_count("eval").await?,
        1,
        "try usage must be filed as eval"
    );
    assert_eq!(fixture.usage_count("decision").await?, 0);

    // Naming the default agent as the expectation stores `default`.
    let default_agent = fixture.default_agent_id().await?;
    let (status, created) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/tests",
        &owner.token,
        Some(json!({
            "messages": ["halo umum"],
            "expected": {"kind": "agent", "agentId": default_agent},
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created
            .pointer("/data/0/expected/kind")
            .and_then(Value::as_str),
        Some("default")
    );
    assert_eq!(
        created.pointer("/data/0/expected/agentId"),
        Some(&Value::Null)
    );

    // Duplicates: within a batch and against stored cases, case-insensitively after trimming.
    let (status, body) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/tests",
        &owner.token,
        Some(json!({"messages": ["Soal cuti?", "soal CUTI?"], "expected": {"kind": "agent", "agentId": hr.id}})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/tests",
        &owner.token,
        Some(json!({"messages": ["  HALO UMUM  "], "expected": {"kind": "default"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // L0 masking before storage: the address never lands in the case.
    let case = create_case(
        app,
        &owner.token,
        "hubungi budi@example.com soal cuti",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let stored = case
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        !stored.contains("budi@example.com"),
        "unmasked PII stored: {stored}"
    );
    let case_id = case
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    // Patch renames, delete removes the only copy.
    let (status, patched) = call_status(
        app,
        Method::PATCH,
        &format!("/v1/admin/routing/tests/{case_id}"),
        &owner.token,
        Some(json!({"message": "soal cuti tahunan"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(
        patched.pointer("/message").and_then(Value::as_str),
        Some("soal cuti tahunan")
    );
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/tests/{case_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/tests/{case_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn case_cap_is_enforced_at_two_hundred() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    {
        let mut tx = fixture
            .pool
            .begin_tenant(fixture.tenant, Some(owner.user_id))
            .await?;
        for index in 0..199 {
            sqlx::query(
                "INSERT INTO routing_test_cases (id, tenant_id, message, expected_kind, created_by) \
                 VALUES ($1, $2, $3, 'default', $4)",
            )
            .bind(Uuid::now_v7())
            .bind(fixture.tenant.as_uuid())
            .bind(format!("seeded message {index}"))
            .bind(owner.user_id.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }
    // 199 + 2 would cross the cap: the whole batch is refused.
    let (status, body) = call_status(
        &fixture.app,
        Method::POST,
        "/v1/admin/routing/tests",
        &owner.token,
        Some(json!({"messages": ["one more", "and another"], "expected": {"kind": "default"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // 199 + 1 fits.
    let (status, body) = call_status(
        &fixture.app,
        Method::POST,
        "/v1/admin/routing/tests",
        &owner.token,
        Some(json!({"messages": ["one more"], "expected": {"kind": "default"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Ok(())
}

#[tokio::test]
async fn concurrent_run_starts_admit_exactly_one_and_the_run_finishes() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = fixture.app.clone();
    let hr = create_agent(
        &app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    create_case(
        &app,
        &owner.token,
        "soal cuti",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    create_case(&app, &owner.token, "halo umum", json!({"kind": "default"})).await?;

    // Two simultaneous starts: exactly one 202, the other 409 routing_run_active.
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let app = app.clone();
        let token = owner.token.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            call_status(
                &app,
                Method::POST,
                "/v1/admin/routing/runs",
                &token,
                Some(json!({})),
            )
            .await
            .map_err(|error| error.to_string())
        }));
    }
    let mut statuses = Vec::new();
    let mut run_id = String::new();
    for handle in handles {
        let joined = handle
            .await
            .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
        let (status, body) = joined
            .map_err(|message| -> Box<dyn Error> { Box::new(std::io::Error::other(message)) })?;
        if status == StatusCode::ACCEPTED {
            run_id = body
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
        statuses.push(status);
    }
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(
        statuses,
        vec![StatusCode::ACCEPTED, StatusCode::CONFLICT],
        "concurrent starts admitted {statuses:?}"
    );
    assert!(!run_id.is_empty());

    // Execute the claimed job: first case routes to HR, second abstains to the default.
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    stub.enqueue_decision(&default_allow(), 0);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);

    let (status, run) = call_status(
        &app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{run_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(
        run.pointer("/status").and_then(Value::as_str),
        Some("passed"),
        "{run}"
    );
    assert_eq!(run.pointer("/passRate").and_then(Value::as_f64), Some(1.0));
    let results = run
        .pointer("/results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(results.len(), 2, "{run}");
    assert!(
        results
            .iter()
            .all(|r| r.pointer("/outcome").and_then(Value::as_str) == Some("passed")),
        "{results:?}"
    );

    // Stored results carry no message text.
    {
        let mut tx = fixture.pool.begin_tenant(fixture.tenant, None).await?;
        let blob: String =
            sqlx::query_scalar("SELECT results::text FROM routing_test_runs WHERE id = $1")
                .bind(Uuid::parse_str(&run_id)?)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        assert!(
            !blob.contains("soal cuti"),
            "message text in results: {blob}"
        );
        assert!(
            !blob.contains("halo umum"),
            "message text in results: {blob}"
        );
    }

    // The list shows the run without results; cancelling a finished run conflicts.
    let (status, list) = call_status(
        &app,
        Method::GET,
        "/v1/admin/routing/runs",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list.pointer("/data/0/results")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let (status, _) = call_status(
        &app,
        Method::POST,
        &format!("/v1/admin/routing/runs/{run_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn no_answer_is_never_a_pass_and_blocks_are_blocked() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;

    // A garbage decision answer against a default expectation: no_answer, not passed.
    create_case(app, &owner.token, "halo umum", json!({"kind": "default"})).await?;
    stub.enqueue_raw_decision("not json at all", 0);
    let (status, started) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let run_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    let (status, run) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{run_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(
        run.pointer("/passRate").and_then(Value::as_f64),
        Some(0.0),
        "{run}"
    );
    assert_eq!(
        run.pointer("/results/0/outcome").and_then(Value::as_str),
        Some("no_answer"),
        "{run}"
    );

    // Topic policy block (enforce): a try reports blocked with no pick.
    let policy = AiPolicy {
        topics: TopicPolicy {
            mode: GuardMode::Enforce,
            deny_topics: vec![DenyTopic {
                id: "competitor_pricing".to_owned(),
                description: "Competitor pricing.".to_owned(),
                examples: vec![],
            }],
            injection_check: true,
        },
        ..AiPolicy::default()
    };
    fixture.seed_policy(&policy).await?;
    stub.enqueue_decision(&blocking("deny_topic:competitor_pricing"), 0);
    let (status, tried) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "berapa harga kompetitor?"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(
        tried.pointer("/blocked").and_then(Value::as_bool),
        Some(true),
        "{tried}"
    );
    assert_eq!(tried.pointer("/pickedAgentId"), Some(&Value::Null));

    // L0 block: no decision call is made at all.
    let before = stub.decision_requests().len();
    let (status, tried) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "key sk-ABCDEFGHIJKLMNOPQRSTUVWX"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(
        tried.pointer("/blocked").and_then(Value::as_bool),
        Some(true),
        "{tried}"
    );
    assert_eq!(
        stub.decision_requests().len(),
        before,
        "L0-blocked try called the model"
    );
    Ok(())
}

/// A raw-TCP safety-model stub answering every prompt Unsafe/Violent, like `it_safety_model`.
async fn spawn_guard_stub() -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Some(request) = read_http_body(&mut stream).await else {
                continue;
            };
            let _ = request;
            let content = "Safety: Unsafe\nCategories: Violent";
            let payload = json!({"choices": [{"index": 0, "delta": {"content": content}}]});
            let sse = format!("data: {payload}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });
    Ok(format!("http://{addr}"))
}

#[tokio::test]
async fn a_safety_model_block_is_blocked_not_passed() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let mut policy = AiPolicy::default();
    for rule in &mut policy.safety.categories {
        if rule.category == agents_core::ai_policy::SafetyCategory::Violence {
            rule.mode = GuardMode::Enforce;
        }
    }
    fixture.seed_policy(&policy).await?;
    let guard_base = spawn_guard_stub().await?;
    let state = AppState {
        guard_platform: Some(Arc::new(
            agents_server::routes_workspace::safety_guard::GuardPlatformConfig {
                base_url: guard_base,
                model: "platform-qwen".to_owned(),
                api_key: String::new(),
                timeout: Duration::from_millis(1500),
            },
        )),
        ..fixture.state.clone()
    };
    let (app, _) = build_router_and_openapi(state);
    stub.enqueue_decision(&default_allow(), 0);
    let (status, tried) = call_status(
        &app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "halo"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(
        tried.pointer("/blocked").and_then(Value::as_bool),
        Some(true),
        "{tried}"
    );
    assert_eq!(tried.pointer("/pickedAgentId"), Some(&Value::Null));
    Ok(())
}

#[tokio::test]
async fn unavailable_and_pool_exclusions_never_pick_the_wrong_agent() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;

    // Non-routable and unpublished agents are outside the pool: an expectation of one is
    // `unavailable` with no model call.
    let hidden = create_agent(
        app,
        &owner.token,
        json!({"name": "Hidden desk", "systemPrompt": "secret", "routable": false}),
    )
    .await?;
    let draft = create_agent(
        app,
        &owner.token,
        json!({"name": "Draft desk", "systemPrompt": "draft", "status": "draft"}),
    )
    .await?;
    create_case(
        app,
        &owner.token,
        "soal tersembunyi",
        json!({"kind": "agent", "agentId": hidden.id}),
    )
    .await?;
    create_case(
        app,
        &owner.token,
        "soal draf",
        json!({"kind": "agent", "agentId": draft.id}),
    )
    .await?;
    // Seeding expectations resolved (and thereby created) the tenant's default agents.
    let default_agent = fixture.default_agent_id().await?;

    // The model naming either excluded agent (or another tenant's) must never route to it.
    let foreign = Uuid::now_v7();
    stub.enqueue_decision(&allow_naming(hidden.id, 0.99), 0);
    let (status, tried) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "soal tersembunyi"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(
        tried.pointer("/pickedAgentId").and_then(Value::as_str),
        Some(default_agent.to_string().as_str()),
        "{tried}"
    );
    stub.enqueue_decision(&allow_naming(foreign, 0.99), 0);
    let (status, tried) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "halo asing"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_ne!(
        tried.pointer("/pickedAgentId").and_then(Value::as_str),
        Some(foreign.to_string().as_str()),
        "{tried}"
    );

    // Run: both expectations are unavailable, no model call is made for them, pass rate null.
    let before = stub.decision_requests().len();
    let (status, started) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let run_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    assert_eq!(
        stub.decision_requests().len(),
        before,
        "unavailable cases called the model"
    );
    let (status, run) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{run_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run.pointer("/passRate"), Some(&Value::Null), "{run}");
    let outcomes: Vec<&str> = run
        .pointer("/results")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r.pointer("/outcome").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(outcomes, vec!["unavailable", "unavailable"], "{run}");
    Ok(())
}

#[tokio::test]
async fn an_expired_lease_or_a_cancel_during_the_run_writes_no_result() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    // Cancel during the run: the slow decision lets the owner cancel mid-flight; the finish
    // must leave the run cancelled with no results written over it.
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    create_case(app, &owner.token, "halo pelan", json!({"kind": "default"})).await?;
    let (status, started) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let run_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    stub.enqueue_decision(&default_allow(), 900);
    let state = fixture.state.clone();
    let tenant = fixture.tenant;
    let runner = tokio::spawn(async move {
        let _ = run_next_routing_job_in_tenant(&state, Some(tenant)).await;
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (status, cancelled) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/runs/{run_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    let _ = runner.await;
    let (status, run) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{run_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(
        run.pointer("/status").and_then(Value::as_str),
        Some("cancelled"),
        "{run}"
    );

    // Expired lease: expire the claimed job's lease while its slow case is in flight; the
    // fenced finish must write nothing (the run stays running, results stay empty).
    let (status, started) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let run_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    stub.enqueue_decision(&default_allow(), 900);
    let state = fixture.state.clone();
    let tenant = fixture.tenant;
    let runner = tokio::spawn(async move {
        let _ = run_next_routing_job_in_tenant(&state, Some(tenant)).await;
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    sqlx::query(
        "UPDATE jobs SET lease_until = now() - INTERVAL '1 minute' \
         WHERE kind = 'routing_test_run' AND status = 'running' AND tenant_id = $1",
    )
    .bind(fixture.tenant.as_uuid())
    .execute(fixture.pool.raw_pool())
    .await?;
    let _ = runner.await;
    let (status, run) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{run_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(
        run.pointer("/status").and_then(Value::as_str),
        Some("running"),
        "{run}"
    );
    assert_eq!(
        run.pointer("/results")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "{run}"
    );
    Ok(())
}

#[tokio::test]
async fn latest_case_result_comes_from_the_latest_finished_run() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    create_case(
        app,
        &owner.token,
        "soal cuti",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    stub.enqueue_decision(&allow_naming(hr.id, 0.88), 0);
    let (status, started) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/tests",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data/0/latestResult/outcome")
            .and_then(Value::as_str),
        Some("passed"),
        "{page}"
    );
    assert_eq!(
        page.pointer("/data/0/latestResult/pickedAgentName")
            .and_then(Value::as_str),
        Some("HR assistant"),
        "{page}"
    );
    assert_eq!(
        page.pointer("/data/0/expectedAgentName")
            .and_then(Value::as_str),
        Some("HR assistant"),
        "{page}"
    );
    Ok(())
}

#[tokio::test]
async fn tests_route_even_while_auto_is_off() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let hr = create_agent(
        &fixture.app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let mut policy = AiPolicy::default();
    policy.routing.auto_enabled = false;
    fixture.seed_policy(&policy).await?;
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    let (status, tried) = call_status(
        &fixture.app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "soal cuti"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(
        tried.pointer("/pickedAgentId").and_then(Value::as_str),
        Some(hr.id.to_string().as_str()),
        "{tried}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_keeps_the_last_result_and_an_edited_case_drops_it() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let case = create_case(
        app,
        &owner.token,
        "soal cuti",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let runs = "/v1/admin/routing/runs";
    let tests = "/v1/admin/routing/tests";
    stub.enqueue_decision(&allow_naming(hr.id, 0.88), 0);
    call_status(app, Method::POST, runs, &owner.token, Some(json!({}))).await?;
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    let (_, listed) = call_status(app, Method::GET, runs, &owner.token, None).await?;
    assert_eq!(
        listed
            .pointer("/data/0/answeredEngine")
            .and_then(Value::as_str),
        Some("llm"),
        "{listed}"
    );

    let (_, second) = call_status(app, Method::POST, runs, &owner.token, Some(json!({}))).await?;
    let second_id = second.get("id").and_then(Value::as_str).ok_or("run id")?;
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("{runs}/{second_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let (_, page) = call_status(app, Method::GET, tests, &owner.token, None).await?;
    assert_eq!(
        page.pointer("/data/0/latestResult/outcome")
            .and_then(Value::as_str),
        Some("passed"),
        "a cancelled run hid the last real result: {page}"
    );

    let case_id = case.get("id").and_then(Value::as_str).ok_or("case id")?;
    call_status(
        app,
        Method::PATCH,
        &format!("{tests}/{case_id}"),
        &owner.token,
        Some(json!({"expected": {"kind": "default"}})),
    )
    .await?;
    let (_, page) = call_status(app, Method::GET, tests, &owner.token, None).await?;
    assert_eq!(
        page.pointer("/data/0/latestResult"),
        Some(&Value::Null),
        "a result graded against the old expectation is still shown: {page}"
    );
    Ok(())
}
