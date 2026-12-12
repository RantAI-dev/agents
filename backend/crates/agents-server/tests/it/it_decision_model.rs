//! The second decision backend, end to end (`docs/design/decision-engine.md` §5.1).
//!
//! Two stub servers stand in for the outside world: the chat provider, which answers both the
//! language-model decision call and the chat turn, and the Decisions API, which answers typed
//! questions. A test therefore controls exactly which engine could have produced a route, and the
//! assertions are on the wire (what the decisions stub was sent, the `route` frame the client got)
//! and on the rows (`decision_events.engine`, `shadow_engine`, `agreed`, `usage_events`).
//!
//! Every case is a stub HTTP server on loopback: no real API is ever called.
use crate::common::*;

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, RouterEngine};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_workspace::decision_engine::DecisionModelPlatform;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The model the tenant picks in the "chosen model" test.
const TENANT_MODEL: &str = "cloudflare/clef-flash";

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Member {
    token: String,
}

struct Fixture {
    pool: DbPool,
    tenant: TenantId,
}

impl Fixture {
    async fn new(migrator_url: &str, app_url: &str) -> TestResult<Self> {
        let migrator = DbPool::connect(migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(app_url, 4).await?;
        let tenant = TenantId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Decision model')")
            .bind(tenant.as_uuid())
            .bind(format!("decision-model-{tenant}"))
            .execute(migrator.raw_pool())
            .await?;
        Ok(Self { pool, tenant })
    }

    async fn member(&self, label: &str) -> TestResult<Member> {
        let user = UserId::new();
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(user.as_uuid())
            .bind(format!("{label}-{user}@example.test"))
            .bind(label)
            .execute(self.pool.raw_pool())
            .await?;
        let mut tx = self.pool.begin_tenant(self.tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        let role = RbacStore::create_role(&mut tx, label, "Decision model test", &["*".to_owned()])
            .await?;
        RbacStore::assign_role(&mut tx, user, role, None).await?;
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
        Ok(Member { token })
    }

    /// The tenant policy a test wants, written as the admin route would write it.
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

    /// The decision rows this tenant wrote, newest last.
    async fn decision_rows(&self) -> TestResult<Vec<DecisionRow>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let rows: Vec<DecisionRow> = sqlx::query_as(
            "SELECT route_step, engine, model, shadow_engine, shadow_agent_id, \
                    shadow_latency_ms, agreed, prompt_rev \
             FROM decision_events ORDER BY created_at",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// `(catalog model, cost)` for every decision usage row.
    async fn decision_usage(&self) -> TestResult<Vec<(String, i64)>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT catalog_model, cost_micro_usd FROM usage_events \
             WHERE purpose = 'decision' ORDER BY catalog_model",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

#[derive(Debug, sqlx::FromRow)]
struct DecisionRow {
    route_step: Option<String>,
    engine: String,
    model: String,
    shadow_engine: Option<String>,
    shadow_agent_id: Option<Uuid>,
    shadow_latency_ms: Option<i32>,
    agreed: Option<bool>,
    prompt_rev: Option<String>,
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Chat {
    id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessage {
    role: String,
    routed_agent_id: Option<Uuid>,
    route_step: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChatDetail {
    messages: Vec<ChatMessage>,
}

#[derive(Debug, Deserialize)]
struct Agent {
    id: Uuid,
}

async fn create_chat(app: &Router, token: &str, body: Value) -> TestResult<Chat> {
    let res = app
        .clone()
        .oneshot(request_json(Method::POST, "/v1/chats", token, body)?)
        .await?;
    assert_eq!(
        res.status(),
        StatusCode::CREATED,
        "creating the chat failed"
    );
    body_json(res).await
}

async fn post_message(app: &Router, token: &str, chat: Uuid, body: Value) -> TestResult<String> {
    let res = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            token,
            body,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK, "posting the message failed");
    body_text(res).await
}

async fn chat_detail(app: &Router, token: &str, chat: Uuid) -> TestResult<ChatDetail> {
    let res = app
        .clone()
        .oneshot(request(Method::GET, &format!("/v1/chats/{chat}"), token)?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    body_json(res).await
}

async fn create_agent(app: &Router, token: &str, body: Value) -> TestResult<Agent> {
    let res = app
        .clone()
        .oneshot(request_json(Method::POST, "/v1/agents", token, body)?)
        .await?;
    let status = res.status();
    let body = body_json::<Value>(res).await?;
    assert_eq!(status, StatusCode::OK, "creating the agent failed: {body}");
    Ok(serde_json::from_value(body)?)
}

/// Reads one HTTP/1.1 request off a socket: the raw text, head and body.
async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 4096];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
        if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            break position.saturating_add(4);
        }
    };
    let length = std::str::from_utf8(buf.get(..header_end).unwrap_or(&[]))
        .ok()
        .and_then(|headers| {
            headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
        })
        .unwrap_or(0);
    while buf.len() < header_end.saturating_add(length) {
        let mut chunk = [0_u8; 4096];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The JSON body of a raw HTTP request. The stub answers questions about what it was *sent*, so it
/// has to read the body it received rather than only count calls.
fn request_body(raw: &str) -> Value {
    raw.find('{')
        .and_then(|start| serde_json::from_str(raw.get(start..).unwrap_or_default()).ok())
        .unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Stubs
// ---------------------------------------------------------------------------

/// The chat provider: streams the queued decision JSON when the request asks for a JSON response
/// format, and plain text otherwise.
struct ChatStub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<VecDeque<String>>>,
}

impl ChatStub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&requests);
        let decisions: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let queue = Arc::clone(&decisions);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(raw) = read_request(&mut stream).await else {
                    continue;
                };
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(raw.clone());
                }
                let is_decision = raw.contains("\"response_format\"");
                let payload = if is_decision {
                    queue
                        .lock()
                        .ok()
                        .and_then(|mut queue| queue.pop_front())
                        .unwrap_or_else(|| "{}".to_owned())
                } else {
                    "stub answer".to_owned()
                };
                let envelope = json!({"choices": [{"index": 0, "delta": {"content": payload}}]});
                let frame = format!("data: {envelope}\n\ndata: [DONE]\n\n");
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

    fn enqueue_decision(&self, value: &Value) {
        if let Ok(mut queue) = self.decisions.lock() {
            queue.push_back(value.to_string());
        }
    }

    fn all_requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .map(|bodies| bodies.clone())
            .unwrap_or_default()
    }

    /// The language-model decision calls, in order.
    fn decision_requests(&self) -> Vec<String> {
        self.all_requests()
            .into_iter()
            .filter(|body| body.contains("\"response_format\""))
            .collect()
    }
}

/// What the Decisions API stub should answer.
enum Reply {
    /// A fixed status and body.
    Fixed {
        status: u16,
        body: String,
        delay_ms: u64,
    },
    /// Pick the agent option whose criterion mentions this text, at this probability. Reading the
    /// *request* is what makes the assertion about the model's choice independent of the pool order.
    Pick { needle: String, probability: f64 },
}

/// The Decisions API and its model catalog, on one loopback server.
struct DecisionsStub {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
}

impl DecisionsStub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&requests);
        let replies: Arc<Mutex<VecDeque<Reply>>> = Arc::new(Mutex::new(VecDeque::new()));
        let queue = Arc::clone(&replies);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(raw) = read_request(&mut stream).await else {
                    continue;
                };
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(raw.clone());
                }
                let reply = queue.lock().ok().and_then(|mut queue| queue.pop_front());
                let (status, body, delay_ms) = match reply {
                    Some(Reply::Fixed {
                        status,
                        body,
                        delay_ms,
                    }) => (status, body, delay_ms),
                    Some(Reply::Pick {
                        needle,
                        probability,
                    }) => (200, pick(&raw, &needle, probability).to_string(), 0),
                    None => (200, "{}".to_owned(), 0),
                };
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                if stream.write_all(response.as_bytes()).await.is_ok() {
                    let _ = stream.flush().await;
                }
            }
        });
        Ok(Self {
            url: format!("http://{addr}/api/alpha/decisions"),
            requests,
            replies,
        })
    }

    /// The catalog path on the same origin, so one server answers both.
    fn catalog_url(&self) -> String {
        format!(
            "{}/api/v1/models?output_modalities=decisions",
            self.url.trim_end_matches("/api/alpha/decisions")
        )
    }

    fn enqueue(&self, status: u16, body: &Value) {
        self.enqueue_raw(status, &body.to_string());
    }

    fn enqueue_raw(&self, status: u16, body: &str) {
        if let Ok(mut queue) = self.replies.lock() {
            queue.push_back(Reply::Fixed {
                status,
                body: body.to_owned(),
                delay_ms: 0,
            });
        }
    }

    fn enqueue_pick(&self, needle: &str, probability: f64) {
        if let Ok(mut queue) = self.replies.lock() {
            queue.push_back(Reply::Pick {
                needle: needle.to_owned(),
                probability,
            });
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .map(|bodies| bodies.clone())
            .unwrap_or_default()
    }

    /// The decision calls, excluding catalog reads.
    fn decision_requests(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|body| body.contains("\"questions\""))
            .collect()
    }
}

/// Builds a Decisions API answer picking the agent option whose criterion mentions `needle`.
///
/// Fails closed on purpose: if no option matches, the body is a refusal, so a test that asked for a
/// route it did not get fails on the route rather than on a missing stub reply.
fn pick(raw: &str, needle: &str, probability: f64) -> Value {
    let body = request_body(raw);
    let criteria = body
        .pointer("/questions/agent/criteria")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let chosen = criteria.iter().find_map(|(key, criterion)| {
        criterion
            .as_str()
            .is_some_and(|text| text.contains(needle))
            .then(|| key.clone())
    });
    let Some(chosen) = chosen else {
        return json!({"answers": {"agent": {"type": "refusal"}}});
    };
    let mut probabilities = serde_json::Map::new();
    for key in criteria.keys() {
        let value = if *key == chosen {
            probability
        } else if criteria.len() > 1 {
            (1.0 - probability) / f64::from(u32::try_from(criteria.len() - 1).unwrap_or(1))
        } else {
            1.0
        };
        probabilities.insert(key.clone(), json!(value));
    }
    json!({
        "model": "typesafe/jev-1.14.0",
        "answers": {
            "agent": {
                "type": "choice",
                "choice": chosen,
                "confidence": probability,
                "probabilities": Value::Object(probabilities),
            }
        },
        "usage": {"input_tokens": 320, "output_tokens": 18, "cost": 0.00002}
    })
}

fn platform_for(stub: &DecisionsStub) -> Arc<DecisionModelPlatform> {
    Arc::new(DecisionModelPlatform {
        url: stub.url.clone(),
        model: "~typesafe/jev-latest".to_owned(),
        api_key: "decision-key".to_owned(),
        timeout: Duration::from_millis(1200),
        catalog_url: Some(stub.catalog_url()),
    })
}

fn app_for(
    fixture: &Fixture,
    chat: &ChatStub,
    decision_model: Option<Arc<DecisionModelPlatform>>,
) -> Router {
    let (app, _) = build_router_and_openapi(AppState {
        db: Some(fixture.pool.clone()),
        llm_base_url: Some(Arc::from(chat.base_url.as_str())),
        llm_default_model: Arc::from("stub-model"),
        decision_model,
        ..AppState::default()
    });
    app
}

// ---------------------------------------------------------------------------
// Decision answers
// ---------------------------------------------------------------------------

/// An agent-picking answer from the language model.
fn llm_naming(agent: Uuid, confidence: f64) -> Value {
    json!({
        "standaloneQuery": "standalone",
        "route": {
            "candidates": [{"agent": agent.to_string(), "confidence": confidence}],
            "switch": true
        },
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
}

/// A language-model answer that routes to nobody in particular.
fn llm_default() -> Value {
    json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
}

fn decision_refusal() -> Value {
    json!({
        "answers": {
            "agent": {"type": "refusal"},
            "injection": {"type": "refusal"}
        }
    })
}

/// A policy on the engine the test names; `None` is the shipped "automatic".
fn policy_on(engine: Option<RouterEngine>) -> AiPolicy {
    let mut policy = AiPolicy::default();
    policy.routing.engine = engine;
    policy
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// With a key configured, `engine = null` is automatic and picks the decision model: the tenant gets
/// one the moment the operator sets a key, without re-saving its policy.
#[tokio::test]
async fn an_automatic_tenant_routes_on_the_decision_model() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let specialist = create_agent(
        &app,
        &owner.token,
        json!({
            "name": "Leave desk",
            "description": "Answers questions about leave and time off.",
            "systemPrompt": "You are SPECIALIST-B.",
            "routeExamples": ["Apa kebijakan cuti kita?"]
        }),
    )
    .await?;
    fixture.seed_policy(&policy_on(None)).await?;

    decisions.enqueue_pick("Leave desk", 0.93);
    // If the language model were used, it would route to nobody: an unmistakable miss.
    chat.enqueue_decision(&llm_default());

    let session = create_chat(&app, &owner.token, json!({"title": "Decision model"})).await?;
    let sse = post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "Apa kebijakan cuti kita?", "routing": "auto"}),
    )
    .await?;

    assert!(
        sse.contains("\"step\":\"decided\""),
        "the decision model's choice did not decide the turn: {sse}"
    );
    assert!(
        sse.contains(&format!("\"agent_id\":\"{}\"", specialist.id)),
        "the route frame named the wrong agent: {sse}"
    );
    assert!(
        chat.decision_requests().is_empty(),
        "the language-model decision call ran on an automatic tenant"
    );
    assert_eq!(
        decisions.decision_requests().len(),
        1,
        "expected exactly one decision-model call"
    );
    if let Some(request) = decisions.decision_requests().first() {
        // Ids never travel: only labelled options do.
        assert!(
            !request.contains(&specialist.id.to_string()),
            "an agent id reached the decision model: {request}"
        );
        assert!(request.contains("\"questions\""), "{request}");
        assert!(
            request.contains("\"model\":\"~typesafe/jev-latest\""),
            "{request}"
        );
    }

    let rows = fixture.decision_rows().await?;
    assert_eq!(rows.len(), 1);
    if let Some(row) = rows.first() {
        assert_eq!(row.route_step.as_deref(), Some("decided"));
        assert_eq!(row.engine, "decision_model");
        // The decision-model engine stamps the router-question revs (§3 provenance).
        let prompt_rev = row.prompt_rev.as_deref().unwrap_or_default();
        assert!(
            prompt_rev.contains("decision_agent_question@1"),
            "decision-model prompt_rev missing agent question: {prompt_rev}"
        );
        assert_eq!(row.shadow_engine, None, "compare is off by default");
        assert_eq!(row.agreed, None, "no comparison, so no agreement to record");
    }
    Ok(())
}

/// No key: automatic is the language model, so an on-prem deployment keeps working unchanged.
#[tokio::test]
async fn a_deployment_without_a_key_stays_on_the_language_model() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, None);

    let specialist = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    fixture.seed_policy(&policy_on(None)).await?;

    chat.enqueue_decision(&llm_naming(specialist.id, 0.95));
    let session = create_chat(&app, &owner.token, json!({"title": "No key"})).await?;
    let sse = post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "halo", "routing": "auto"}),
    )
    .await?;
    assert!(
        sse.contains(&format!("\"agent_id\":\"{}\"", specialist.id)),
        "the language model did not route: {sse}"
    );
    assert_eq!(chat.decision_requests().len(), 1);

    let rows = fixture.decision_rows().await?;
    assert_eq!(
        rows.first().map(|row| row.engine.as_str()),
        Some("llm"),
        "the row must name the engine that answered"
    );
    // The LLM engine stamps the router prompt rev (§3 provenance).
    assert_eq!(
        rows.first().and_then(|row| row.prompt_rev.as_deref()),
        Some("decision_system@1")
    );
    Ok(())
}

/// An admin can still pin the language model even when a key exists.
#[tokio::test]
async fn an_explicit_language_model_is_honoured_when_a_key_exists() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let specialist = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    fixture
        .seed_policy(&policy_on(Some(RouterEngine::Llm)))
        .await?;

    // The decisions stub would route somewhere else; it must not be asked at all.
    decisions.enqueue_pick("Leave desk", 0.99);
    chat.enqueue_decision(&llm_naming(specialist.id, 0.95));

    let session = create_chat(&app, &owner.token, json!({"title": "Pinned"})).await?;
    let sse = post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "halo", "routing": "auto"}),
    )
    .await?;
    assert!(
        sse.contains(&format!("\"agent_id\":\"{}\"", specialist.id)),
        "the pinned language model did not route: {sse}"
    );
    assert!(
        decisions.decision_requests().is_empty(),
        "a pinned language model still called the decision model"
    );

    let rows = fixture.decision_rows().await?;
    assert_eq!(rows.first().map(|row| row.engine.as_str()), Some("llm"));
    Ok(())
}

/// A decision model that errors must not lose the turn: it is retried once on the language model,
/// which then decides the route (§5.1).
#[tokio::test]
async fn a_failing_decision_model_falls_back_to_the_language_model() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let specialist = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    fixture
        .seed_policy(&policy_on(Some(RouterEngine::DecisionModel)))
        .await?;

    // A 500 from the decisions endpoint, and an answer from the language model behind it.
    decisions.enqueue_raw(500, "upstream exploded");
    chat.enqueue_decision(&llm_naming(specialist.id, 0.95));

    let session = create_chat(&app, &owner.token, json!({"title": "Broken"})).await?;
    let sse = post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "Apa kebijakan cuti kita?", "routing": "auto"}),
    )
    .await?;

    assert!(
        sse.contains("event: done"),
        "a failed decision model must not fail the turn: {sse}"
    );
    assert!(
        sse.contains(&format!("\"agent_id\":\"{}\"", specialist.id)),
        "the turn did not fall back to the language model: {sse}"
    );
    assert_eq!(chat.decision_requests().len(), 1, "the retry did not run");

    let rows = fixture.decision_rows().await?;
    let row = rows.first().ok_or("no decision row")?;
    // The row names the engine that answered, never the one that produced nothing.
    assert_eq!(row.engine, "llm");
    let nano = std::env::var("RANTAI_LLM_NANO_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "hy4-flash".to_owned());
    assert_eq!(row.model, nano);
    Ok(())
}

/// A refusal is not an answer: it takes the same fallback as a broken call.
#[tokio::test]
async fn a_refused_decision_falls_back_to_the_language_model() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let specialist = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    fixture
        .seed_policy(&policy_on(Some(RouterEngine::DecisionModel)))
        .await?;

    decisions.enqueue(200, &decision_refusal());
    chat.enqueue_decision(&llm_naming(specialist.id, 0.9));

    let session = create_chat(&app, &owner.token, json!({"title": "Refusal"})).await?;
    let sse = post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "halo", "routing": "auto"}),
    )
    .await?;
    assert!(
        sse.contains(&format!("\"agent_id\":\"{}\"", specialist.id)),
        "a refusal must not become a route of its own: {sse}"
    );
    assert_eq!(chat.decision_requests().len(), 1);

    let rows = fixture.decision_rows().await?;
    assert_eq!(rows.first().map(|row| row.engine.as_str()), Some("llm"));
    Ok(())
}

/// The history both engines read is the history the rules allow: earlier turns are masked like the
/// current one, and a refused turn's text is not replayed to either engine.
#[tokio::test]
async fn both_engines_get_masked_history_without_refused_turns() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    const NIK: &str = "3171011708450001";
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));
    let mut policy = policy_on(Some(RouterEngine::DecisionModel));
    policy.routing.compare = true;
    fixture.seed_policy(&policy).await?;

    let session = create_chat(&app, &owner.token, json!({"title": "History"})).await?;
    let turn = async |content: String| {
        post_message(
            &app,
            &owner.token,
            session.id,
            json!({"content": content, "routing": "auto"}),
        )
        .await
    };
    turn(format!("data pegawai dengan NIK {NIK}")).await?;
    let refused = turn("REFUSEDTURN sk-ABCDEFGHIJKLMNOPQRSTUVWX".to_owned()).await?;
    assert!(refused.contains("pii_input"), "{refused}");
    turn("siapa namanya?".to_owned()).await?;

    for (engine, sent) in [
        ("decision model", decisions.decision_requests()),
        ("language model", chat.decision_requests()),
    ] {
        let last = sent.last().ok_or("the engine was never asked")?;
        assert!(last.contains("siapa namanya?"), "{engine}: {last}");
        assert!(
            last.contains("data pegawai dengan NIK [NIK]"),
            "{engine} lost the earlier turn: {last}"
        );
        assert!(!last.contains(NIK), "{engine} got a raw NIK: {last}");
        assert!(
            !last.contains("REFUSEDTURN"),
            "{engine} got a refused turn: {last}"
        );
    }
    Ok(())
}

/// `routing.compare` runs both engines, records the comparison, and still routes on the primary.
#[tokio::test]
async fn a_comparison_is_recorded_and_never_changes_the_route() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let primary = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    // The shadow names this one instead, so the two engines disagree.
    let shadow_only = create_agent(
        &app,
        &owner.token,
        json!({"name": "Travel desk", "systemPrompt": "You are SPECIALIST-C."}),
    )
    .await?;
    let mut policy = policy_on(Some(RouterEngine::DecisionModel));
    policy.routing.compare = true;
    fixture.seed_policy(&policy).await?;

    decisions.enqueue_pick("Leave desk", 0.9);
    chat.enqueue_decision(&llm_naming(shadow_only.id, 0.97));

    let session = create_chat(&app, &owner.token, json!({"title": "Compare"})).await?;
    let sse = post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "Apa kebijakan cuti kita?", "routing": "auto"}),
    )
    .await?;
    assert!(sse.contains("event: done"), "{sse}");

    // The user-visible route is the primary's, whatever the shadow said.
    assert!(
        sse.contains(&format!("\"agent_id\":\"{}\"", primary.id)),
        "the primary engine's route was lost: {sse}"
    );
    let detail = chat_detail(&app, &owner.token, session.id).await?;
    let answer = detail
        .messages
        .iter()
        .find(|message| message.role == "assistant")
        .ok_or("no assistant message")?;
    assert_eq!(answer.route_step.as_deref(), Some("decided"));
    assert_eq!(answer.routed_agent_id, Some(primary.id));
    assert_ne!(
        answer.routed_agent_id,
        Some(shadow_only.id),
        "the shadow overrode the primary route"
    );

    assert_eq!(
        decisions.decision_requests().len(),
        1,
        "the primary engine did not run"
    );
    assert_eq!(
        chat.decision_requests().len(),
        1,
        "the comparison did not run"
    );

    let rows = fixture.decision_rows().await?;
    let row = rows.first().ok_or("no decision row")?;
    assert_eq!(row.engine, "decision_model");
    assert_eq!(row.shadow_engine.as_deref(), Some("llm"));
    assert_eq!(
        row.shadow_agent_id,
        Some(shadow_only.id),
        "the comparison's route was not recorded"
    );
    assert!(
        row.shadow_latency_ms.is_some_and(|latency| latency >= 0),
        "the comparison's latency was not recorded"
    );
    assert_eq!(row.agreed, Some(false));

    // Both calls are billed as `decision`, and the decision model's own price is kept.
    let usage = fixture.decision_usage().await?;
    assert_eq!(usage.len(), 2, "both engines must be billed: {usage:?}");
    let decision_cost = usage
        .iter()
        .find(|(model, _)| model.contains("jev"))
        .map(|(_, cost)| *cost);
    assert_eq!(
        decision_cost,
        Some(20),
        "the decision model's reported cost was not recorded: {usage:?}"
    );
    Ok(())
}

/// The comparison agrees when both engines name the same agent.
#[tokio::test]
async fn a_comparison_records_agreement_when_both_engines_pick_one_agent() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let only = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    let mut policy = policy_on(Some(RouterEngine::DecisionModel));
    policy.routing.compare = true;
    fixture.seed_policy(&policy).await?;

    decisions.enqueue_pick("Leave desk", 0.9);
    chat.enqueue_decision(&llm_naming(only.id, 0.95));

    let session = create_chat(&app, &owner.token, json!({"title": "Agree"})).await?;
    post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "halo", "routing": "auto"}),
    )
    .await?;

    let rows = fixture.decision_rows().await?;
    let row = rows.first().ok_or("no decision row")?;
    assert_eq!(
        row.agreed,
        Some(true),
        "the two engines named the same agent"
    );
    assert_eq!(row.shadow_agent_id, Some(only.id));
    Ok(())
}

/// The admin surface lists the models it can offer, and refuses a save naming one that is not there.
#[tokio::test]
async fn the_admin_lists_and_validates_decision_models() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    // One stub serves both the Decisions API and its catalog: the catalog reply comes first.
    decisions.enqueue(
        200,
        &json!({"data": [
            {"id": "~typesafe/jev-latest", "name": "TypeSafe: Jev", "pricing": {"prompt": "0.000042"}},
            {"id": TENANT_MODEL, "name": "Cloudflare: Clef Flash", "pricing": {"prompt": "0"}}
        ]}),
    );

    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/admin/ai-policy/decision-models",
            &owner.token,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let listing: Value = body_json(res).await?;
    assert_eq!(listing.pointer("/available"), Some(&json!(true)));
    assert_eq!(
        listing.pointer("/defaultModel").and_then(Value::as_str),
        Some("~typesafe/jev-latest")
    );
    let models = listing
        .pointer("/models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(models.len(), 2, "the catalog was not listed: {listing}");
    assert!(
        models.iter().any(|model| {
            model.get("id").and_then(Value::as_str) == Some(TENANT_MODEL)
                && model.get("promptPricePerMTok").and_then(Value::as_f64) == Some(0.0)
                && model.get("free").and_then(Value::as_bool) == Some(true)
        }),
        "the free model is missing: {listing}"
    );
    assert!(
        models.iter().any(|model| {
            model.get("id").and_then(Value::as_str) == Some("~typesafe/jev-latest")
                && model.get("promptPricePerMTok").and_then(Value::as_f64) == Some(42.0)
        }),
        "the priced model is wrong: {listing}"
    );

    // Positive control: a listed id saves, and comes back with the effective engine resolved.
    let mut chosen = policy_on(Some(RouterEngine::DecisionModel));
    chosen.routing.decision_model = Some(TENANT_MODEL.to_owned());
    let (status, body) = patch_policy(&app, &owner.token, &chosen, 0).await?;
    assert_eq!(status, StatusCode::OK, "a listed model was refused: {body}");
    assert_eq!(
        body.pointer("/policy/routing/decisionModel")
            .and_then(Value::as_str),
        Some(TENANT_MODEL)
    );
    assert_eq!(
        body.pointer("/effectiveEngine").and_then(Value::as_str),
        Some("decision_model")
    );

    // A model the catalog does not list is a field error on the model, not a generic 400.
    let mut invented = chosen.clone();
    invented.routing.decision_model = Some("made/up-model".to_owned());
    let (status, body) = patch_policy(&app, &owner.token, &invented, 1).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.pointer("/error/errors/0/field")
            .and_then(Value::as_str)
            .is_some_and(|field| field == "/policy/routing/decisionModel"),
        "the error must name the field: {body}"
    );
    Ok(())
}

/// An explicit decision-model engine on a deployment without a key is refused, and accepted once a
/// key exists: that is what stops an admin from saving a configuration that cannot run.
#[tokio::test]
async fn selecting_the_decision_model_needs_a_configured_key() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let without = app_for(&fixture, &chat, None);
    let pinned = policy_on(Some(RouterEngine::DecisionModel));

    let (status, body) = patch_policy(&without, &owner.token, &pinned, 0).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body.pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/policy/routing/engine"),
        "the error must name the engine field: {body}"
    );

    // Positive control: the same body on a deployment with a key is accepted.
    let with = app_for(&fixture, &chat, Some(platform_for(&decisions)));
    let (status, body) = patch_policy(&with, &owner.token, &pinned, 0).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body.pointer("/effectiveEngine").and_then(Value::as_str),
        Some("decision_model")
    );
    Ok(())
}

/// A policy stored before the second backend existed has no `engine`, `compare` or `decisionModel`
/// key at all. It must load, and it must mean "automatic".
#[tokio::test]
async fn a_policy_stored_before_the_second_backend_still_loads() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    let mut document = serde_json::to_value(AiPolicy::default())?;
    if let Some(routing) = document
        .pointer_mut("/routing")
        .and_then(|value| value.as_object_mut())
    {
        routing.remove("engine");
        routing.remove("compare");
        routing.remove("decisionModel");
    }
    let mut tx = fixture.pool.begin_tenant(fixture.tenant, None).await?;
    sqlx::query("INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1)")
        .bind(fixture.tenant.as_uuid())
        .bind(&document)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;

    let res = app
        .clone()
        .oneshot(request(Method::GET, "/v1/admin/ai-policy", &owner.token)?)
        .await?;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "an old stored policy must still serve"
    );
    let body: Value = body_json(res).await?;
    assert_eq!(body.pointer("/policy/routing/engine"), Some(&Value::Null));
    assert_eq!(body.pointer("/policy/routing/compare"), Some(&json!(false)));
    assert_eq!(
        body.pointer("/effectiveEngine").and_then(Value::as_str),
        Some("decision_model"),
        "an old policy means automatic, and a key is configured"
    );
    Ok(())
}

/// A tenant picks a model; the turn's request carries that id and the usage row names it.
#[tokio::test]
async fn a_turn_uses_the_model_the_tenant_chose() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are SPECIALIST-B."}),
    )
    .await?;
    let mut policy = policy_on(Some(RouterEngine::DecisionModel));
    policy.routing.decision_model = Some(TENANT_MODEL.to_owned());
    fixture.seed_policy(&policy).await?;

    decisions.enqueue_pick("Leave desk", 0.9);
    let session = create_chat(&app, &owner.token, json!({"title": "Chosen model"})).await?;
    post_message(
        &app,
        &owner.token,
        session.id,
        json!({"content": "halo", "routing": "auto"}),
    )
    .await?;

    let requests = decisions.decision_requests();
    let request = requests
        .first()
        .ok_or("the decision model was never called")?;
    assert!(
        request.contains(&format!("\"model\":\"{TENANT_MODEL}\"")),
        "the tenant's model id did not reach the provider: {request}"
    );

    let rows = fixture.decision_rows().await?;
    let row = rows.first().ok_or("no decision row")?;
    assert_eq!(row.engine, "decision_model");
    assert_eq!(row.model, TENANT_MODEL);
    assert_eq!(
        fixture.decision_usage().await?,
        vec![(TENANT_MODEL.to_owned(), 20)],
        "the usage row must name the model that ran"
    );
    Ok(())
}

/// When the catalog cannot be read at all, only the platform default (or the stored value) is
/// accepted: nothing else can be shown to exist.
#[tokio::test]
async fn an_unreadable_catalog_still_accepts_the_platform_default() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let chat = ChatStub::spawn().await?;
    let decisions = DecisionsStub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &chat, Some(platform_for(&decisions)));

    // A 503 from the catalog, once for the GET and once for each PATCH.
    for _ in 0..3 {
        decisions.enqueue_raw(503, "catalog down");
    }

    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/admin/ai-policy/decision-models",
            &owner.token,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let listing: Value = body_json(res).await?;
    assert_eq!(listing.pointer("/available"), Some(&json!(true)));
    let models = listing
        .pointer("/models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        models.len(),
        1,
        "an unreadable catalog falls back to the default model: {listing}"
    );
    assert_eq!(
        models
            .first()
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str),
        Some("~typesafe/jev-latest")
    );

    // The platform default is real even though the catalog is down.
    let mut defaulted = policy_on(Some(RouterEngine::DecisionModel));
    defaulted.routing.decision_model = Some("~typesafe/jev-latest".to_owned());
    let (status, body) = patch_policy(&app, &owner.token, &defaulted, 0).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Anything else cannot be shown to exist, so it is refused.
    let mut invented = defaulted.clone();
    invented.routing.decision_model = Some("made/up-model".to_owned());
    let (status, body) = patch_policy(&app, &owner.token, &invented, 1).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.pointer("/error/errors/0/field")
            .and_then(Value::as_str)
            .is_some_and(|field| field == "/policy/routing/decisionModel"),
        "the error must name the field: {body}"
    );
    Ok(())
}

/// The stub and the parser have to agree on one shape: this is that contract, without a database.
#[test]
fn the_stub_answer_is_the_shape_the_parser_reads() {
    let raw = "POST /api/alpha/decisions HTTP/1.1\r\ncontent-length: 2\r\n\r\n\
        {\"questions\":{\"agent\":{\"criteria\":{\"a1\":\"Leave desk\",\"a2\":\"Travel desk\",\"default\":\"none\"}}}}";
    let body = pick(raw, "Leave desk", 0.9);
    assert_eq!(
        body.pointer("/answers/agent/choice")
            .and_then(Value::as_str),
        Some("a1"),
        "the stub did not pick the named option: {body}"
    );

    let candidates = [
        agents_core::decision::Candidate {
            agent_id: agents_kernel::AgentId::new(),
            name: "Leave desk".to_owned(),
            description: String::new(),
            examples: Vec::new(),
            capabilities: String::new(),
            can_write: false,
            is_default: false,
        },
        agents_core::decision::Candidate {
            agent_id: agents_kernel::AgentId::new(),
            name: "Travel desk".to_owned(),
            description: String::new(),
            examples: Vec::new(),
            capabilities: String::new(),
            can_write: false,
            is_default: false,
        },
    ];
    let policy = AiPolicy::default();
    let request = agents_core::decision::build_decisions_request(
        &agents_core::decision::DecisionInput {
            candidates: &candidates,
            current_agent: None,
            history: &[],
            user_text: "halo",
            policy: &policy,
        },
        "~typesafe/jev-latest",
    );
    let decision = agents_core::decision::parse_decisions_response(
        &body,
        &request.options,
        None,
        &policy.topics,
    );
    assert!(
        decision.is_some(),
        "the parser must read the stub's answer: {body}"
    );
    assert_eq!(
        decision
            .as_ref()
            .and_then(|decision| decision.route.choices.first())
            .map(|choice| choice.confidence),
        Some(0.9)
    );
}

// ---------------------------------------------------------------------------
// Helpers that need the app
// ---------------------------------------------------------------------------

async fn patch_policy(
    app: &Router,
    token: &str,
    policy: &AiPolicy,
    expected_version: i32,
) -> TestResult<(StatusCode, Value)> {
    let res = app
        .clone()
        .oneshot(request_json(
            Method::PATCH,
            "/v1/admin/ai-policy",
            token,
            json!({"policy": policy, "expectedVersion": expected_version}),
        )?)
        .await?;
    let status = res.status();
    let body: Value = body_json(res).await?;
    Ok((status, body))
}
