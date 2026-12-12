//! Routing examples end to end (`docs/design/routing-examples.md`): workspace examples kept apart
//! from the agent, merged into the cards the router reads, tenancy and permission negative
//! controls with the owner as positive control, the 8-example cap race fired concurrently, and
//! previews judged pairwise with a repeat rule. The stub streams every reply over several frames,
//! like a real provider, answers decisions from a FIFO queue, and can script replies per message for
//! previews, whose cases run side by side.

use crate::common::*;

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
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
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Routing examples')")
            .bind(tenant.as_uuid())
            .bind(format!("routing-examples-{tenant}"))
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
                RbacStore::create_role(&mut tx, label, "Routing examples", &["*".to_owned()])
                    .await?;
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

    /// `(published_version_id, draft_revision)` plus the published card's example count.
    async fn agent_state(&self, agent_id: Uuid) -> TestResult<(Option<Uuid>, i32, i64)> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let row: (Option<Uuid>, i32, i64) = sqlx::query_as(
            "SELECT a.published_version_id, a.draft_revision, \
                    COALESCE((SELECT array_length(v.route_examples, 1)::bigint FROM agent_versions v \
                              WHERE v.tenant_id = a.tenant_id AND v.id = a.published_version_id), 0) \
             FROM agents a WHERE a.id = $1",
        )
        .bind(agent_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn audit_actions(&self) -> TestResult<Vec<String>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit_events WHERE action LIKE 'routing_example.%' ORDER BY occurred_at ASC, id ASC",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

// ---------------------------------------------------------------------------
// Stub LLM: decision replies from a queue, streamed over several frames
// ---------------------------------------------------------------------------

struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<Replies>>,
    scripted: Arc<Mutex<HashMap<String, Replies>>>,
    /// The most decision calls that were ever open at once.
    peak: Arc<AtomicUsize>,
}

/// Reply and delay in milliseconds, in the order they are served.
type Replies = VecDeque<(String, u64)>;

/// The scripted reply for the message this request asks about. The cards can carry the same text
/// as an example, but the message always comes last in the prompt, so the latest match wins.
fn scripted_reply(scripted: &Mutex<HashMap<String, Replies>>, body: &str) -> Option<(String, u64)> {
    let mut scripted = scripted.lock().ok()?;
    scripted
        .iter_mut()
        .filter_map(|(message, replies)| Some((body.rfind(message.as_str())?, replies)))
        .max_by_key(|(position, _)| *position)
        .and_then(|(_, replies)| replies.pop_front())
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&requests);
        let decisions: Arc<Mutex<Replies>> = Arc::new(Mutex::new(VecDeque::new()));
        let queue = Arc::clone(&decisions);
        let scripted: Arc<Mutex<HashMap<String, Replies>>> = Arc::new(Mutex::new(HashMap::new()));
        let script = Arc::clone(&scripted);
        let peak = Arc::new(AtomicUsize::new(0));
        let highest = Arc::clone(&peak);
        let open = Arc::new(AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let (sink, queue) = (Arc::clone(&sink), Arc::clone(&queue));
                let (script, highest) = (Arc::clone(&script), Arc::clone(&highest));
                let open = Arc::clone(&open);
                tokio::spawn(async move {
                    let Some(body) = read_http_body(&mut stream).await else {
                        return;
                    };
                    if let Ok(mut bodies) = sink.lock() {
                        bodies.push(body.clone());
                    }
                    let is_decision = body.contains("\"response_format\"");
                    let (payload, delay_ms) = if is_decision {
                        highest
                            .fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        scripted_reply(&script, &body)
                            .or_else(|| queue.lock().ok().and_then(|mut queue| queue.pop_front()))
                            .unwrap_or_else(|| ("{}".to_owned(), 0))
                    } else {
                        ("stub answer".to_owned(), 0)
                    };
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    if is_decision {
                        open.fetch_sub(1, Ordering::SeqCst);
                    }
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
                });
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            requests,
            decisions,
            scripted,
            peak,
        })
    }

    /// Replies for one message, in the order its sides are asked: before, after, repeats.
    fn script(&self, message: &str, replies: &[String], delay_ms: u64) {
        if let Ok(mut scripted) = self.scripted.lock() {
            scripted.insert(
                message.to_owned(),
                replies
                    .iter()
                    .map(|reply| (reply.clone(), delay_ms))
                    .collect(),
            );
        }
    }

    fn enqueue_decision(&self, value: &Value, delay_ms: u64) {
        if let Ok(mut queue) = self.decisions.lock() {
            queue.push_back((value.to_string(), delay_ms));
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

    fn last_decision_request(&self) -> String {
        self.decision_requests().pop().unwrap_or_default()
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

fn field_code(body: &Value, field: &str) -> Option<String> {
    body.pointer("/error/errors")
        .and_then(Value::as_array)
        .and_then(|errors| {
            errors
                .iter()
                .find(|error| error.pointer("/field").and_then(Value::as_str) == Some(field))
        })
        .and_then(|error| error.pointer("/code").and_then(Value::as_str))
        .map(str::to_owned)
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

async fn add_example(
    app: &Router,
    token: &str,
    agent_id: Uuid,
    text: &str,
) -> TestResult<(StatusCode, Value)> {
    call_status(
        app,
        Method::POST,
        "/v1/admin/routing/examples",
        token,
        Some(json!({"agentId": agent_id, "text": text})),
    )
    .await
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn examples_obey_permission_tenancy_and_publish_nothing() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let plain = fixture.member("plain", false).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({
            "name": "HR assistant",
            "systemPrompt": "You are HR.",
            "routeExamples": ["Kapan cuti diambil?"]
        }),
    )
    .await?;
    let before = fixture.agent_state(hr.id).await?;

    // Positive control: the owner adds, lists and sees the agent name.
    let (status, created) = add_example(app, &owner.token, hr.id, "Bon taksi diganti?").await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created.pointer("/agentName").and_then(Value::as_str),
        Some("HR assistant")
    );
    let example_id = created
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(!example_id.is_empty());
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/examples",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    // Duplicates against the workspace example and the owner's published example.
    let (status, body) = add_example(app, &owner.token, hr.id, "  bon TAKSI diganti? ").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(field_code(&body, "/text").as_deref(), Some("duplicate"));
    let (status, body) = add_example(app, &owner.token, hr.id, "kapan CUTI diambil?").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(field_code(&body, "/text").as_deref(), Some("duplicate"));

    // Text rules and target rules (the adds above resolved the default agents).
    let default_agent = fixture.default_agent_id().await?;
    for (text, code) in [
        ("   ".to_owned(), "required"),
        ("a\0b".to_owned(), "invalid_format"),
        ("x".repeat(201), "too_long"),
    ] {
        let (status, body) = add_example(app, &owner.token, hr.id, &text).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(field_code(&body, "/text").as_deref(), Some(code), "{body}");
    }
    let (status, body) = add_example(app, &owner.token, default_agent, "halo umum").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/agentId").as_deref(),
        Some("invalid_value")
    );
    let (status, body) = add_example(app, &owner.token, Uuid::now_v7(), "halo asing").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/agentId").as_deref(),
        Some("invalid_value")
    );

    // L0 masking before storage: the address never lands in the example.
    let (status, masked) = add_example(
        app,
        &owner.token,
        hr.id,
        "hubungi budi@example.com soal taksi",
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{masked}");
    let stored = masked
        .pointer("/text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        !stored.contains("budi@example.com"),
        "unmasked PII stored: {stored}"
    );
    let masked_id = masked
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/examples/{masked_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // A member without the AI-policy permission gets 403 on every admin route.
    for (method, path, body) in [
        (Method::GET, "/v1/admin/routing/examples".to_owned(), None),
        (
            Method::POST,
            "/v1/admin/routing/examples".to_owned(),
            Some(json!({"agentId": hr.id, "text": "soal lain"})),
        ),
        (
            Method::DELETE,
            format!("/v1/admin/routing/examples/{example_id}"),
            None,
        ),
    ] {
        let (status, parsed) = call_status(app, method.clone(), &path, &plain.token, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {parsed}");
        assert_eq!(
            parsed.pointer("/error/code").and_then(Value::as_str),
            Some("permission_denied"),
            "{method} {path}: {parsed}"
        );
    }

    // Tenant isolation: another tenant's owner sees an empty list, a 404 on delete, and an
    // invalid_value for this tenant's agent.
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let other_owner = other.member("other", true).await?;
    let (status, page) = call_status(
        &other.app,
        Method::GET,
        "/v1/admin/routing/examples",
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let (status, _) = call_status(
        &other.app,
        Method::DELETE,
        &format!("/v1/admin/routing/examples/{example_id}"),
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) =
        add_example(&other.app, &other_owner.token, hr.id, "lintas tenant").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/agentId").as_deref(),
        Some("invalid_value")
    );

    // Delete by the owner succeeds; a second delete is a 404. Nothing about the agent changed.
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/examples/{example_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/examples/{example_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        fixture.agent_state(hr.id).await?,
        before,
        "the agent itself changed"
    );
    assert_eq!(
        fixture.audit_actions().await?,
        vec![
            "routing_example.added".to_owned(),
            "routing_example.added".to_owned(),
            "routing_example.removed".to_owned(),
            "routing_example.removed".to_owned(),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_example_reaches_the_card_in_try_and_chat_and_removal_takes_it_back() -> TestResult {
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
    let marker = "BonTaksiMarkerZZ diganti kantor?";
    let (status, created) = add_example(app, &owner.token, hr.id, marker).await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let example_id = created
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    // Try reads the merged card.
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    let (status, tried) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "soal taksi bandara"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert!(
        stub.last_decision_request().contains(marker),
        "the example did not reach the Try card"
    );

    // Chat reads the same pool cards.
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    let (status, chat) = call_status(
        app,
        Method::POST,
        "/v1/chats",
        &owner.token,
        Some(json!({"title": "Auto"})),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{chat}");
    let chat_id = chat
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let res = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{chat_id}/messages"),
            &owner.token,
            json!({"content": "soal taksi bandara", "routing": "auto"}),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let _ = body_text(res).await?;
    assert!(
        stub.last_decision_request().contains(marker),
        "the example did not reach the chat card"
    );

    // Removal takes it back out of both cards.
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/examples/{example_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    let (status, _) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "soal taksi bandara"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !stub.last_decision_request().contains(marker),
        "a removed example still reached the card"
    );
    Ok(())
}

#[tokio::test]
async fn an_unusable_agents_example_never_reaches_another_admins_prompt() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let outsider = fixture.member("outsider", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let marker = "BonTaksiMarkerZZ diganti kantor?";
    let (status, created) = add_example(app, &owner.token, hr.id, marker).await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // The outsider admin cannot open HR (no grant): the example's agentName is null...
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/examples",
        &outsider.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data/0/agentName"),
        Some(&Value::Null),
        "{page}"
    );

    // ...and HR is not in their pool, so its card (and example) never reaches their prompt.
    stub.enqueue_decision(&default_allow(), 0);
    let (status, tried) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &outsider.token,
        Some(json!({"message": "soal taksi bandara"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{tried}");
    let prompt = stub.last_decision_request();
    assert!(
        !prompt.contains(marker),
        "another person's example leaked: {prompt}"
    );
    assert!(
        !prompt.contains("HR assistant"),
        "an unusable agent was named: {prompt}"
    );
    Ok(())
}

#[tokio::test]
async fn simultaneous_adds_at_seven_of_eight_admit_exactly_one() -> TestResult {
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
    for index in 0..7 {
        let (status, body) = add_example(
            &app,
            &owner.token,
            hr.id,
            &format!("contoh taksi nomor {index}"),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    // An insert needs this agent row, so holding it lets every add finish counting before any can
    // write. Without that the window is too small to hit, and the test passes with no guard.
    let mut holder = fixture
        .pool
        .begin_tenant(fixture.tenant, Some(owner.user_id))
        .await?;
    sqlx::query("SELECT id FROM agents WHERE id = $1 FOR UPDATE")
        .bind(hr.id)
        .execute(holder.conn())
        .await?;
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for index in 0..4 {
        let app = app.clone();
        let token = owner.token.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            add_example(
                &app,
                &token,
                hr.id,
                &format!("contoh balapan nomor {index}"),
            )
            .await
            .map_err(|error| error.to_string())
        }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    holder.commit().await?;
    let mut results = Vec::new();
    for handle in handles {
        let joined = handle
            .await
            .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
        results.push(
            joined.map_err(|message| -> Box<dyn Error> {
                Box::new(std::io::Error::other(message))
            })?,
        );
    }
    results.sort_by_key(|(status, _)| status.as_u16());
    let created = results
        .iter()
        .filter(|(status, _)| *status == StatusCode::CREATED)
        .count();
    assert_eq!(created, 1, "{results:?}");
    let rejected = results
        .iter()
        .find(|(status, _)| *status == StatusCode::BAD_REQUEST)
        .ok_or("no rejected add")?;
    assert_eq!(
        field_code(&rejected.1, "/agentId").as_deref(),
        Some("too_many")
    );

    let (status, page) = call_status(
        &app,
        Method::GET,
        "/v1/admin/routing/examples",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(8),
        "{page}"
    );
    Ok(())
}

#[tokio::test]
async fn default_agent_choices_match_what_the_policy_save_accepts() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let plain = fixture.member("plain", false).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    // Any pool read resolves (and seeds) the default agents.
    let (status, _) = add_example(app, &owner.token, hr.id, "Bon taksi diganti?").await?;
    assert_eq!(status, StatusCode::CREATED);
    let just_chat = fixture.default_agent_id().await?;

    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/ai-policy/default-agents",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let ids: Vec<String> = page
        .pointer("/data")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.pointer("/id").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    assert!(
        ids.iter().any(|id| id == &just_chat.to_string()),
        "the seeded default agent is missing: {page}"
    );
    assert!(
        !ids.iter().any(|id| id == &hr.id.to_string()),
        "a user-granted agent the save would reject is offered: {page}"
    );

    // Granted to the whole tenant, the same agent becomes acceptable and appears.
    {
        let mut tx = fixture
            .pool
            .begin_tenant(fixture.tenant, Some(owner.user_id))
            .await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "agent",
            hr.id,
            agents_db::rbac::PrincipalKind::Tenant,
            fixture.tenant.as_uuid(),
            agents_db::rbac::AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
    }
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/ai-policy/default-agents",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .is_some_and(|rows| rows
                .iter()
                .any(|row| row.pointer("/id").and_then(Value::as_str)
                    == Some(hr.id.to_string().as_str()))),
        "the tenant-wide agent is missing: {page}"
    );

    // Permission and tenancy.
    let (status, body) = call_status(
        app,
        Method::GET,
        "/v1/admin/ai-policy/default-agents",
        &plain.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let other_owner = other.member("other", true).await?;
    let (status, page) = call_status(
        &other.app,
        Method::GET,
        "/v1/admin/ai-policy/default-agents",
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let leaked = page
        .pointer("/data")
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            rows.iter().any(|row| {
                matches!(
                    row.pointer("/id").and_then(Value::as_str),
                    Some(id) if id == hr.id.to_string().as_str() || id == just_chat.to_string().as_str()
                )
            })
        });
    assert!(!leaked, "another tenant's default choices leaked: {page}");
    Ok(())
}

#[tokio::test]
async fn only_an_agent_editor_can_read_its_routing_examples() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let outsider = fixture.member("outsider", true).await?;
    let plain = fixture.member("plain", false).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let (status, created) = add_example(app, &owner.token, hr.id, "Bon taksi diganti?").await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let example_id = created
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let path = format!("/v1/agents/{}/routing-examples", hr.id);

    // Positive control: the agent's owner (its editor) sees what was added.
    let (status, page) = call_status(app, Method::GET, &path, &owner.token, None).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data/0/text").and_then(Value::as_str),
        Some("Bon taksi diganti?")
    );
    assert_eq!(
        page.pointer("/data/0/id").and_then(Value::as_str),
        Some(example_id.as_str())
    );

    // An admin who cannot edit this agent, a plain member, and another tenant's owner cannot.
    for (label, token, router) in [
        ("outsider admin", outsider.token.as_str(), app),
        ("plain member", plain.token.as_str(), app),
    ] {
        let (status, body) = call_status(router, Method::GET, &path, token, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{label}: {body}");
    }
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let other_owner = other.member("other", true).await?;
    let (status, body) =
        call_status(&other.app, Method::GET, &path, &other_owner.token, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-tenant: {body}");

    // After removal the editor sees an empty list.
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/examples/{example_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, page) = call_status(app, Method::GET, &path, &owner.token, None).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    Ok(())
}

async fn start_preview(
    app: &Router,
    token: &str,
    agent_id: Uuid,
    text: &str,
    source_case_id: Option<Uuid>,
) -> TestResult<(StatusCode, Value)> {
    let body = match source_case_id {
        Some(source_case_id) => {
            json!({"agentId": agent_id, "text": text, "sourceCaseId": source_case_id})
        }
        None => json!({"agentId": agent_id, "text": text}),
    };
    call_status(
        app,
        Method::POST,
        "/v1/admin/routing/previews",
        token,
        Some(body),
    )
    .await
}

fn case_id_of(case: &Value) -> TestResult<Uuid> {
    Ok(Uuid::parse_str(
        case.pointer("/id")
            .and_then(Value::as_str)
            .ok_or("case id")?,
    )?)
}

#[tokio::test]
async fn a_preview_judges_pairs_writes_no_example_and_stays_out_of_runs() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let plain = fixture.member("plain", false).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let source_text = "Bon taksi dari bandara diganti kantor nggak?";
    let source = create_case(
        app,
        &owner.token,
        source_text,
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let source_id = case_id_of(&source)?;
    let fixable = create_case(
        app,
        &owner.token,
        "Soal cuti tahunan?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let fixable_id = case_id_of(&fixable)?;
    create_case(app, &owner.token, "Halo umum", json!({"kind": "default"})).await?;
    create_case(
        app,
        &owner.token,
        "Soal lembur?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;

    // Validation, as for an add.
    let (status, body) = start_preview(app, &owner.token, hr.id, "   ", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(field_code(&body, "/text").as_deref(), Some("required"));
    let (status, body) =
        start_preview(app, &owner.token, hr.id, source_text, Some(Uuid::now_v7())).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/sourceCaseId").as_deref(),
        Some("invalid_value")
    );
    let default_agent = fixture.default_agent_id().await?;
    let (status, body) =
        start_preview(app, &owner.token, default_agent, "halo umum baru", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/agentId").as_deref(),
        Some("invalid_value")
    );

    // Permission on every preview route.
    let (status, _) = start_preview(app, &plain.token, hr.id, source_text, Some(source_id)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, started) =
        start_preview(app, &owner.token, hr.id, source_text, Some(source_id)).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(
        started.pointer("/status").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(started.pointer("/summary"), Some(&Value::Null));
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(!preview_id.is_empty());

    // One active at a time, shared with runs in both directions.
    let (status, body) = start_preview(app, &owner.token, hr.id, "teks lain", None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("routing_run_active")
    );
    let (status, _) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &plain.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &plain.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let wrong = default_allow().to_string();
    let right = allow_naming(hr.id, 0.9).to_string();
    let flip = [wrong.clone(), right.clone()];
    stub.script(source_text, &flip, 50);
    stub.script("Soal cuti tahunan?", &[flip.clone(), flip].concat(), 50);
    stub.script("Halo umum", &[wrong.clone(), wrong.clone()], 50);
    stub.script("Soal lembur?", &[wrong.clone(), wrong], 50);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);

    let peak = stub.peak.load(Ordering::SeqCst);
    assert!(
        (2..=4).contains(&peak),
        "cases ran {peak} at a time; a long suite needs them side by side, at most four"
    );
    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/agentId").and_then(Value::as_str),
        Some(hr.id.to_string().as_str())
    );
    assert_eq!(
        preview.pointer("/agentName").and_then(Value::as_str),
        Some("HR assistant")
    );
    assert_eq!(
        preview.pointer("/answeredEngine").and_then(Value::as_str),
        Some("llm")
    );
    let summary = preview.pointer("/summary").ok_or("summary missing")?;
    assert_eq!(
        summary.pointer("/checked").and_then(Value::as_i64),
        Some(3),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/fixed").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/broken").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/stillWrong").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/silent").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/unavailable").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/source/before/outcome")
            .and_then(Value::as_str),
        Some("wrong_agent"),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/source/after/outcome")
            .and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    let changes = preview
        .pointer("/changes")
        .and_then(Value::as_array)
        .ok_or("changes missing")?;
    assert_eq!(changes.len(), 1, "{preview}");
    let change = changes.first().ok_or("change missing")?;
    assert_eq!(
        change.pointer("/caseId").and_then(Value::as_str),
        Some(fixable_id.to_string().as_str())
    );
    assert_eq!(
        change.pointer("/kind").and_then(Value::as_str),
        Some("fixed")
    );

    // A preview writes no example and changes no live card.
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/examples",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "{page}"
    );
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    let (status, _) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "pesan lain sama sekali"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !stub.last_decision_request().contains(source_text),
        "a previewed example reached the live card"
    );

    // It is invisible as a run: list, detail, latest case results and run-cancel all miss it.
    let (status, runs) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/runs",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{runs}");
    assert_eq!(
        runs.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "{runs}"
    );
    let (status, _) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/runs/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/tests",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let latest = page
        .pointer("/data")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .all(|row| row.pointer("/latestResult") == Some(&Value::Null))
        })
        .unwrap_or(false);
    assert!(latest, "a preview became a case's latest result: {page}");

    // Tenant isolation on the preview itself.
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let other_owner = other.member("other", true).await?;
    let (status, _) = call_status(
        &other.app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_change_must_repeat_and_silence_is_never_broken() -> TestResult {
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
    let flaky = create_case(
        app,
        &owner.token,
        "Soal yang berfluktuasi?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let flaky_id = case_id_of(&flaky)?;
    let silent = create_case(
        app,
        &owner.token,
        "Soal yang sunyi?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let silent_id = case_id_of(&silent)?;
    let breakable = create_case(
        app,
        &owner.token,
        "Soal yang rusak?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let breakable_id = case_id_of(&breakable)?;

    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let wrong = default_allow().to_string();
    let right = allow_naming(hr.id, 0.9).to_string();
    let silence = "not json at all".to_owned();
    // Wrong -> right, but asked again the old cards are right too, so no fix is reported.
    stub.script(
        "Soal yang berfluktuasi?",
        &[wrong.clone(), right.clone(), right.clone(), right.clone()],
        0,
    );
    stub.script("Soal yang sunyi?", &[right.clone(), silence], 0);
    // Right -> wrong, and asked again it is still so.
    let flip = [right, wrong];
    stub.script("Soal yang rusak?", &[flip.clone(), flip].concat(), 0);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);

    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("failed"),
        "{preview}"
    );
    let summary = preview.pointer("/summary").ok_or("summary missing")?;
    assert_eq!(
        summary.pointer("/checked").and_then(Value::as_i64),
        Some(2),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/fixed").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/broken").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/silent").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    let changes = preview
        .pointer("/changes")
        .and_then(Value::as_array)
        .ok_or("changes missing")?;
    assert_eq!(changes.len(), 1, "{preview}");
    let change = changes.first().ok_or("change missing")?;
    let changed_case = change.pointer("/caseId").and_then(Value::as_str);
    assert_eq!(
        changed_case,
        Some(breakable_id.to_string().as_str()),
        "{preview}"
    );
    assert_ne!(
        changed_case,
        Some(flaky_id.to_string().as_str()),
        "{preview}"
    );
    assert_ne!(
        changed_case,
        Some(silent_id.to_string().as_str()),
        "{preview}"
    );
    Ok(())
}

#[tokio::test]
async fn a_source_only_preview_passes_with_zero_checked() -> TestResult {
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
    let source = create_case(
        app,
        &owner.token,
        "Bon taksi diganti?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let source_id = case_id_of(&source)?;
    let (status, started) = start_preview(
        app,
        &owner.token,
        hr.id,
        "Bon taksi diganti?",
        Some(source_id),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    stub.enqueue_decision(&default_allow(), 0);
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/summary/checked").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/source/after/outcome")
            .and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unavailable_only_preview_errors_with_a_null_code() -> TestResult {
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
    let hidden = create_agent(
        app,
        &owner.token,
        json!({"name": "Hidden desk", "systemPrompt": "secret", "routable": false}),
    )
    .await?;
    create_case(
        app,
        &owner.token,
        "Soal tersembunyi?",
        json!({"kind": "agent", "agentId": hidden.id}),
    )
    .await?;
    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let before = stub.decision_requests().len();
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    assert_eq!(
        stub.decision_requests().len(),
        before,
        "an unavailable case called the model"
    );
    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("error"),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/errorCode"),
        Some(&Value::Null),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/summary/unavailable")
            .and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/summary/checked").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_a_preview_and_preview_retention_stay_apart_from_runs() -> TestResult {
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
    create_case(app, &owner.token, "Halo umum", json!({"kind": "default"})).await?;

    // Cancel a queued preview; a second cancel conflicts; the run routes miss it entirely.
    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (status, cancelled) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(
        cancelled.pointer("/status").and_then(Value::as_str),
        Some("cancelled")
    );
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, started_run) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started_run}");
    let run_id = started_run
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{run_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/runs/{run_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    // Retention: seed 21 finished runs and 6 finished previews; a read prunes runs to 20
    // and previews to their own 5, never eating each other's rows.
    {
        let mut tx = fixture
            .pool
            .begin_tenant(fixture.tenant, Some(owner.user_id))
            .await?;
        for index in 0..21 {
            sqlx::query(
                "INSERT INTO routing_test_runs (id, tenant_id, status, policy_version, finished_at, created_by) \
                 VALUES ($1, $2, 'passed', 1, now() - ($3 || ' seconds')::interval, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(fixture.tenant.as_uuid())
            .bind((30 - index).to_string())
            .bind(owner.user_id.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        for index in 0..6 {
            sqlx::query(
                "INSERT INTO routing_test_runs \
                   (id, tenant_id, status, policy_version, proposal_agent_id, proposal_text, finished_at, created_by) \
                 VALUES ($1, $2, 'passed', 1, $3, $4, now() - ($5 || ' seconds')::interval, $6)",
            )
            .bind(Uuid::now_v7())
            .bind(fixture.tenant.as_uuid())
            .bind(hr.id)
            .bind(format!("seeded proposal {index}"))
            .bind((30 - index).to_string())
            .bind(owner.user_id.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }
    let (status, runs) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/runs",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{runs}");
    assert_eq!(
        runs.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(20),
        "{runs}"
    );
    {
        let mut tx = fixture.pool.begin_tenant(fixture.tenant, None).await?;
        let previews: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM routing_test_runs \
             WHERE proposal_agent_id IS NOT NULL \
               AND status IN ('passed', 'failed', 'error', 'cancelled')",
        )
        .fetch_one(tx.conn())
        .await?;
        let runs_count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM routing_test_runs \
             WHERE proposal_agent_id IS NULL \
               AND status IN ('passed', 'failed', 'error', 'cancelled')",
        )
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(previews, 5, "finished previews were not pruned to five");
        assert_eq!(runs_count, 20, "finished runs were not pruned to twenty");
    }
    Ok(())
}
