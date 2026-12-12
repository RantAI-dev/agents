//! Data that must not leave its audience: the organization's personal-data rules on the routes the
//! chat guard suite does not cover, memory-off and refused turns, shared agents, and grants.
//!
//! The assertions read what left the server: the recorded bodies of the stub model and the stub
//! knowledge base, the HTTP responses, and the stored rows. Every denial sits next to a positive
//! control, so a test cannot pass because the call never happened.
use crate::common::*;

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
