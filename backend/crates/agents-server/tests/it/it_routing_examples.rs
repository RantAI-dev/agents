//! Routing examples end to end (`docs/design/routing-examples.md`): workspace examples kept apart
//! from the agent, merged into the cards the router reads, tenancy and permission negative
//! controls with the owner as positive control, the 8-example cap race fired concurrently, and
//! previews judged pairwise with a repeat rule. The stub streams every reply over several frames,
//! like a real provider, and answers decisions from a FIFO queue.

use crate::common::*;

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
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
        Ok(Self { pool, app, tenant })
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
async fn two_simultaneous_adds_at_seven_of_eight_admit_exactly_one() -> TestResult {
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

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for index in 0..2 {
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
    assert_eq!(results[0].0, StatusCode::CREATED, "{results:?}");
    assert_eq!(results[1].0, StatusCode::BAD_REQUEST, "{results:?}");
    assert_eq!(
        field_code(&results[1].1, "/agentId").as_deref(),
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
