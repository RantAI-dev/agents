//! Prompt registry, end to end (`docs/design/prompt-registry.md` §4, §6).
//!
//! A stub LLM answers every call, so the assertions are on the wire and on the rows:
//! `chat_runs.prompt_revs` is stamped for a model turn and NULL for echo/refused turns, the
//! agent-test stream carries the revs in its first event, a custom agent cannot pose as a
//! seeded default (`default:` purpose rejected on create and update), and the agent DTO
//! exposes `usesDefaultPrompt` with reset-to-default going through the normal update.
use crate::common::*;

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_core::ai_policy::{AiPolicy, DenyTopic, GuardMode};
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

fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

struct Stub {
    base_url: String,
    decisions: Arc<Mutex<VecDeque<String>>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let decisions: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let queue = Arc::clone(&decisions);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let Some(body) = read_http_body(&mut stream).await else {
                    continue;
                };
                let frame = if body.contains("\"response_format\"") {
                    let payload = queue
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(default_decision);
                    sse_text(&payload)
                } else {
                    sse_text("stub answer")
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
            decisions,
        })
    }

    fn enqueue_decision(&self, payload: &Value) -> TestResult<()> {
        let mut queue = self.decisions.lock().map_err(|_| "decision queue lock")?;
        queue.push_back(payload.to_string());
        Ok(())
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
    pool: DbPool,
    tenant: TenantId,
    user: UserId,
    token: String,
    stub: Stub,
    app: Router,
}

async fn fixture() -> TestResult<Option<Fixture>> {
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
    let tenant = TenantId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Prompt Registry')")
        .bind(tenant.as_uuid())
        .bind(format!("prompt-registry-{tenant}"))
        .execute(migrator.raw_pool())
        .await?;
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Registry Admin')")
        .bind(user.as_uuid())
        .bind(format!("registry-admin-{user}@example.test"))
        .execute(pool.raw_pool())
        .await?;
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, 'admin', 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    let role = RbacStore::create_role(
        &mut tx,
        "registry-admin",
        "Prompt registry test",
        &["*".to_owned()],
    )
    .await?;
    RbacStore::assign_role(&mut tx, user, role, None).await?;
    tx.commit().await?;
    let token = token(&pool, tenant, user).await?;
    let stub = Stub::spawn().await?;
    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(stub.base_url.as_str())),
        llm_default_model: Arc::from("stub-model"),
        ..AppState::default()
    });
    Ok(Some(Fixture {
        pool,
        tenant,
        user,
        token,
        stub,
        app,
    }))
}

async fn create_chat(app: &Router, token: &str, title: &str) -> TestResult<Uuid> {
    let chat = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        token,
        Some(json!({"title": title})),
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
    Ok(String::from_utf8(
        res.into_body().collect().await?.to_bytes().to_vec(),
    )?)
}

async fn latest_run_revs(fixture: &Fixture) -> TestResult<Option<String>> {
    let mut tx = fixture
        .pool
        .begin_tenant(fixture.tenant, Some(fixture.user))
        .await?;
    let revs: Option<String> = sqlx::query_scalar(
        "SELECT prompt_revs FROM chat_runs ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(tx.conn())
    .await?
    .flatten();
    tx.commit().await?;
    Ok(revs)
}

async fn latest_decision_rev(fixture: &Fixture) -> TestResult<Option<String>> {
    let mut tx = fixture
        .pool
        .begin_tenant(fixture.tenant, Some(fixture.user))
        .await?;
    let rev: Option<String> = sqlx::query_scalar(
        "SELECT prompt_rev FROM decision_events ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(tx.conn())
    .await?
    .flatten();
    tx.commit().await?;
    Ok(rev)
}

#[tokio::test]
async fn default_purpose_is_rejected_and_default_prompt_dto_and_reset_work() -> TestResult {
    let Some(fixture) = fixture().await? else {
        return Ok(());
    };
    let app = &fixture.app;
    let token = &fixture.token;

    // Create: a custom agent cannot pose as a seeded default (§4).
    let res = call(
        app,
        Method::POST,
        "/v1/agents",
        token,
        Some(json!({
            "name": "Poser",
            "intendedPurpose": "default:just-chat",
            "systemPrompt": "mine"
        })),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        text.contains("/intendedPurpose"),
        "field error missing: {text}"
    );
    assert!(text.contains("default:"), "message missing: {text}");

    // Create a plain custom agent, then try to re-badge it on update.
    let agent = json_expect(
        app,
        Method::POST,
        "/v1/agents",
        token,
        Some(json!({"name": "Custom One", "systemPrompt": "hello"})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        agent.get("usesDefaultPrompt"),
        Some(&json!(false)),
        "{agent}"
    );
    let agent_id: Uuid = serde_json::from_value(agent.get("id").cloned().ok_or("agent id")?)?;
    let res = call(
        app,
        Method::PATCH,
        &format!("/v1/agents/{agent_id}"),
        token,
        Some(json!({"intendedPurpose": "default:knowledge-chat"})),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        text.contains("/intendedPurpose"),
        "update field error missing: {text}"
    );

    // The seeded Just Chat reports the registry prompt; editing flips the flag, and clearing
    // the prompt through the ordinary update (publish) resets it.
    let list = json_expect(app, Method::GET, "/v1/agents", token, None, StatusCode::OK).await?;
    let just_chat = list
        .get("data")
        .and_then(Value::as_array)
        .and_then(|agents| {
            agents.iter().find(|agent| {
                agent.get("intendedPurpose").and_then(Value::as_str) == Some("default:just-chat")
            })
        })
        .ok_or("seeded Just Chat missing from list")?;
    assert_eq!(
        just_chat.get("usesDefaultPrompt"),
        Some(&json!(true)),
        "{just_chat}"
    );
    assert_eq!(
        just_chat.get("systemPrompt"),
        Some(&json!("")),
        "{just_chat}"
    );
    let just_id: Uuid = serde_json::from_value(just_chat.get("id").cloned().ok_or("just id")?)?;

    let edited = json_expect(
        app,
        Method::PATCH,
        &format!("/v1/agents/{just_id}"),
        token,
        Some(json!({"systemPrompt": "My own words.", "publish": true})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        edited.get("usesDefaultPrompt"),
        Some(&json!(false)),
        "{edited}"
    );

    // Reset to default: the existing update path with an empty prompt, published.
    let reset = json_expect(
        app,
        Method::PATCH,
        &format!("/v1/agents/{just_id}"),
        token,
        Some(json!({"systemPrompt": "", "publish": true})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        reset.get("usesDefaultPrompt"),
        Some(&json!(true)),
        "{reset}"
    );
    assert_eq!(reset.get("systemPrompt"), Some(&json!("")), "{reset}");
    Ok(())
}

#[tokio::test]
async fn provenance_is_stamped_for_model_turns_and_null_for_echo_turns() -> TestResult {
    let Some(fixture) = fixture().await? else {
        return Ok(());
    };
    let app = &fixture.app;
    let token = &fixture.token;

    // A model turn (Auto routing asks the LLM router, then the answer model runs):
    // chat_runs carries the composed revs incl. tool_loop, decision_events the router rev.
    let chat = create_chat(app, token, "Provenance").await?;
    fixture.stub.enqueue_decision(&json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    }))?;
    let sse = post_message(
        app,
        token,
        chat,
        json!({"content": "hello there", "routing": "auto"}),
    )
    .await?;
    assert!(sse.contains("event: done"), "{sse}");
    let revs = latest_run_revs(&fixture)
        .await?
        .ok_or("model turn left prompt_revs NULL")?;
    for needle in [
        "platform_rules@1",
        "default_style@1",
        "artifact_contract@1",
        "canvas_craft@1",
        "art_direction@2",
        "tool_loop@1",
    ] {
        assert!(revs.contains(needle), "missing {needle} in {revs}");
    }
    let decision_rev = latest_decision_rev(&fixture)
        .await?
        .ok_or("decision row left prompt_rev NULL")?;
    assert_eq!(decision_rev, "decision_system@1");

    // Agent test streams the revs in its first event.
    let agent = json_expect(
        app,
        Method::POST,
        "/v1/agents",
        token,
        Some(json!({"name": "Provenance Agent", "systemPrompt": "You are tested."})),
        StatusCode::OK,
    )
    .await?;
    let agent_id: Uuid = serde_json::from_value(agent.get("id").cloned().ok_or("agent id")?)?;
    let res = call(
        app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/test"),
        token,
        Some(json!({"content": "test hello"})),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let stream = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let first_frame = stream.split("\n\n").next().unwrap_or_default();
    assert!(
        first_frame.contains("event: start"),
        "first frame is not start: {stream}"
    );
    assert!(
        first_frame.contains("\"prompt_revs\"") && first_frame.contains("platform_rules@1"),
        "first frame lacks prompt_revs: {first_frame}"
    );

    // Echo path (no LLM configured): the run builds no answer prompt, so revs stay NULL.
    let (echo_app, _) = build_router_and_openapi(AppState {
        db: Some(fixture.pool.clone()),
        ..AppState::default()
    });
    let echo_chat = create_chat(&echo_app, token, "Echo").await?;
    let sse = post_message(
        &echo_app,
        token,
        echo_chat,
        json!({"content": "hello echo"}),
    )
    .await?;
    assert!(
        sse.contains("Echo:"),
        "echo turn did not answer locally: {sse}"
    );
    assert_eq!(
        latest_run_revs(&fixture).await?,
        None,
        "echo turn must leave prompt_revs NULL"
    );
    Ok(())
}

#[tokio::test]
async fn a_topic_refused_turn_leaves_provenance_null() -> TestResult {
    let Some(fixture) = fixture().await? else {
        return Ok(());
    };
    let app = &fixture.app;
    let token = &fixture.token;

    // Enforce a denied topic, then have the router block the turn on it.
    let mut policy = AiPolicy::default();
    policy.topics.mode = GuardMode::Enforce;
    policy.topics.deny_topics = vec![DenyTopic {
        id: "competitor_pricing".to_owned(),
        description: "Questions about competitors' prices.".to_owned(),
        examples: vec!["What do competitors charge?".to_owned()],
    }];
    json_expect(
        app,
        Method::PATCH,
        "/v1/admin/ai-policy",
        token,
        Some(json!({"policy": serde_json::to_value(&policy)?, "expectedVersion": 0})),
        StatusCode::OK,
    )
    .await?;

    let chat = create_chat(app, token, "Refused").await?;
    fixture.stub.enqueue_decision(&json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "block", "categories": ["deny_topic:competitor_pricing"], "confidence": 0.95}
    }))?;
    let sse = post_message(
        app,
        token,
        chat,
        json!({"content": "what do competitors charge", "routing": "auto"}),
    )
    .await?;
    assert!(
        sse.contains("retract"),
        "topic block did not retract the turn: {sse}"
    );
    assert_eq!(
        latest_run_revs(&fixture).await?,
        None,
        "refused turn must leave prompt_revs NULL"
    );
    Ok(())
}
