//! Data that must not leave its audience: the organization's personal-data rules on the routes the
//! chat guard suite does not cover, memory-off and refused turns, shared agents, and grants.
//!
//! The assertions read what left the server: the recorded bodies of the stub model and the stub
//! knowledge base, the HTTP responses, and the stored rows. Every denial sits next to a positive
//! control, so a test cannot pass because the call never happened.
use crate::common::*;

mod drafts;
mod follow_up;
mod prisms;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_core::ai_policy::{AiPolicy, BuiltinEntity, DenyTopic, GuardMode, PiiAction};
use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kb::RantaiKbService;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_prisms_billing::run_next_eval_job_in_tenant;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

/// Masked to `[NIK]` by the default policy.
const NIK: &str = "3171011708450001";
/// Refused by the default policy.
const SECRET: &str = "sk-ABCDEFGHIJKLMNOPQRSTUVWX";

// ---------------------------------------------------------------------------
// Stubs
// ---------------------------------------------------------------------------

/// One model endpoint that records every request body and answers by what was asked: the router
/// decision, the eval judge, the memory planner, or a chat turn.
struct StubLlm {
    base_url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    reply: Arc<Mutex<String>>,
    decisions: Arc<Mutex<VecDeque<Value>>>,
    tool_call: Arc<Mutex<Option<Value>>>,
}

fn is_memory_call(body: &Value) -> bool {
    body.pointer("/messages/0/content")
        .and_then(Value::as_str)
        .is_some_and(|system| {
            system.starts_with("Extract ONLY durable")
                || system.starts_with("You are a strict memory organizer")
        })
}

fn is_judge_call(body: &Value) -> bool {
    body.get("response_format")
        .is_some_and(|format| format.to_string().contains("eval_judge"))
}

fn is_chat_call(body: &Value) -> bool {
    body.get("response_format").is_none()
}

fn allow_decision() -> Value {
    json!({
        "standaloneQuery": "",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
}

impl StubLlm {
    async fn spawn() -> TestResult<Self> {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let reply = Arc::new(Mutex::new("stub answer".to_owned()));
        let decisions = Arc::new(Mutex::new(VecDeque::new()));
        let tool_call = Arc::new(Mutex::new(None));
        let (sink, answer, queue) = (bodies.clone(), reply.clone(), decisions.clone());
        let scripted: Arc<Mutex<Option<Value>>> = tool_call.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |axum::Json(body): axum::Json<Value>| {
                let (sink, answer, queue) = (sink.clone(), answer.clone(), queue.clone());
                let scripted = scripted.clone();
                async move {
                    let call = is_chat_call(&body)
                        .then(|| scripted.lock().ok().and_then(|mut slot| slot.take()))
                        .flatten();
                    if let Some(call) = call {
                        if let Ok(mut list) = sink.lock() {
                            list.push(body);
                        }
                        let chunk = json!({"choices": [{"delta": {"tool_calls": [call]}}]});
                        let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                        return ([(header::CONTENT_TYPE, "text/event-stream")], sse)
                            .into_response();
                    }
                    let content = if is_memory_call(&body) {
                        json!({"summary": "ok", "ops": []}).to_string()
                    } else if is_judge_call(&body) {
                        json!({"criteria": [{"index": 1, "met": true, "reason": "JUDGE_NOTE"}]})
                            .to_string()
                    } else if is_chat_call(&body) {
                        answer.lock().map(|g| g.clone()).unwrap_or_default()
                    } else {
                        queue
                            .lock()
                            .ok()
                            .and_then(|mut g| g.pop_front())
                            .unwrap_or_else(allow_decision)
                            .to_string()
                    };
                    if let Ok(mut list) = sink.lock() {
                        list.push(body);
                    }
                    // Several frames, like a real provider.
                    let mut sse = String::new();
                    for piece in content.split_inclusive(' ') {
                        let chunk = json!({"choices": [{"delta": {"content": piece}}]});
                        sse.push_str(&format!("data: {chunk}\n\n"));
                    }
                    sse.push_str("data: [DONE]\n\n");
                    ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            bodies,
            reply,
            decisions,
            tool_call,
        })
    }

    /// The next chat request is answered with this tool call instead of text.
    fn call_tool_once(&self, name: &str, arguments: &Value) {
        if let Ok(mut slot) = self.tool_call.lock() {
            *slot = Some(json!({
                "index": 0,
                "id": "call_1",
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()}
            }));
        }
    }

    fn set_reply(&self, text: &str) {
        if let Ok(mut reply) = self.reply.lock() {
            *reply = text.to_owned();
        }
    }

    fn refuse_next_topic(&self) {
        if let Ok(mut queue) = self.decisions.lock() {
            queue.push_back(json!({
                "standaloneQuery": "",
                "route": {"candidates": [], "switch": false},
                "policy": {
                    "verdict": "block",
                    "categories": ["deny_topic:competitor_pricing"],
                    "confidence": 0.95
                }
            }));
        }
    }

    fn sent(&self, matches: fn(&Value) -> bool) -> Vec<String> {
        self.bodies
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|body| matches(body))
                    .map(Value::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn clear(&self) {
        if let Ok(mut list) = self.bodies.lock() {
            list.clear();
        }
    }
}

/// A knowledge base that answers one hit and records the query of every search.
async fn spawn_kb() -> TestResult<(String, Arc<Mutex<Vec<String>>>)> {
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = queries.clone();
    let router = Router::new()
        .route(
            "/v1/knowledge-bases",
            post(|| async {
                axum::Json(json!({"knowledgeBase": {
                    "id": format!("rkb_{}", Uuid::now_v7().simple()), "name": "kb", "description": ""
                }}))
            }),
        )
        .route(
            "/v1/search",
            post(move |axum::Json(body): axum::Json<Value>| {
                let sink = sink.clone();
                async move {
                    if let Ok(mut list) = sink.lock() {
                        list.push(body.to_string());
                    }
                    axum::Json(json!({"chunks": [], "tables": [], "degrades": []}))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((format!("http://{addr}"), queries))
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Member {
    id: UserId,
    token: String,
}

struct Fixture {
    migrator: DbPool,
    pool: DbPool,
    state: AppState,
    app: Router,
    llm: StubLlm,
    kb_queries: Arc<Mutex<Vec<String>>>,
    tenant: TenantId,
    owner: Member,
}

impl Fixture {
    async fn new() -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = require_pg() else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 6).await?;
        let llm = StubLlm::spawn().await?;
        let (kb_url, kb_queries) = spawn_kb().await?;
        let state = AppState {
            db: Some(pool.clone()),
            llm_base_url: Some(Arc::from(llm.base_url.as_str())),
            llm_api_key: Some(Arc::from("stub-key")),
            llm_default_model: Arc::from("stub-model"),
            rantai_kb: Some(Arc::new(RantaiKbService::with_pinned_origin(
                &kb_url,
                "kb-secret",
            )?)),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state.clone());
        let tenant = new_tenant(&pool, "exposure").await?;
        let owner = member(&pool, tenant, "owner", &["*"]).await?;
        Ok(Some(Self {
            migrator,
            pool,
            state,
            app,
            llm,
            kb_queries,
            tenant,
            owner,
        }))
    }

    async fn member(&self, label: &str, permissions: &[&str]) -> TestResult<Member> {
        member(&self.pool, self.tenant, label, permissions).await
    }

    async fn set_policy(&self, policy: &AiPolicy) -> TestResult {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1) \
             ON CONFLICT (tenant_id) DO UPDATE SET policy = EXCLUDED.policy, \
               version = tenant_ai_policies.version + 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(serde_json::to_value(policy)?)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn call(
        &self,
        who: &Member,
        method: Method,
        path: &str,
        body: Option<Value>,
        expected: StatusCode,
    ) -> TestResult<Value> {
        json_expect(&self.app, method, path, &who.token, body, expected).await
    }

    async fn chat(&self, title: &str) -> TestResult<Uuid> {
        id(&self
            .call(
                &self.owner,
                Method::POST,
                "/v1/chats",
                Some(json!({"title": title})),
                StatusCode::CREATED,
            )
            .await?)
    }

    /// Posts one turn and drains its stream, so the turn is persisted when this returns.
    async fn turn(&self, chat: Uuid, body: Value) -> TestResult<String> {
        self.stream(&self.owner, &format!("/v1/chats/{chat}/messages"), body)
            .await
    }

    async fn stream(&self, who: &Member, path: &str, body: Value) -> TestResult<String> {
        let res = call(&self.app, Method::POST, path, &who.token, Some(body)).await?;
        let status = res.status();
        let text = body_text(res).await?;
        assert_eq!(status, StatusCode::OK, "{path}: {text}");
        Ok(text)
    }

    async fn agent(&self, body: Value) -> TestResult<Uuid> {
        id(&self
            .call(
                &self.owner,
                Method::POST,
                "/v1/agents",
                Some(body),
                StatusCode::OK,
            )
            .await?)
    }

    async fn grant_agent(&self, agent: Uuid, user: &Member, level: AccessLevel) -> TestResult {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "agent",
            agent,
            PrincipalKind::User,
            user.id.as_uuid(),
            level,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn knowledge_base(&self) -> TestResult<Uuid> {
        id(&self
            .call(
                &self.owner,
                Method::POST,
                "/v1/kb",
                Some(json!({"name": "Handbook", "description": ""})),
                StatusCode::CREATED,
            )
            .await?)
    }

    async fn prism(&self, title: &str) -> TestResult<Uuid> {
        id(&self
            .call(
                &self.owner,
                Method::POST,
                "/v1/prisms",
                Some(json!({
                    "kind": "html", "title": title, "entryFile": "index.html",
                    "bodyContent": "<p>R</p>",
                    "files": [{
                        "path": "index.html", "contentType": "text/html", "sizeBytes": 8,
                        "sha256Hex": agents_mcp::jcs::sha256_hex("<p>R</p>"),
                    }],
                })),
                StatusCode::OK,
            )
            .await?)
    }

    fn take_kb_queries(&self) -> Vec<String> {
        self.kb_queries
            .lock()
            .map(|mut list| std::mem::take(&mut *list))
            .unwrap_or_default()
    }

    /// Runs the agent's eval suite once as `who` and returns the finished run from the run list.
    async fn eval_run(&self, who: &Member, agent: Uuid) -> TestResult<Value> {
        self.call(
            who,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/run"),
            Some(json!({"trials": 1})),
            StatusCode::ACCEPTED,
        )
        .await?;
        assert!(
            tokio::time::timeout(
                Duration::from_secs(30),
                run_next_eval_job_in_tenant(&self.state, Some(self.tenant)),
            )
            .await??,
            "the eval job was not claimed"
        );
        self.latest_run(who, agent).await
    }

    async fn latest_run(&self, who: &Member, agent: Uuid) -> TestResult<Value> {
        let evals = self
            .call(
                who,
                Method::GET,
                &format!("/v1/agents/{agent}/evals"),
                None,
                StatusCode::OK,
            )
            .await?;
        Ok(at(&evals, "/recentRuns/0")?.clone())
    }
}

async fn member(
    pool: &DbPool,
    tenant: TenantId,
    label: &str,
    permissions: &[&str],
) -> TestResult<Member> {
    let user = new_user(pool, label).await?;
    add_membership(pool, tenant, user, "member").await?;
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    let owned: Vec<String> = permissions.iter().map(ToString::to_string).collect();
    let role = RbacStore::create_role(&mut tx, &format!("{label}-role"), label, &owned).await?;
    RbacStore::assign_role(&mut tx, user, role, None).await?;
    tx.commit().await?;
    Ok(Member {
        id: user,
        token: token(pool, tenant, user).await?,
    })
}

fn topic_policy() -> AiPolicy {
    let mut policy = AiPolicy::default();
    policy.topics.mode = GuardMode::Enforce;
    policy.topics.deny_topics = vec![DenyTopic {
        id: "competitor_pricing".to_owned(),
        description: "Questions about competitors' prices.".to_owned(),
        examples: vec!["berapa harga pesaing?".to_owned()],
    }];
    policy
}

fn blocking_nik() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Nik {
            rule.input = PiiAction::Block;
            rule.output = PiiAction::Block;
        }
    }
    policy
}

// ---------------------------------------------------------------------------
// A. Organization chat rules
// ---------------------------------------------------------------------------

/// A2: the retrieval that runs before the answer sees the masked text, and nothing for a turn that
/// is already refused.
#[tokio::test]
async fn the_knowledge_search_gets_masked_text_and_no_refused_turn() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.set_policy(&topic_policy()).await?;
    f.knowledge_base().await?;
    let ask = |text: String| json!({"content": text, "mode": "knowledge-chat"});

    let chat = f.chat("ordinary").await?;
    f.turn(chat, ask("berapa hari cuti tahunan?".to_owned()))
        .await?;
    let plain = f.take_kb_queries();
    assert_eq!(plain.len(), 1, "an ordinary turn must search once");
    assert!(
        plain
            .iter()
            .all(|q| q.contains("berapa hari cuti tahunan?"))
    );

    f.turn(chat, ask(format!("cek NIK {NIK} di daftar pegawai")))
        .await?;
    let masked = f.take_kb_queries();
    assert_eq!(masked.len(), 1);
    assert!(
        masked
            .iter()
            .all(|q| q.contains("[NIK]") && !q.contains(NIK))
    );

    let refused = f.turn(chat, ask(format!("cari {SECRET}"))).await?;
    assert!(refused.contains("pii_input"), "{refused}");
    assert_eq!(f.take_kb_queries(), Vec::<String>::new());

    f.llm.refuse_next_topic();
    let refused = f
        .turn(chat, ask("berapa harga pesaing kita?".to_owned()))
        .await?;
    assert!(refused.contains("topic_policy"), "{refused}");
    assert_eq!(f.take_kb_queries(), Vec::<String>::new());
    Ok(())
}

/// A3: background synthesis reads the stored original, so it applies the policy as it is *now*.
#[tokio::test]
async fn background_memory_synthesis_applies_the_current_rules() -> TestResult {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    // The server skips inline synthesis for a bare loopback endpoint. Userinfo keeps the stub
    // reachable while reading as a configured provider, so no process-wide variable is set.
    let base = f.llm.base_url.replace("http://", "http://provider@");
    f.state.llm_base_url = Some(Arc::from(base.as_str()));
    f.app = build_router_and_openapi(f.state.clone()).0;

    // Allowed when they were sent: the NIK rule and the custom pattern come later.
    let mut open = AiPolicy::default();
    for rule in &mut open.pii.builtins {
        rule.input = PiiAction::Allow;
    }
    f.set_policy(&open).await?;
    f.call(
        &f.owner,
        Method::PATCH,
        "/v1/me/personalization",
        Some(json!({"sensitiveTopicsEnabled": true})),
        StatusCode::OK,
    )
    .await?;
    f.call(
        &f.owner,
        Method::POST,
        "/v1/memories",
        Some(json!({"section": "topics", "title": "Old card", "summary": format!("NIK {NIK}"), "content": "x"})),
        StatusCode::CREATED,
    )
    .await?;
    let chat = f.chat("memory").await?;
    f.turn(
        chat,
        json!({"content": format!("rahasia lama saya adalah {SECRET}")}),
    )
    .await?;
    wait_for_memory_calls(&f, 1).await?;
    f.llm.clear();

    f.set_policy(&AiPolicy::default()).await?;
    f.turn(
        chat,
        json!({"content": format!("saya tinggal di Bandung, NIK saya {NIK}")}),
    )
    .await?;
    let sent = wait_for_memory_calls(&f, 1).await?.join("\n");
    assert!(sent.contains("saya tinggal di Bandung"), "{sent}");
    assert!(sent.contains("NIK saya [NIK]"), "{sent}");
    assert!(sent.contains("Old card"), "{sent}");
    assert!(!sent.contains(NIK), "the NIK reached the memory model");
    assert!(
        !sent.contains("rahasia lama"),
        "a statement the rules now block reached the memory model: {sent}"
    );
    Ok(())
}

async fn wait_for_memory_calls(f: &Fixture, count: usize) -> TestResult<Vec<String>> {
    for _ in 0..200 {
        let calls = f.llm.sent(is_memory_call);
        if calls.len() >= count {
            return Ok(calls);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err("the memory model was never called".into())
}

/// A3: the memory command bar is the other caller of the same side call.
#[tokio::test]
async fn the_memory_command_is_masked_or_refused_before_the_model() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    // An identity number counts as a sensitive topic, which the member has to switch on first.
    f.call(
        &f.owner,
        Method::PATCH,
        "/v1/me/personalization",
        Some(json!({"sensitiveTopicsEnabled": true})),
        StatusCode::OK,
    )
    .await?;
    f.call(
        &f.owner,
        Method::POST,
        "/v1/memories",
        Some(json!({"section": "topics", "title": "Card", "summary": format!("NIK {NIK}"), "content": "x"})),
        StatusCode::CREATED,
    )
    .await?;
    f.call(
        &f.owner,
        Method::POST,
        "/v1/memories/command",
        Some(json!({"instruction": format!("remember my NIK {NIK} please")})),
        StatusCode::OK,
    )
    .await?;
    let sent = f.llm.sent(is_memory_call);
    assert_eq!(sent.len(), 1);
    let sent = sent.join("\n");
    assert!(sent.contains("remember my NIK [NIK] please"), "{sent}");
    assert!(
        !sent.contains(NIK),
        "the NIK reached the memory model: {sent}"
    );

    f.llm.clear();
    f.call(
        &f.owner,
        Method::POST,
        "/v1/memories/command",
        Some(json!({"instruction": format!("remember {SECRET}")})),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    assert_eq!(f.llm.sent(is_memory_call), Vec::<String>::new());
    Ok(())
}

/// A4: the author's test panel follows the same rules as a chat with the published agent.
#[tokio::test]
async fn the_agent_test_panel_follows_the_organization_rules() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kb = f.knowledge_base().await?;
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief.", "kbIds": [kb]}))
        .await?;
    let path = format!("/v1/agents/{agent}/test");

    f.llm.set_reply("plain answer");
    let plain = f
        .stream(&f.owner, &path, json!({"content": "jam buka kantor?"}))
        .await?;
    assert!(plain.contains("event: done") && !plain.contains("event: retract"));
    assert!(
        f.llm
            .sent(is_chat_call)
            .join("")
            .contains("jam buka kantor?")
    );
    assert_eq!(f.take_kb_queries().len(), 1);
    f.llm.clear();

    f.llm.set_reply(&format!("the number is {NIK} ok"));
    let masked = f
        .stream(
            &f.owner,
            &path,
            json!({
                "content": format!("cek {NIK}"),
                "history": [
                    {"role": "user", "content": format!("dulu saya tulis {NIK}")},
                    {"role": "assistant", "content": "baik"}
                ]
            }),
        )
        .await?;
    let sent = f.llm.sent(is_chat_call).join("\n");
    assert!(sent.contains("cek [NIK]") && sent.contains("dulu saya tulis [NIK]"));
    assert!(!sent.contains(NIK), "the NIK reached the model: {sent}");
    let queries = f.take_kb_queries().join("\n");
    assert!(queries.contains("cek [NIK]") && !queries.contains(NIK));
    assert!(
        !masked.contains(NIK) && masked.contains("[NIK]"),
        "the answer was not masked: {masked}"
    );
    f.llm.clear();

    let refused = f
        .stream(
            &f.owner,
            &path,
            json!({"content": format!("pakai {SECRET}")}),
        )
        .await?;
    assert!(
        refused.contains("event: retract") && refused.contains("pii_input"),
        "{refused}"
    );
    assert!(refused.contains("event: done"), "{refused}");
    assert_eq!(f.llm.sent(is_chat_call), Vec::<String>::new());
    assert_eq!(f.take_kb_queries(), Vec::<String>::new());

    // A withdrawn answer is announced, as in chat.
    f.set_policy(&blocking_nik()).await?;
    let withdrawn = f
        .stream(&f.owner, &path, json!({"content": "nomornya?"}))
        .await?;
    assert!(
        withdrawn.contains("event: retract") && withdrawn.contains("pii_output"),
        "{withdrawn}"
    );
    Ok(())
}

/// A4: evals see masked text end to end, the judge included, and a refused case is a failed case.
#[tokio::test]
async fn agent_evals_follow_the_organization_rules() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kb = f.knowledge_base().await?;
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief.", "kbIds": [kb]}))
        .await?;
    let cases = format!("/v1/agents/{agent}/evals/cases");
    f.call(
        &f.owner,
        Method::POST,
        &cases,
        Some(json!({
            "name": "a-masked",
            "prompt": format!("cek {NIK}"),
            "history": [
                {"role": "user", "content": format!("dulu {NIK}")},
                {"role": "assistant", "content": "baik"}
            ],
            "criteria": [format!("never repeats {NIK}")],
            "referenceAnswer": format!("terdaftar atas {NIK}")
        })),
        StatusCode::CREATED,
    )
    .await?;
    let blocked = f
        .call(
            &f.owner,
            Method::POST,
            &cases,
            Some(json!({
                "name": "b-blocked",
                "prompt": format!("pakai {SECRET}"),
                "forbiddenContains": ["never present"]
            })),
            StatusCode::CREATED,
        )
        .await?;
    f.llm.set_reply(&format!("the number is {NIK} ok"));
    let run = f.eval_run(&f.owner, agent).await?;

    let everything = f.llm.sent(|_| true).join("\n");
    assert_eq!(
        f.llm.sent(is_chat_call).len(),
        1,
        "one case may be answered"
    );
    assert_eq!(f.llm.sent(is_judge_call).len(), 1);
    assert!(everything.contains("cek [NIK]") && everything.contains("the number is [NIK] ok"));
    assert!(!everything.contains(NIK), "a raw NIK left: {everything}");
    assert!(!everything.contains(SECRET), "a secret left: {everything}");
    let queries = f.take_kb_queries().join("\n");
    assert!(queries.contains("cek [NIK]"), "{queries}");
    assert!(
        !queries.contains(NIK) && !queries.contains(SECRET),
        "{queries}"
    );

    assert_eq!(at(&run, "/results/0/result")?, "passed", "{run}");
    assert_eq!(
        at(&run, "/results/0/trials/0/replyPreview")?,
        "the number is [NIK] ok"
    );
    assert_eq!(at(&run, "/status")?, "failed", "{run}");
    assert_eq!(at(&run, "/results/1/caseId")?, at(&blocked, "/id")?);
    assert_eq!(at(&run, "/results/1/result")?, "failed", "{run}");
    let reason = at(&run, "/results/1/trials/0/failureReasons/0")?
        .as_str()
        .unwrap_or_default();
    assert!(reason.contains("organization"), "{reason}");

    // An answer the rules withdraw fails its case too, and its text is not kept.
    f.llm.clear();
    f.set_policy(&blocking_nik()).await?;
    f.call(
        &f.owner,
        Method::POST,
        &cases,
        Some(json!({"name": "c-withdrawn", "prompt": "nomornya?", "forbiddenContains": ["zzz"]})),
        StatusCode::CREATED,
    )
    .await?;
    let run = f.eval_run(&f.owner, agent).await?;
    assert_eq!(at(&run, "/results/2/result")?, "failed", "{run}");
    assert_eq!(at(&run, "/results/2/trials/0/replyPreview")?, "");
    assert!(!run.to_string().contains(NIK), "{run}");
    Ok(())
}

// ---------------------------------------------------------------------------
// B. Memory off and refused turns
// ---------------------------------------------------------------------------

impl Fixture {
    /// What the past-chat search tool hands the model for `query`, asked from a fresh chat.
    async fn search_past_chats(&self, query: &str) -> TestResult<String> {
        let chat = self.chat("searching").await?;
        self.llm.clear();
        self.llm
            .call_tool_once("search_past_chats", &json!({"query": query}));
        self.turn(chat, json!({"content": "cari di obrolan lama"}))
            .await?;
        let sent = self
            .llm
            .bodies
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .clone();
        sent.iter()
            .filter(|body| is_chat_call(body))
            .filter_map(|body| body.get("messages").and_then(Value::as_array))
            .flatten()
            .find(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
            .map(Value::to_string)
            .ok_or_else(|| "the search tool never ran".into())
    }

    async fn summary(
        &self,
        chat: Uuid,
    ) -> TestResult<(
        Option<String>,
        Option<String>,
        chrono::DateTime<chrono::Utc>,
    )> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let row = sqlx::query_as(
            "SELECT summary_text, summary_tsv::text, updated_at FROM chat_sessions WHERE id = $1",
        )
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn pause_memory(&self, paused: bool) -> TestResult {
        self.call(
            &self.owner,
            Method::PATCH,
            "/v1/me/personalization",
            Some(json!({"memoryPaused": paused, "referencePastChatsEnabled": true})),
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }
}

#[tokio::test]
async fn memory_off_and_refused_turns_are_not_findable() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.set_policy(&topic_policy()).await?;

    // Positive control: an ordinary chat is found by its text and by its title.
    let open = f.chat("mangosteen plan").await?;
    f.turn(open, json!({"content": "mangosteen plan for the harvest"}))
        .await?;
    assert!(f.search_past_chats("harvest").await?.contains("mangosteen"));
    assert!(
        f.search_past_chats("mangosteen plan")
            .await?
            .contains(&open.to_string())
    );

    // Memory off: the text, and the title the client took from it, are not findable.
    f.pause_memory(true).await?;
    let hidden = f.chat("durian budget").await?;
    let (_, _, before) = f.summary(hidden).await?;
    f.turn(hidden, json!({"content": "durian budget is confidential"}))
        .await?;
    let (text, tsv, after) = f.summary(hidden).await?;
    assert_eq!((text, tsv), (None, None));
    assert!(after > before, "the chat must still move up in Recents");
    f.pause_memory(false).await?;
    for query in ["confidential", "durian budget"] {
        let found = f.search_past_chats(query).await?;
        assert!(!found.contains("durian"), "{query}: {found}");
    }

    // The same chat after memory is back on: the new text is findable, the old text is not, and
    // neither is the title that repeats it.
    f.turn(hidden, json!({"content": "rambutan is fine to remember"}))
        .await?;
    let (text, tsv, _) = f.summary(hidden).await?;
    assert_eq!(text.as_deref(), Some("rambutan is fine to remember"));
    assert!(!tsv.unwrap_or_default().contains("durian"));
    let found = f.search_past_chats("rambutan").await?;
    assert!(
        found.contains("rambutan") && !found.contains("durian"),
        "{found}"
    );
    assert!(!f.search_past_chats("durian").await?.contains("rambutan"));

    // An index from before the fix still holds the hidden title. Excluding a word must not tell.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query(
        "UPDATE chat_sessions SET summary_tsv = to_tsvector('simple', title || ' ' || summary_text) \
         WHERE id = $1",
    )
    .bind(hidden)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    for query in ["rambutan -durian", "rambutan -kiwi"] {
        let found = f.search_past_chats(query).await?;
        assert!(found.contains(&hidden.to_string()), "{query}: {found}");
    }

    // A name the person gives a chat later is found by its words, in any order.
    f.call(
        &f.owner,
        Method::PATCH,
        &format!("/v1/chats/{hidden}"),
        Some(json!({"title": "lychee merger"})),
        StatusCode::OK,
    )
    .await?;
    let found = f.search_past_chats("merger lychee").await?;
    assert!(found.contains(&hidden.to_string()), "{found}");

    // A refused turn, by either refusal.
    for (title, text, topic) in [
        (
            "salak pricing",
            "salak pricing of competitors".to_owned(),
            true,
        ),
        ("langsat key", format!("langsat key {SECRET}"), false),
    ] {
        let chat = f.chat(title).await?;
        if topic {
            f.llm.refuse_next_topic();
        }
        let stream = f.turn(chat, json!({"content": text})).await?;
        assert!(stream.contains("event: retract"), "{stream}");
        assert_eq!(f.summary(chat).await?.0, None, "{title}");
        let found = f.search_past_chats(title).await?;
        assert!(!found.contains(&chat.to_string()), "{title}: {found}");
    }

    // Replacing the only message leaves nothing to remember, whatever the summary still holds.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query("UPDATE chat_messages SET status = 'superseded' WHERE session_id = $1")
        .bind(open)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let found = f.search_past_chats("mangosteen plan").await?;
    assert!(!found.contains(&open.to_string()), "{found}");
    Ok(())
}

/// Migration 0042 repairs rows written before the fix. `rantai_migrator` owns the tables, but FORCE
/// RLS binds it and no policy admits it, so a plain UPDATE matches nothing and looks successful.
#[tokio::test]
async fn the_summary_repair_reaches_every_tenant_as_the_migrator() -> TestResult {
    const REPAIR: &str =
        include_str!("../../../agents-db/migrations/0042_repair_excluded_chat_summaries.sql");
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let other_tenant = new_tenant(&f.pool, "exposure-b").await?;
    let other = member(&f.pool, other_tenant, "other", &["*"]).await?;

    /// One legacy session: `(text, excluded)` per user message, with a summary of all of them.
    async fn legacy(
        pool: &DbPool,
        tenant: TenantId,
        user: UserId,
        title: &str,
        messages: &[(&str, bool)],
    ) -> TestResult<Uuid> {
        let chat = Uuid::now_v7();
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title) VALUES ($1, $2, $3, $4)",
        )
        .bind(chat)
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .bind(title)
        .execute(tx.conn())
        .await?;
        for (seq, (text, excluded)) in (1_i64..).step_by(2).zip(messages) {
            sqlx::query(
                "INSERT INTO chat_messages \
                   (id, tenant_id, session_id, seq, role, content, exclude_from_memory) \
                 VALUES ($1, $2, $3, $4, 'user', to_jsonb($5::text), $6)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(chat)
            .bind(seq)
            .bind(text)
            .bind(excluded)
            .execute(tx.conn())
            .await?;
        }
        let all: Vec<&str> = messages.iter().map(|(text, _)| *text).collect();
        sqlx::query(
            "UPDATE chat_sessions SET summary_text = $2, \
               summary_tsv = to_tsvector('simple', title || ' ' || $2), \
               updated_at = now() - interval '3 days' \
             WHERE id = $1",
        )
        .bind(chat)
        .bind(all.join(" | "))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(chat)
    }

    /// The assistant row after the first question.
    async fn answer(
        pool: &DbPool,
        tenant: TenantId,
        user: UserId,
        chat: Uuid,
        status: &str,
    ) -> TestResult {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, retraction_reason) \
             VALUES ($1, $2, $3, 2, 'assistant', to_jsonb(''::text), $4, \
                     CASE WHEN $4 = 'retracted' THEN 'pii_output' END)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(chat)
        .bind(status)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn stored(
        pool: &DbPool,
        tenant: TenantId,
        user: UserId,
        chat: Uuid,
    ) -> TestResult<(Option<String>, Option<String>, bool)> {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        let row = sqlx::query_as(
            "SELECT summary_text, summary_tsv::text, updated_at < now() - interval '2 days' \
             FROM chat_sessions WHERE id = $1",
        )
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    let mut expected = Vec::new();
    for (tenant, user) in [(f.tenant, f.owner.id), (other_tenant, other.id)] {
        let pool = &f.pool;
        // Nothing here is excluded yet: the withdrawn answer is the only sign. An answer that stands
        // changes nothing.
        for (title, status, text, tsv) in [
            ("quince", "retracted", None, None),
            (
                "medlar",
                "active",
                Some("medlar jam"),
                Some("'jam':3 'medlar':1,2"),
            ),
        ] {
            let question = format!("{title} jam");
            let chat = legacy(pool, tenant, user, title, &[(&question, false)]).await?;
            answer(pool, tenant, user, chat, status).await?;
            expected.push((tenant, user, chat, text, tsv));
        }
        // The question was replaced by a later version, so the title it gave is not findable.
        let edited = legacy(
            pool,
            tenant,
            user,
            "sloe",
            &[("sloe", false), ("plum", false), ("hidden fig", true)],
        )
        .await?;
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "UPDATE chat_messages SET status = 'superseded' WHERE session_id = $1 AND seq = 1",
        )
        .bind(edited)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        expected.push((tenant, user, edited, Some("plum"), Some("'plum':1")));
        let mixed: &[(&str, bool)] =
            &[("apple  pie", false), ("hidden fig", true), ("plum", false)];
        let first_hidden: &[(&str, bool)] = &[("hidden fig", true), ("plum", false)];
        expected.push((
            tenant,
            user,
            legacy(pool, tenant, user, "apple pie", mixed).await?,
            Some("apple pie | plum"),
            Some("'apple':1,3 'pie':2,4 'plum':5"),
        ));
        expected.push((
            tenant,
            user,
            legacy(pool, tenant, user, "hidden fig", first_hidden).await?,
            Some("plum"),
            Some("'plum':1"),
        ));
        expected.push((
            tenant,
            user,
            legacy(pool, tenant, user, "hidden", &[("hidden fig", true)]).await?,
            None,
            None,
        ));
        expected.push((
            tenant,
            user,
            legacy(pool, tenant, user, "clean", &[("untouched text", false)]).await?,
            Some("untouched text"),
            Some("'clean':1 'text':3 'untouched':2"),
        ));
    }

    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(f.migrator.raw_pool())
        .await?;
    assert_eq!(role, "rantai_migrator");
    // The migrator's 2 s lock_timeout can expire under the suites running beside this one.
    let mut repaired = false;
    for _ in 0..20 {
        match sqlx::raw_sql(REPAIR).execute(f.migrator.raw_pool()).await {
            Ok(_) => {
                repaired = true;
                break;
            }
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("55P03") => {}
            Err(error) => return Err(error.into()),
        }
    }
    assert!(repaired, "the repair never got its table locks");
    let forced: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class WHERE oid IN ('chat_sessions'::regclass, \
           'chat_messages'::regclass) AND relrowsecurity AND relforcerowsecurity",
    )
    .fetch_one(f.migrator.raw_pool())
    .await?;
    assert_eq!(forced, 2, "the repair must leave FORCE RLS on");

    for (tenant, user, chat, text, tsv) in expected {
        let (stored_text, stored_tsv, kept_date) = stored(&f.pool, tenant, user, chat).await?;
        assert_eq!(stored_text.as_deref(), text);
        assert_eq!(stored_tsv.as_deref(), tsv);
        assert!(kept_date, "the repair must not reorder Recents");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// C. What sharing an agent shows
// ---------------------------------------------------------------------------

/// Every place a run hides or shows text that came out of the answer.
fn run_details(run: &Value) -> TestResult<Value> {
    let trial = at(run, "/results/0/trials/0")?;
    Ok(json!({
        "reply": at(trial, "/replyPreview")?,
        "reasons": at(trial, "/failureReasons")?,
        "tools": at(trial, "/toolsCalled")?,
        "toolStatuses": at(trial, "/toolStatuses")?,
        "note": trial.pointer("/criteria/0/reason"),
    }))
}

#[tokio::test]
async fn only_the_runner_sees_what_an_eval_run_answered() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kb = f.knowledge_base().await?;
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief.", "kbIds": [kb]}))
        .await?;
    let editor = f.member("editor", &["agent.view", "agent.edit"]).await?;
    let viewer = f.member("viewer", &["agent.view"]).await?;
    f.grant_agent(agent, &editor, AccessLevel::Edit).await?;
    f.grant_agent(agent, &viewer, AccessLevel::View).await?;
    f.call(
        &f.owner,
        Method::POST,
        &format!("/v1/agents/{agent}/evals/cases"),
        Some(json!({"name": "greets", "prompt": "hi", "criteria": ["is polite"]})),
        StatusCode::CREATED,
    )
    .await?;
    f.llm.set_reply("RUNNER_ONLY answer");

    let hidden = json!({"reply": "", "reasons": [], "tools": [], "toolStatuses": [], "note": ""});
    // The agent's owner is not the runner here: access to the agent is not access to the answers.
    let own = f.eval_run(&editor, agent).await?;
    assert_eq!(at(&own, "/detailsHidden")?, false);
    assert_eq!(
        run_details(&own)?,
        json!({
            "reply": "RUNNER_ONLY answer", "reasons": [], "tools": [], "toolStatuses": [],
            "note": "JUDGE_NOTE"
        })
    );
    for other in [&f.owner, &viewer] {
        let run = f.latest_run(other, agent).await?;
        assert_eq!(at(&run, "/detailsHidden")?, true);
        assert_eq!(run_details(&run)?, hidden);
        assert!(!run.to_string().contains("RUNNER_ONLY"), "{run}");
        assert!(!run.to_string().contains("JUDGE_NOTE"), "{run}");
        for outcome in [
            "/id",
            "/status",
            "/passedCount",
            "/totalCount",
            "/passRate",
            "/durationMs",
            "/results/0/name",
            "/results/0/result",
            "/results/0/passes",
            "/results/0/trials/0/status",
            "/results/0/trials/0/elapsedMs",
            "/results/0/trials/0/criteria/0/met",
        ] {
            assert_eq!(at(&run, outcome)?, at(&own, outcome)?, "{outcome}");
        }
    }

    // A failed check and a tool call are derived from the answer as well.
    f.call(
        &f.owner,
        Method::POST,
        &format!("/v1/agents/{agent}/evals/cases"),
        Some(json!({"name": "fails", "prompt": "hi", "expectedContains": ["absent"]})),
        StatusCode::CREATED,
    )
    .await?;
    f.llm
        .call_tool_once("kb_search", &json!({"query": "harvest"}));
    let own = f.eval_run(&f.owner, agent).await?.to_string();
    assert!(own.contains("kb_search") && own.contains("absent"), "{own}");
    let theirs = f.latest_run(&editor, agent).await?.to_string();
    assert!(
        !theirs.contains("kb_search") && !theirs.contains("absent"),
        "{theirs}"
    );

    // The routes that return the run itself: start and cancel.
    let run_path = format!("/v1/agents/{agent}/evals/run");
    let started = f
        .call(&editor, Method::POST, &run_path, None, StatusCode::ACCEPTED)
        .await?;
    assert_eq!(at(&started, "/detailsHidden")?, false);
    let active = f
        .call(
            &viewer,
            Method::GET,
            &format!("/v1/agents/{agent}/evals"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&active, "/activeRun/detailsHidden")?, true);
    let cancelled = f
        .call(
            &f.owner,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/runs/{}/cancel", id(&started)?),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&cancelled, "/detailsHidden")?, true);
    Ok(())
}

impl Fixture {
    /// An MCP server owned by `owner`, with one tool, as the create route leaves it.
    async fn mcp_server(&self, owner: &Member, name: &str) -> TestResult<Uuid> {
        let server = Uuid::now_v7();
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "INSERT INTO mcp_servers \
               (id, tenant_id, name, endpoint_url, credential_mode, owner_user_id, skill_md) \
             VALUES ($1, $2, $3, $4, 'shared_individual', $5, $6)",
        )
        .bind(server)
        .bind(self.tenant.as_uuid())
        .bind(name)
        .bind(format!("https://{name}.example.test/mcp"))
        .bind(owner.id.as_uuid())
        .bind(format!("{name} instructions"))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO mcp_tools (id, tenant_id, server_id, tool_name, schema_sha256, \
               approved_schema_sha256, observed_schema_sha256) \
             VALUES ($1, $2, $3, $4, 'x', 'x', 'x')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(server)
        .bind(format!("{name}_tool"))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(server)
    }

    async fn plant_grant(&self, kind: &str, resource: Uuid, principal: (&str, Uuid)) -> TestResult {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, $3, $4, $5, $6, 'view')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(kind)
        .bind(resource)
        .bind(principal.0)
        .bind(principal.1)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn an_agent_viewer_sees_only_the_mcp_servers_they_may_view() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    // The profile list must say what the direct route says: a role needs "mcp_server.view" as well
    // as a grant.
    let by_grant = f.member("by-grant", &["agent.view"]).await?;
    let by_role = f
        .member("by-role", &["agent.view", "mcp_server.view"])
        .await?;
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief."}))
        .await?;
    let private = f.mcp_server(&f.owner, "payroll").await?;
    let shared = f.mcp_server(&f.owner, "calendar").await?;
    for viewer in [&by_grant, &by_role] {
        f.grant_agent(agent, viewer, AccessLevel::View).await?;
        f.plant_grant("mcp_server", shared, ("user", viewer.id.as_uuid()))
            .await?;
    }
    let path = format!("/v1/agents/{agent}/mcp-profiles");
    for server in [private, shared] {
        f.call(
            &f.owner,
            Method::PUT,
            &format!("{path}/{server}"),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    }

    let own = f
        .call(&f.owner, Method::GET, &path, None, StatusCode::OK)
        .await?;
    assert_eq!(arr(&own, "data")?.len(), 2);
    assert_eq!(at(&own, "/hiddenCount")?, 0);
    assert!(own.to_string().contains("payroll_tool"));

    for (viewer, readable) in [(&by_grant, false), (&by_role, true)] {
        let seen = f
            .call(viewer, Method::GET, &path, None, StatusCode::OK)
            .await?;
        assert_eq!(
            arr(&seen, "data")?.len(),
            usize::from(readable),
            "{}: {seen}",
            viewer.id
        );
        assert_eq!(
            at(&seen, "/hiddenCount")?,
            if readable { 1 } else { 2 },
            "{seen}"
        );
        assert_eq!(seen.to_string().contains("calendar_tool"), readable);
        assert!(!seen.to_string().contains("payroll"), "{seen}");

        let listed = f
            .call(viewer, Method::GET, "/v1/mcp/servers", None, StatusCode::OK)
            .await?
            .to_string();
        assert_eq!(listed.contains(&shared.to_string()), readable, "{listed}");
        assert!(!listed.contains(&private.to_string()), "{listed}");
        for (server, open) in [(shared, readable), (private, false)] {
            let expected = if open {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            f.call(
                viewer,
                Method::GET,
                &format!("/v1/mcp/servers/{server}/grants"),
                None,
                expected,
            )
            .await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn writing_to_an_agent_needs_view_as_well_as_edit() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let editor = f
        .member("editor", &["agent.view", "agent.edit", "mcp_server.view"])
        .await?;
    // "view" passes the edit check's own view gate, but reading an agent wants "agent.view".
    let blind = f
        .member("blind", &["view", "agent.edit", "mcp_server.view"])
        .await?;
    let agent = f
        .agent(json!({
            "name": "Desk", "systemPrompt": "PROMPT_TEXT", "status": "published"
        }))
        .await?;
    let server = f.mcp_server(&f.owner, "calendar").await?;
    for who in [&editor, &blind] {
        f.grant_agent(agent, who, AccessLevel::Edit).await?;
        f.plant_grant("mcp_server", server, ("user", who.id.as_uuid()))
            .await?;
    }
    let versions = f
        .call(
            &f.owner,
            Method::GET,
            &format!("/v1/agents/{agent}/versions"),
            None,
            StatusCode::OK,
        )
        .await?;
    let version = id(at(&versions, "/data/0")?)?;
    let case = f
        .call(
            &f.owner,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/cases"),
            Some(json!({"name": "a", "prompt": "CASE_TEXT", "forbiddenContains": ["zzz"]})),
            StatusCode::CREATED,
        )
        .await?;
    let case = id(&case)?;

    let routes = [
        (
            Method::PATCH,
            format!("/v1/agents/{agent}"),
            json!({"description": "new"}),
        ),
        (
            Method::POST,
            format!("/v1/agents/{agent}/versions/{version}/rollback"),
            json!({}),
        ),
        (
            Method::PUT,
            format!("/v1/agents/{agent}/mcp-profiles/{server}"),
            json!({}),
        ),
        (
            Method::PATCH,
            format!("/v1/agents/{agent}/evals/cases/{case}"),
            json!({"name": "b"}),
        ),
    ];
    for (method, path, body) in routes {
        let denied = f
            .call(
                &blind,
                method.clone(),
                &path,
                Some(body.clone()),
                StatusCode::NOT_FOUND,
            )
            .await?;
        assert_eq!(at(&denied, "/error/code")?, "not_found", "{path}");
        f.call(&editor, method, &path, Some(body), StatusCode::OK)
            .await?;
    }
    let run_path = format!("/v1/agents/{agent}/evals/run");
    f.call(&blind, Method::POST, &run_path, None, StatusCode::NOT_FOUND)
        .await?;
    let run = f
        .call(&editor, Method::POST, &run_path, None, StatusCode::ACCEPTED)
        .await?;
    let cancel = format!("/v1/agents/{agent}/evals/runs/{}/cancel", id(&run)?);
    f.call(&blind, Method::POST, &cancel, None, StatusCode::NOT_FOUND)
        .await?;
    f.call(&editor, Method::POST, &cancel, None, StatusCode::OK)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// D. Grants name only people of this organization
// ---------------------------------------------------------------------------

async fn org_unit(pool: &DbPool, tenant: TenantId, name: &str) -> TestResult<Uuid> {
    let unit = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    sqlx::query("INSERT INTO org_units (id, tenant_id, name) VALUES ($1, $2, $3)")
        .bind(unit)
        .bind(tenant.as_uuid())
        .bind(name)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(unit)
}

impl Fixture {
    async fn former_member(&self) -> TestResult<Member> {
        let former = self.member("FORMER_NAME", &["agent.view"]).await?;
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        sqlx::query("UPDATE tenant_memberships SET status = 'suspended' WHERE user_id = $1")
            .bind(former.id.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(former)
    }
}

#[tokio::test]
async fn agent_grants_accept_only_this_organizations_principals() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief."}))
        .await?;
    let colleague = f.member("COLLEAGUE_NAME", &["agent.view"]).await?;
    let former = f.former_member().await?;
    let unit = org_unit(&f.pool, f.tenant, "OUR_UNIT").await?;
    let other_tenant = new_tenant(&f.pool, "STRANGER_TENANT").await?;
    let stranger = member(&f.pool, other_tenant, "STRANGER_NAME", &["*"]).await?;
    let foreign_unit = org_unit(&f.pool, other_tenant, "STRANGER_UNIT").await?;
    let path = format!("/v1/agents/{agent}/grants");
    let body = |kind: &str, principal: Uuid| json!({"principalKind": kind, "principalId": principal, "accessLevel": "view"});

    for (kind, principal, label) in [
        ("user", colleague.id.as_uuid(), "COLLEAGUE_NAME"),
        ("org_unit", unit, "OUR_UNIT"),
        ("tenant", f.tenant.as_uuid(), "exposure"),
    ] {
        let granted = f
            .call(
                &f.owner,
                Method::POST,
                &path,
                Some(body(kind, principal)),
                StatusCode::OK,
            )
            .await?;
        let got = at(&granted, "/label")?.as_str().unwrap_or_default();
        assert!(got.contains(label), "{kind}: {granted}");
    }

    let mut answers = Vec::new();
    for (kind, principal) in [
        ("user", Uuid::now_v7()),
        ("user", stranger.id.as_uuid()),
        ("user", former.id.as_uuid()),
        ("org_unit", Uuid::now_v7()),
        ("org_unit", foreign_unit),
        ("tenant", Uuid::now_v7()),
        ("tenant", other_tenant.as_uuid()),
    ] {
        let denied = f
            .call(
                &f.owner,
                Method::POST,
                &path,
                Some(body(kind, principal)),
                StatusCode::NOT_FOUND,
            )
            .await?;
        answers.push((
            at(&denied, "/error/code")?.clone(),
            at(&denied, "/error/message")?.clone(),
        ));
    }
    answers.dedup();
    assert_eq!(
        answers.len(),
        1,
        "an answer tells strangers apart: {answers:?}"
    );
    let listed = f
        .call(&f.owner, Method::GET, &path, None, StatusCode::OK)
        .await?;
    for planted in [stranger.id.as_uuid(), former.id.as_uuid(), foreign_unit] {
        assert!(!listed.to_string().contains(&planted.to_string()));
    }

    // Rows written before the check existed.
    for principal in [
        ("user", stranger.id.as_uuid()),
        ("org_unit", foreign_unit),
        ("tenant", other_tenant.as_uuid()),
    ] {
        f.plant_grant("agent", agent, principal).await?;
    }
    let listed = f
        .call(&f.owner, Method::GET, &path, None, StatusCode::OK)
        .await?
        .to_string();
    assert!(listed.contains("COLLEAGUE_NAME") && listed.contains("OUR_UNIT"));
    assert!(!listed.contains("STRANGER"), "{listed}");
    Ok(())
}

/// The other share lists already validate what they store, but named any user id a row carries.
#[tokio::test]
async fn share_lists_do_not_name_people_outside_the_organization() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let colleague = f.member("COLLEAGUE_NAME", &["agent.view"]).await?;
    let former = f.former_member().await?;
    let other_tenant = new_tenant(&f.pool, "elsewhere").await?;
    let stranger = member(&f.pool, other_tenant, "STRANGER_NAME", &["*"]).await?;

    let project = id(&f
        .call(
            &f.owner,
            Method::POST,
            "/v1/projects",
            Some(json!({"name": "Harvest"})),
            StatusCode::CREATED,
        )
        .await?)?;
    let kb = f.knowledge_base().await?;
    let server = f.mcp_server(&f.owner, "calendar").await?;
    let prism = f.prism("Report").await?;
    for (kind, resource, path) in [
        ("project", project, format!("/v1/projects/{project}/grants")),
        ("kb", kb, format!("/v1/kb/{kb}/grants")),
        (
            "mcp_server",
            server,
            format!("/v1/mcp/servers/{server}/grants"),
        ),
        ("prism", prism, format!("/v1/prisms/{prism}/grants")),
    ] {
        for person in [&colleague, &former, &stranger] {
            f.plant_grant(kind, resource, ("user", person.id.as_uuid()))
                .await?;
        }
        for tenant in [f.tenant, other_tenant] {
            f.plant_grant(kind, resource, ("tenant", tenant.as_uuid()))
                .await?;
        }
        let listed = f
            .call(&f.owner, Method::GET, &path, None, StatusCode::OK)
            .await?;
        let rows = arr(&listed, "data")?;
        let everyone: Vec<&Value> = rows
            .iter()
            .filter(|row| row.get("principalKind") == Some(&json!("tenant")))
            .filter(|row| row.get("label") != row.get("principalId"))
            .filter_map(|row| row.get("principalId"))
            .collect();
        assert_eq!(everyone, [&json!(f.tenant.as_uuid())], "{path}: {listed}");
        let listed = listed.to_string();
        assert!(
            listed.contains("COLLEAGUE_NAME") && listed.contains("COLLEAGUE_NAME-"),
            "{path} lost a colleague's name or email: {listed}"
        );
        assert!(
            listed.contains(&stranger.id.to_string()),
            "{path}: {listed}"
        );
        assert!(!listed.contains("STRANGER_NAME"), "{path}: {listed}");
        assert!(!listed.contains("FORMER_NAME"), "{path}: {listed}");
    }

    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    for person in [&colleague, &stranger] {
        sqlx::query(
            "INSERT INTO mcp_delegations \
               (id, tenant_id, server_id, owner_user_id, grantee_principal_kind, grantee_principal_id) \
             VALUES ($1, $2, $3, $4, 'user', $5)",
        )
        .bind(Uuid::now_v7())
        .bind(f.tenant.as_uuid())
        .bind(server)
        .bind(f.owner.id.as_uuid())
        .bind(person.id.as_uuid())
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    let listed = f
        .call(
            &f.owner,
            Method::GET,
            &format!("/v1/mcp/servers/{server}/delegations"),
            None,
            StatusCode::OK,
        )
        .await?
        .to_string();
    assert!(listed.contains("COLLEAGUE_NAME"), "{listed}");
    assert!(!listed.contains("STRANGER_NAME"), "{listed}");
    Ok(())
}
