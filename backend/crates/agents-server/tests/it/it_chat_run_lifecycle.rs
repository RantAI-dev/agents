//! A chat run from the question to its end: it survives its client, can be stopped from anywhere,
//! and can be rejoined while it runs.
//!
//! The model and the knowledge service are stubs whose pace a test sets. "Another process" is a
//! second router with an `AppState` of its own over the same Postgres and Redis.
//!
//! Proof-of-failure (each guard removed once and seen RED):
//!
//! | mutation | test that fails |
//! |---|---|
//! | the turn runs on the request's own task | `a_client_that_leaves_during_routing_still_gets_its_answer` |
//! | the claim forgets an early Stop, or an unchecked question is replayed | `a_stop_that_overtakes_the_question_keeps_the_question_alone` |
//! | a used run id claims again | `two_posts_with_one_run_id_ask_once` |
//! | nobody watches the run row, the model stream ignores the Stop, or a stopped turn is remembered | `a_stop_from_another_process_ends_the_model_stream_and_starts_no_tool` |
//! | routing or the knowledge search is waited for | `a_stop_takes_effect_while_the_turn_waits_on_routing_or_knowledge` |
//! | a running tool is waited for | `a_stop_during_a_tool_call_ends_the_turn_without_another_model_call` |
//! | cancel answers 200 for a chat that is not the caller's | `nobody_else_can_stop_a_run_or_learn_that_it_exists` |
//! | deltas skip the masker | `personal_data_in_a_stopped_answer_is_stored_masked` |
//! | the end ignores an earlier Stop, or a Stop overwrites the end | `a_stop_racing_the_natural_end_gives_one_end` |
//! | frames are stored late, or the reader repeats one | `a_reconnect_mid_answer_on_another_process_reads_the_same_frames` |
//! | the in-memory reader skips a frame | `a_reconnect_mid_answer_without_redis_reads_the_same_frames` |
//! | the lease is ignored | `a_run_whose_process_died_ends_the_reconnect` |
//! | a lost replay keeps the old reason, or a failed or unstored run says `replay_lost` | `a_replay_whose_frames_are_gone_says_so_only_when_the_turn_is_stored` |
//! | a hole in the log goes unnoticed | `a_reconnect_mid_answer_on_another_process_reads_the_same_frames` |
//! | nothing ends a run that failed early | `an_error_before_the_first_frame_keeps_its_status_and_ends_the_run` |
use crate::common::*;

/// What a turn that was stopped, or lost its chat, leaves behind.
mod leftovers;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agents_db::DbPool;
use agents_kb::RantaiKbService;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

/// The brief for a Stop is "about a second"; the rest is room for a busy test machine.
const SOON: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(20);

/// The masker holds back the last stretch of text, so an answer has to run on for a while before a
/// client sees how it begins.
const HALF: &str = "Half an answer, and then a good many more words that say nothing at all but \
                    push the beginning of it past the stretch that is held back until the masker \
                    knows what follows, because a name can turn up there";

// ---------------------------------------------------------------------------
// Stubs
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum Say {
    Text(String),
    Call(&'static str, Value),
    Wait(Duration),
    /// The model hangs up without finishing.
    Break,
}

fn search() -> Say {
    Say::Call("kb_search", json!({"query": "revenue"}))
}

fn text(value: &str) -> Say {
    Say::Text(value.to_owned())
}

#[derive(Clone, Default)]
struct Stub {
    url: String,
    /// Every answer-model request body; the routing call is not one of them.
    asked: Arc<Mutex<Vec<String>>>,
    routed: Arc<AtomicUsize>,
    /// Answer streams the server hung up on before they were finished.
    hung_up: Arc<AtomicUsize>,
    searches: Arc<AtomicUsize>,
}

impl Stub {
    fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .map(|asked| asked.clone())
            .unwrap_or_default()
    }

    fn searches(&self) -> usize {
        self.searches.load(Ordering::SeqCst)
    }
}

struct HangUp {
    finished: bool,
    count: Arc<AtomicUsize>,
}

impl Drop for HangUp {
    fn drop(&mut self) {
        if !self.finished {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn answer_stream(script: Vec<Say>, count: Arc<AtomicUsize>) -> Response {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(1);
    tokio::spawn(async move {
        let mut hang_up = HangUp {
            finished: false,
            count,
        };
        for say in script {
            let delta = match say {
                Say::Wait(time) => {
                    tokio::select! {
                        () = tokio::time::sleep(time) => continue,
                        () = tx.closed() => return,
                    }
                }
                Say::Text(text) => json!({"content": text}),
                Say::Call(name, arguments) => json!({"tool_calls": [{
                    "index": 0, "id": "c1", "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()}
                }]}),
                Say::Break => return,
            };
            let chunk = json!({"choices": [{"index": 0, "delta": delta}]});
            if tx
                .send(Ok(Bytes::from(format!("data: {chunk}\n\n"))))
                .await
                .is_err()
            {
                return;
            }
        }
        hang_up.finished = true;
        let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
    });
    let body = Body::from_stream(futures_like::from_fn(move |cx| rx.poll_recv(cx)));
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// `Stream` without a stream crate: the test needs only "poll this receiver".
mod futures_like {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    pub struct FromFn<F>(F);

    pub fn from_fn<T, F>(f: F) -> FromFn<F>
    where
        F: FnMut(&mut Context<'_>) -> Poll<Option<T>> + Unpin,
    {
        FromFn(f)
    }

    impl<T, F> futures_core::Stream for FromFn<F>
    where
        F: FnMut(&mut Context<'_>) -> Poll<Option<T>> + Unpin,
    {
        type Item = T;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
            (self.0)(cx)
        }
    }
}

/// `answers` and `search_delays` are used up one per call; after them the model says "fine" and a
/// search is instant.
async fn stub(
    route_delay: Duration,
    answers: Vec<Vec<Say>>,
    search_delays: Vec<Duration>,
) -> TestResult<Stub> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let stub = Stub {
        url: format!("http://{}", listener.local_addr()?),
        ..Stub::default()
    };
    let answers = Arc::new(Mutex::new(VecDeque::from(answers)));
    let delays = Arc::new(Mutex::new(VecDeque::from(search_delays)));
    let (model, kb) = (stub.clone(), stub.clone());
    let router = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |body: String| {
                let (model, answers) = (model.clone(), Arc::clone(&answers));
                async move {
                    if body.contains("\"response_format\"") {
                        model.routed.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(route_delay).await;
                        let verdict = json!({
                            "standaloneQuery": "",
                            "route": {"candidates": [], "switch": false},
                            "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
                        });
                        return answer_stream(
                            vec![Say::Text(verdict.to_string())],
                            Arc::default(),
                        );
                    }
                    if let Ok(mut asked) = model.asked.lock() {
                        asked.push(body);
                    }
                    let script = answers
                        .lock()
                        .ok()
                        .and_then(|mut answers| answers.pop_front())
                        .unwrap_or_else(|| vec![text("fine")]);
                    answer_stream(script, Arc::clone(&model.hung_up))
                }
            }),
        )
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
            post(move || {
                let (kb, delays) = (kb.clone(), Arc::clone(&delays));
                async move {
                    kb.searches.fetch_add(1, Ordering::SeqCst);
                    let delay = delays.lock().ok().and_then(|mut delays| delays.pop_front());
                    tokio::time::sleep(delay.unwrap_or_default()).await;
                    axum::Json(json!({
                        "chunks": [], "tables": [], "multiVersionWarning": [], "degrades": [],
                        "confidence": {"topScore": 0.0, "scoreKind": "cosine", "margin": 0.0,
                                       "band": "low", "calibrated": true}
                    }))
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(stub)
}

// ---------------------------------------------------------------------------
// Server and client
// ---------------------------------------------------------------------------

struct Person {
    tenant: TenantId,
    user: UserId,
    token: String,
}

struct Fx {
    pool: DbPool,
    me: Person,
}

async fn person(pool: &DbPool, tenant: TenantId) -> TestResult<Person> {
    let user = new_user(pool, "run-lifecycle").await?;
    add_membership(pool, tenant, user, "admin").await?;
    Ok(Person {
        tenant,
        user,
        token: token(pool, tenant, user).await?,
    })
}

impl Fx {
    async fn new() -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = require_pg() else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 12).await?;
        let tenant = new_tenant(&pool, "run-lifecycle").await?;
        let user = new_user(&pool, "run-lifecycle").await?;
        add_membership(&pool, tenant, user, "admin").await?;
        grant_admin(&pool, tenant, user).await?;
        let me = Person {
            tenant,
            user,
            token: token(&pool, tenant, user).await?,
        };
        Ok(Some(Self { pool, me }))
    }

    /// One more server process: its own state over the same database.
    fn server(&self, stub: Option<&Stub>, redis_url: Option<&str>) -> TestResult<Router> {
        server(self.pool.clone(), stub, redis_url)
    }

    async fn chat(&self, app: &Router) -> TestResult<Uuid> {
        chat(app, &self.me.token).await
    }

    async fn run_row(&self, run: Uuid) -> TestResult<(String, bool)> {
        let mut tx = self
            .pool
            .begin_tenant(self.me.tenant, Some(self.me.user))
            .await?;
        let row =
            sqlx::query_as("SELECT status, lease_until IS NOT NULL FROM chat_runs WHERE id = $1")
                .bind(run)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Sets when the run's lease ends, instead of waiting for it.
    async fn lease(&self, run: Uuid, seconds: i32) -> TestResult {
        let mut tx = self
            .pool
            .begin_tenant(self.me.tenant, Some(self.me.user))
            .await?;
        sqlx::query(
            "UPDATE chat_runs SET lease_until = now() + make_interval(secs => $2) WHERE id = $1",
        )
        .bind(run)
        .bind(seconds)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn count(&self, sql: &str, run: Uuid) -> TestResult<i64> {
        let mut tx = self
            .pool
            .begin_tenant(self.me.tenant, Some(self.me.user))
            .await?;
        let count = sqlx::query_scalar(sql)
            .bind(run)
            .fetch_one(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(count)
    }
}

fn server(pool: DbPool, stub: Option<&Stub>, redis_url: Option<&str>) -> TestResult<Router> {
    let rantai_kb = match stub {
        Some(stub) => Some(Arc::new(RantaiKbService::with_pinned_origin(
            &stub.url, "secret",
        )?)),
        None => None,
    };
    Ok(build_router_and_openapi(AppState {
        db: Some(pool),
        llm_base_url: stub.map(|stub| Arc::from(format!("{}/v1", stub.url))),
        llm_default_model: Arc::from("stub-model"),
        rantai_kb,
        allow_loopback_mcp_for_tests: true,
        redis_url: redis_url.map(Arc::from),
        ..AppState::default()
    })
    .0)
}

async fn chat(app: &Router, token: &str) -> TestResult<Uuid> {
    let chat = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        token,
        Some(json!({"title": "Run"})),
        StatusCode::CREATED,
    )
    .await?;
    id(&chat)
}

async fn ask(app: &Router, token: &str, chat: Uuid, body: Value) -> TestResult<Response> {
    call(
        app,
        Method::POST,
        &format!("/v1/chats/{chat}/messages"),
        token,
        Some(body),
    )
    .await
}

async fn cancel(
    app: &Router,
    token: &str,
    chat: Uuid,
    run: Uuid,
) -> TestResult<(StatusCode, Value)> {
    let path = format!("/v1/chats/{chat}/runs/{run}/cancel");
    let res = call(app, Method::POST, &path, token, None).await?;
    let status = res.status();
    Ok((status, body_json(res).await?))
}

async fn stop(app: &Router, token: &str, chat: Uuid, run: Uuid) -> TestResult<String> {
    let (status, body) = cancel(app, token, chat, run).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(id(&body)?, run);
    Ok(str_at(&body, "/status")?.to_owned())
}

async fn detail(app: &Router, token: &str, chat: Uuid) -> TestResult<Value> {
    json_expect(
        app,
        Method::GET,
        &format!("/v1/chats/{chat}"),
        token,
        None,
        StatusCode::OK,
    )
    .await
}

async fn messages(app: &Router, token: &str, chat: Uuid) -> TestResult<Vec<Value>> {
    arr(&detail(app, token, chat).await?, "messages")
}

async fn active_run(app: &Router, token: &str, chat: Uuid) -> TestResult<Value> {
    Ok(at(&detail(app, token, chat).await?, "/activeRunId")?.clone())
}

fn str_at<'a>(value: &'a Value, pointer: &str) -> TestResult<&'a str> {
    at(value, pointer)?
        .as_str()
        .ok_or_else(|| format!("{pointer} is not text in {value}").into())
}

/// `role content stopped` of each stored message, which is what a reload shows.
fn shown(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            let field = |name: &str| message.get(name).and_then(Value::as_str).unwrap_or("?");
            let stopped = message.get("isStopped").and_then(Value::as_bool) == Some(true);
            format!(
                "{}: {}{}",
                field("role"),
                field("content"),
                if stopped { " (stopped)" } else { "" }
            )
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
struct Frame {
    id: Option<String>,
    event: String,
    data: Value,
}

struct Frames {
    body: Body,
    buffer: String,
}

impl Frames {
    fn of(res: Response) -> Self {
        assert_eq!(res.status(), StatusCode::OK);
        Self {
            body: res.into_body(),
            buffer: String::new(),
        }
    }

    async fn rejoin(
        app: &Router,
        token: &str,
        chat: Uuid,
        run: Uuid,
        cursor: Option<&str>,
    ) -> TestResult<Self> {
        let path = format!("/v1/chats/{chat}/runs/{run}/stream");
        let mut req = request(Method::GET, &path, token)?;
        if let Some(cursor) = cursor {
            req.headers_mut().insert("last-event-id", cursor.parse()?);
        }
        Ok(Self::of(app.clone().oneshot(req).await?))
    }

    async fn next(&mut self) -> TestResult<Option<Frame>> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let raw: String = self.buffer.drain(..end.saturating_add(2)).collect();
                let field = |name: &str| {
                    raw.lines()
                        .find_map(|line| line.strip_prefix(name))
                        .map(str::to_owned)
                };
                return Ok(Some(Frame {
                    id: field("id: "),
                    event: field("event: ").ok_or("frame without event")?,
                    data: serde_json::from_str(&field("data: ").ok_or("frame without data")?)?,
                }));
            }
            match tokio::time::timeout(LONG, self.body.frame()).await? {
                Some(frame) => {
                    if let Ok(data) = frame?.into_data() {
                        self.buffer.push_str(std::str::from_utf8(&data)?);
                    }
                }
                None => return Ok(None),
            }
        }
    }

    /// Reads up to and including the first `delta` that contains `needle`.
    async fn until(&mut self, needle: &str) -> TestResult<Vec<Frame>> {
        let mut seen = Vec::new();
        while let Some(frame) = self.next().await? {
            let found = frame.event == "delta"
                && str_at(&frame.data, "/text").is_ok_and(|text| text.contains(needle));
            seen.push(frame);
            if found {
                return Ok(seen);
            }
        }
        Err(format!("the stream ended before {needle:?}: {seen:?}").into())
    }

    async fn rest(&mut self) -> TestResult<Vec<Frame>> {
        let mut seen = Vec::new();
        while let Some(frame) = self.next().await? {
            seen.push(frame);
        }
        Ok(seen)
    }
}

fn terminals(frames: &[Frame]) -> Vec<&str> {
    frames
        .iter()
        .map(|frame| frame.event.as_str())
        .filter(|event| matches!(*event, "done" | "cancelled" | "failed"))
        .collect()
}

fn has(frames: &[Frame], event: &str) -> bool {
    frames.iter().any(|frame| frame.event == event)
}

/// Why the last frame says the run failed.
fn reason(frames: &[Frame]) -> TestResult<&str> {
    str_at(&frames.last().ok_or("no frames")?.data, "/reason")
}

fn redis() -> Option<String> {
    let url = std::env::var("REDIS_URL").ok();
    assert!(
        url.is_some() || std::env::var("CI").is_err(),
        "REDIS_URL must be set in CI"
    );
    url
}

async fn kb(app: &Router, token: &str) -> TestResult<Uuid> {
    let kb = json_expect(
        app,
        Method::POST,
        "/v1/kb",
        token,
        Some(json!({"name": "Finance", "description": ""})),
        StatusCode::CREATED,
    )
    .await?;
    id(&kb)
}

/// Waits until a stub has been called `count` times.
async fn reached(calls: &AtomicUsize, count: usize) {
    let deadline = Instant::now() + LONG;
    while calls.load(Ordering::SeqCst) < count && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the chat holds `count` messages, for a client that is no longer connected.
async fn eventually(app: &Router, token: &str, chat: Uuid, count: usize) -> TestResult<Vec<Value>> {
    let deadline = Instant::now() + LONG;
    loop {
        let stored = messages(app, token, chat).await?;
        if stored.len() >= count || Instant::now() > deadline {
            return Ok(stored);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// The turn survives the client
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_client_that_leaves_during_routing_still_gets_its_answer() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let stub = stub(
        Duration::from_millis(900),
        vec![vec![text("The answer.")]],
        Vec::new(),
    )
    .await?;
    let app = fx.server(Some(&stub), None)?;
    let chat = fx.chat(&app).await?;
    let question = json!({"content": "Question", "routing": "auto"});
    tokio::select! {
        _ = ask(&app, &fx.me.token, chat, question) => return Err("answered too soon".into()),
        () = reached(&stub.routed, 1) => {}
    }
    assert!(stub.asked().is_empty(), "the answer had not");

    let stored = eventually(&app, &fx.me.token, chat, 2).await?;
    assert_eq!(shown(&stored), ["user: Question", "assistant: The answer."]);
    Ok(())
}

#[tokio::test]
async fn an_error_before_the_first_frame_keeps_its_status_and_ends_the_run() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let app = fx.server(None, None)?;
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let body = json!({"content": "Question", "runId": run, "agentId": Uuid::now_v7()});
    let refused = ask(&app, &fx.me.token, chat, body.clone()).await?;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    let refused: Value = body_json(refused).await?;
    assert_eq!(str_at(&refused, "/error/code")?, "not_found");
    let deadline = Instant::now() + SOON;
    while fx.run_row(run).await?.0 == "running" && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fx.run_row(run).await?.0, "failed");
    let rejoined = Frames::rejoin(&app, &fx.me.token, chat, run, None)
        .await?
        .rest()
        .await?;
    assert_eq!(terminals(&rejoined), ["failed"]);

    let missing_chat = ask(&app, &fx.me.token, Uuid::now_v7(), json!({"content": "Q"})).await?;
    assert_eq!(missing_chat.status(), StatusCode::NOT_FOUND);
    Ok(())
}

// ---------------------------------------------------------------------------
// One id, one question
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_posts_with_one_run_id_ask_once() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let stub = stub(Duration::ZERO, Vec::new(), Vec::new()).await?;
    let app = fx.server(Some(&stub), None)?;
    let other = fx.server(Some(&stub), None)?;
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let body = json!({"content": "Question", "runId": run});
    let (one, two) = tokio::join!(
        ask(&app, &fx.me.token, chat, body.clone()),
        ask(&other, &fx.me.token, chat, body.clone()),
    );
    let (one, two) = (one?, two?);
    let mut statuses = [one.status().as_u16(), two.status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
    for res in [one, two] {
        if res.status() == StatusCode::OK {
            assert_eq!(
                res.headers()
                    .get("x-run-id")
                    .and_then(|id| id.to_str().ok()),
                Some(run.to_string().as_str())
            );
            assert_eq!(terminals(&Frames::of(res).rest().await?), ["done"]);
        } else {
            let body: Value = body_json(res).await?;
            assert_eq!(str_at(&body, "/error/code")?, "conflict");
        }
    }
    assert_eq!(
        ask(&app, &fx.me.token, chat, body).await?.status(),
        StatusCode::CONFLICT,
        "also after the run is over"
    );
    assert_eq!(stub.asked().len(), 1);
    assert_eq!(messages(&app, &fx.me.token, chat).await?.len(), 2);

    // A new id is a new question, and an id that is not a v7 is refused.
    let again = json!({"content": "Question", "runId": Uuid::now_v7()});
    Frames::of(ask(&app, &fx.me.token, chat, again).await?)
        .rest()
        .await?;
    assert_eq!(stub.asked().len(), 2);
    let v4 = json!({"content": "Q", "runId": "6f2b7a0e-3d5c-4f1e-9a53-0c8d1f6f2b11"});
    let refused = ask(&app, &fx.me.token, chat, v4).await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

// ---------------------------------------------------------------------------
// Stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_stop_that_overtakes_the_question_keeps_the_question_alone() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let stub = stub(Duration::ZERO, Vec::new(), Vec::new()).await?;
    let app = fx.server(Some(&stub), None)?;
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    assert_eq!(stop(&app, &fx.me.token, chat, run).await?, "cancelled");

    let body = json!({"content": "Too early", "runId": run});
    let frames = Frames::of(ask(&app, &fx.me.token, chat, body.clone()).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["cancelled"]);
    assert!(stub.asked().is_empty(), "no model may be asked");
    assert_eq!(stub.routed.load(Ordering::SeqCst), 0);
    let stored = messages(&app, &fx.me.token, chat).await?;
    assert_eq!(shown(&stored), ["user: Too early (stopped)"]);
    assert_eq!(active_run(&app, &fx.me.token, chat).await?, Value::Null);
    let last = frames.last().ok_or("no frames")?;
    assert_eq!(
        at(&last.data, "/user_message_id")?,
        at(&json!(stored), "/0/id")?
    );
    assert_eq!(at(&last.data, "/assistant_message_id")?, &Value::Null);
    assert_eq!(
        ask(&app, &fx.me.token, chat, body).await?.status(),
        StatusCode::CONFLICT,
        "the id is used up like any other"
    );

    // The chat goes on. The stopped question was never checked, so no model reads it.
    let next = Frames::of(ask(&app, &fx.me.token, chat, json!({"content": "Next"})).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&next), ["done"]);
    let asked = stub.asked();
    assert_eq!(asked.len(), 1);
    assert!(
        asked
            .iter()
            .all(|body| body.contains("Next") && !body.contains("Too early"))
    );
    let stored = messages(&app, &fx.me.token, chat).await?;
    assert_eq!(
        shown(&stored),
        ["user: Too early (stopped)", "user: Next", "assistant: fine"]
    );
    let done = next.last().ok_or("no frames")?;
    assert_eq!(
        at(&done.data, "/user_message_id")?,
        at(&json!(stored), "/1/id")?
    );
    assert_eq!(
        at(&done.data, "/assistant_message_id")?,
        at(&json!(stored), "/2/id")?
    );
    Ok(())
}

#[tokio::test]
async fn a_stop_takes_effect_while_the_turn_waits_on_routing_or_knowledge() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    for (route_delay, search_delay) in [(LONG, Duration::ZERO), (Duration::ZERO, LONG)] {
        let stub = stub(route_delay, Vec::new(), vec![search_delay]).await?;
        let app = fx.server(Some(&stub), None)?;
        let kb = kb(&app, &fx.me.token).await?;
        let chat = fx.chat(&app).await?;
        let run = Uuid::now_v7();
        let body = json!({
            "content": "Question", "runId": run, "routing": "auto", "kbIds": [kb]
        });
        let waiting = async {
            if route_delay.is_zero() {
                reached(&stub.searches, 1).await;
            } else {
                reached(&stub.routed, 1).await;
            }
            let stopped_at = Instant::now();
            stop(&app, &fx.me.token, chat, run).await?;
            TestResult::Ok(stopped_at)
        };
        let (res, stopped_at) = tokio::join!(ask(&app, &fx.me.token, chat, body), waiting);
        let frames = Frames::of(res?).rest().await?;
        assert!(stopped_at?.elapsed() < SOON);
        assert_eq!(terminals(&frames), ["cancelled"]);
        assert!(stub.asked().is_empty(), "no answer model after a stop");
        let stored = messages(&app, &fx.me.token, chat).await?;
        assert_eq!(shown(&stored), ["user: Question (stopped)"]);

        // The routing call has a time limit of its own, so the clock alone would not show that the
        // Stop ended it. A question stopped before any answer text existed is not replayed either
        // way, whether its checks answered or not.
        let next = json!({"content": "Next"});
        Frames::of(ask(&app, &fx.me.token, chat, next).await?)
            .rest()
            .await?;
        let read = stub.asked().iter().any(|body| body.contains("Question"));
        assert!(!read, "a stopped question with no answer must not replay");
    }
    Ok(())
}

#[tokio::test]
async fn a_stop_from_another_process_ends_the_model_stream_and_starts_no_tool() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let script = |pause: Duration| {
        vec![
            text(HALF),
            Say::Wait(pause),
            text(" and the rest"),
            search(),
        ]
    };
    // Control: left alone, the same answer goes on to its tool and to a second model call.
    let control = stub(Duration::ZERO, vec![script(Duration::ZERO)], Vec::new()).await?;
    let app = fx.server(Some(&control), None)?;
    let finance = kb(&app, &fx.me.token).await?;
    let chat = fx.chat(&app).await?;
    let body =
        |run: Uuid| json!({"content": "Remember I like tea", "runId": run, "kbIds": [finance]});
    let run = Uuid::now_v7();
    let frames = Frames::of(ask(&app, &fx.me.token, chat, body(run)).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["done"]);
    assert!(has(&frames, "tool_result"));
    assert_eq!((control.asked().len(), control.searches()), (2, 2));
    let jobs = "SELECT count(*) FROM memory_extraction_jobs j JOIN chat_runs r \
                ON r.session_id = j.session_id WHERE r.id = $1";
    assert_eq!(
        fx.count(jobs, run).await?,
        1,
        "a finished turn is remembered"
    );

    let stub = stub(Duration::ZERO, vec![script(LONG)], Vec::new()).await?;
    let app = fx.server(Some(&stub), None)?;
    let elsewhere = fx.server(Some(&stub), None)?;
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let mut live = Frames::of(ask(&app, &fx.me.token, chat, body(run)).await?);
    live.until("Half").await?;
    let stopped_at = Instant::now();
    assert_eq!(
        stop(&elsewhere, &fx.me.token, chat, run).await?,
        "cancelled"
    );
    let frames = live.rest().await?;
    assert!(stopped_at.elapsed() < SOON);
    assert_eq!(terminals(&frames), ["cancelled"]);
    assert!(!has(&frames, "tool_call") && !has(&frames, "tool_result"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        stub.hung_up.load(Ordering::SeqCst),
        1,
        "the model stream is closed"
    );
    assert_eq!(
        (stub.asked().len(), stub.searches()),
        (1, 1),
        "only the first call and pre-search"
    );

    let stored = messages(&app, &fx.me.token, chat).await?;
    assert_eq!(
        shown(&stored),
        [
            "user: Remember I like tea".to_owned(),
            format!("assistant: {HALF} (stopped)")
        ]
    );
    let last = frames.last().ok_or("no frames")?;
    assert_eq!(
        at(&last.data, "/assistant_message_id")?,
        at(&json!(stored), "/1/id")?
    );
    let usage =
        "SELECT COALESCE(sum(output_tokens), 0)::bigint FROM usage_events WHERE run_id = $1";
    assert!(
        fx.count(usage, run).await? > 0,
        "what was consumed is recorded"
    );
    assert_eq!(
        fx.count(jobs, run).await?,
        0,
        "a stopped turn is not remembered"
    );
    assert_eq!(
        stop(&app, &fx.me.token, chat, run).await?,
        "cancelled",
        "idempotent"
    );

    // A partial answer was checked, so the next turn can refer to it.
    Frames::of(ask(&app, &fx.me.token, chat, json!({"content": "Go on"})).await?)
        .rest()
        .await?;
    let asked = stub.asked();
    assert!(
        asked
            .last()
            .is_some_and(|body| body.contains("Half an answer"))
    );
    Ok(())
}

#[tokio::test]
async fn a_stop_during_a_tool_call_ends_the_turn_without_another_model_call() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // The first search is the one before the answer; the second is the model's own.
    let stub = stub(
        Duration::ZERO,
        vec![vec![text(HALF), search()]],
        vec![Duration::ZERO, LONG],
    )
    .await?;
    let app = fx.server(Some(&stub), None)?;
    let kb = kb(&app, &fx.me.token).await?;
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let body = json!({"content": "Question", "runId": run, "kbIds": [kb]});
    let mut live = Frames::of(ask(&app, &fx.me.token, chat, body).await?);
    live.until("Half").await?;
    reached(&stub.searches, 2).await;
    let stopped_at = Instant::now();
    stop(&app, &fx.me.token, chat, run).await?;
    let frames = live.rest().await?;
    assert!(stopped_at.elapsed() < SOON);
    assert_eq!(terminals(&frames), ["cancelled"]);
    assert_eq!(stub.asked().len(), 1);
    let stored = messages(&app, &fx.me.token, chat).await?;
    assert_eq!(
        shown(&stored),
        [
            "user: Question".to_owned(),
            format!("assistant: {HALF} (stopped)")
        ]
    );
    Ok(())
}

#[tokio::test]
async fn nobody_else_can_stop_a_run_or_learn_that_it_exists() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let colleague = person(&fx.pool, fx.me.tenant).await?;
    let stranger = person(&fx.pool, new_tenant(&fx.pool, "run-stranger").await?).await?;
    let stub = stub(
        Duration::ZERO,
        vec![vec![
            text("Going"),
            Say::Wait(Duration::from_millis(1500)),
            text(" on"),
        ]],
        Vec::new(),
    )
    .await?;
    let app = fx.server(Some(&stub), None)?;
    let chat_id = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let body = json!({"content": "Question", "runId": run});
    let mut live = Frames::of(ask(&app, &fx.me.token, chat_id, body.clone()).await?);
    live.until("Going").await?;
    for other in [&colleague, &stranger] {
        for id in [run, Uuid::now_v7()] {
            let (status, _) = cancel(&app, &other.token, chat_id, id).await?;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        let path = format!("/v1/chats/{chat_id}/runs/{run}/stream");
        let res = call(&app, Method::GET, &path, &other.token, None).await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        // The same id in a chat of their own is simply theirs.
        let own = chat(&app, &other.token).await?;
        let res = ask(&app, &other.token, own, body.clone()).await?;
        assert_eq!(terminals(&Frames::of(res).rest().await?), ["done"]);
    }
    let own = fx.chat(&app).await?;
    assert_eq!(
        stop(&app, &fx.me.token, own, run).await?,
        "cancelled",
        "another chat of mine"
    );
    let frames = live.rest().await?;
    assert_eq!(terminals(&frames), ["done"], "none of that touched the run");
    let stored = messages(&app, &fx.me.token, chat_id).await?;
    assert_eq!(shown(&stored), ["user: Question", "assistant: Going on"]);
    assert_eq!(
        stop(&app, &fx.me.token, chat_id, run).await?,
        "completed",
        "its owner may ask"
    );
    Ok(())
}

#[tokio::test]
async fn personal_data_in_a_stopped_answer_is_stored_masked() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let stub = stub(
        Duration::ZERO,
        vec![vec![
            text("Write to budi.santoso@example.com today, "),
            text("he knows more"),
            Say::Wait(LONG),
        ]],
        Vec::new(),
    )
    .await?;
    let app = fx.server(Some(&stub), None)?;
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let mut live = Frames::of(
        ask(
            &app,
            &fx.me.token,
            chat,
            json!({"content": "Who?", "runId": run}),
        )
        .await?,
    );
    let mut frames = live.until("Write").await?;
    stop(&app, &fx.me.token, chat, run).await?;
    frames.extend(live.rest().await?);
    assert_eq!(terminals(&frames), ["cancelled"]);
    let stored = messages(&app, &fx.me.token, chat).await?;
    let answer = str_at(&json!(stored), "/1/content")?.to_owned();
    assert!(
        answer.contains("Write to ["),
        "the partial answer is kept: {answer}"
    );
    assert!(!answer.contains("budi.santoso"), "{answer}");
    assert!(!format!("{frames:?}").contains("budi.santoso"));
    Ok(())
}

#[tokio::test]
async fn a_stop_racing_the_natural_end_gives_one_end() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let app = fx.server(None, None)?;
    let elsewhere = fx.server(None, None)?;
    let mut ends = Vec::new();
    for delay in 0..16_u64 {
        let chat = fx.chat(&app).await?;
        let run = Uuid::now_v7();
        let body = json!({"content": "Question", "runId": run});
        let answer = async {
            Frames::of(ask(&app, &fx.me.token, chat, body).await?)
                .rest()
                .await
        };
        let stop = async {
            tokio::time::sleep(Duration::from_millis(
                delay.saturating_mul(delay).saturating_mul(3),
            ))
            .await;
            stop(&elsewhere, &fx.me.token, chat, run).await
        };
        let (frames, answered) = tokio::join!(answer, stop);
        let (frames, answered) = (frames?, answered?);
        let (status, _) = fx.run_row(run).await?;
        let event = if status == "completed" {
            "done"
        } else {
            "cancelled"
        };
        assert_eq!(terminals(&frames), [event], "status {status}");
        assert_eq!(
            answered, status,
            "the answer to the stop is the end of the run"
        );
        let stored = messages(&app, &fx.me.token, chat).await?;
        let marked = shown(&stored)
            .iter()
            .any(|line| line.ends_with("(stopped)"));
        assert_eq!(marked, status == "cancelled");
        ends.push(status);
    }
    assert!(ends.iter().any(|end| end == "cancelled"), "{ends:?}");
    assert!(ends.iter().any(|end| end == "completed"), "{ends:?}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Reconnect
// ---------------------------------------------------------------------------

/// Takes one frame out of the shared log.
async fn forget_frame(url: &str, chat: Uuid, run: Uuid, seq: u64) -> TestResult {
    let address = url.trim_start_matches("redis://").trim_end_matches('/');
    let mut redis = tokio::net::TcpStream::connect(address).await?;
    let entry = seq.saturating_add(1);
    redis
        .write_all(format!("XDEL rantai:stream:{chat}:{run} {entry}-0\r\n").as_bytes())
        .await?;
    let mut reply = [0_u8; 4];
    redis.read_exact(&mut reply).await?;
    assert_eq!(&reply, b":1\r\n", "the frame was there");
    Ok(())
}

async fn rejoins_mid_answer(redis_url: Option<&str>) -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let script = (0..60)
        .flat_map(|word| {
            [
                Say::Text(format!("word{word:02} ")),
                Say::Wait(Duration::from_millis(15)),
            ]
        })
        .collect();
    let stub = stub(Duration::ZERO, vec![script], Vec::new()).await?;
    let app = fx.server(Some(&stub), redis_url)?;
    // Without Redis only the process that runs the turn can be rejoined.
    let elsewhere = match redis_url {
        Some(_) => fx.server(Some(&stub), redis_url)?,
        None => app.clone(),
    };
    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let body = json!({"content": "Question", "runId": run});
    let mut whole = Frames::of(ask(&app, &fx.me.token, chat, body).await?);
    let mut uninterrupted = whole.until("word05").await?;
    // A client that opens the chat now learns which run to follow.
    assert_eq!(active_run(&app, &fx.me.token, chat).await?, json!(run));
    let cursor = uninterrupted
        .last()
        .and_then(|frame| frame.id.clone())
        .ok_or("no cursor")?;
    let seen = uninterrupted.len();
    let rejoin = |cursor: Option<String>| {
        let (elsewhere, token) = (elsewhere.clone(), fx.me.token.clone());
        async move {
            let mut joined =
                Frames::rejoin(&elsewhere, &token, chat, run, cursor.as_deref()).await?;
            let first = joined.next().await?.ok_or("nothing to follow")?;
            let joined_at = Instant::now();
            let mut frames = vec![first];
            frames.extend(joined.rest().await?);
            TestResult::Ok((frames, joined_at.elapsed()))
        }
    };
    let (live, missed, all) = tokio::join!(whole.rest(), rejoin(Some(cursor)), rejoin(None));
    uninterrupted.extend(live?);
    let ((missed, followed_for), (all, _)) = (missed?, all?);
    assert!(
        followed_for > Duration::from_millis(200),
        "the run was still going when the client came back"
    );
    assert_eq!(terminals(&uninterrupted), ["done"]);
    assert_eq!(Some(missed.as_slice()), uninterrupted.get(seen..));
    // Without a cursor a replay starts after the `start` frame.
    assert_eq!(Some(all.as_slice()), uninterrupted.get(1..));

    // After the end there is nothing left to follow, and the stream says so by ending.
    let (again, _) = rejoin(None).await?;
    assert_eq!(again, all);
    if let Some(url) = redis_url {
        // A hole in the log: the frames around it are no use without it.
        forget_frame(url, chat, run, 5).await?;
        let (holed, _) = rejoin(None).await?;
        assert_eq!(terminals(&holed), ["failed"]);
        assert_eq!(reason(&holed)?, "replay_lost");
        assert!(holed.len() < all.len());
    }
    assert_eq!(active_run(&app, &fx.me.token, chat).await?, Value::Null);
    Ok(())
}

#[tokio::test]
async fn a_reconnect_mid_answer_on_another_process_reads_the_same_frames() -> TestResult {
    let Some(url) = redis() else {
        return Ok(());
    };
    rejoins_mid_answer(Some(&url)).await
}

#[tokio::test]
async fn a_reconnect_mid_answer_without_redis_reads_the_same_frames() -> TestResult {
    rejoins_mid_answer(None).await
}

/// Frames that are gone say nothing about the run, so the reader asks the row how it ended.
#[tokio::test]
async fn a_replay_whose_frames_are_gone_says_so_only_when_the_turn_is_stored() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let halted = || vec![text(HALF), Say::Wait(LONG)];
    let stub = stub(
        Duration::ZERO,
        vec![
            vec![text("The answer.")],
            halted(),
            vec![text(HALF), Say::Break],
        ],
        Vec::new(),
    )
    .await?;
    // Without Redis the second process has none of the frames.
    let app = fx.server(Some(&stub), None)?;
    let elsewhere = fx.server(Some(&stub), None)?;
    let token = &fx.me.token;
    let lost = async |chat: Uuid, run: Uuid| {
        fx.lease(run, 1).await?;
        let frames = Frames::rejoin(&elsewhere, token, chat, run, None)
            .await?
            .rest()
            .await?;
        assert_eq!(terminals(&frames), ["failed"]);
        TestResult::Ok(reason(&frames)?.to_owned())
    };

    let (chat, run) = (fx.chat(&app).await?, Uuid::now_v7());
    let body = json!({"content": "Question", "runId": run});
    let frames = Frames::of(ask(&app, token, chat, body).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["done"]);
    assert_eq!(lost(chat, run).await?, "replay_lost", "completed");

    let (chat, run) = (fx.chat(&app).await?, Uuid::now_v7());
    let body = json!({"content": "Question", "runId": run});
    let mut live = Frames::of(ask(&app, token, chat, body).await?);
    live.until("Half").await?;
    stop(&app, token, chat, run).await?;
    assert_eq!(terminals(&live.rest().await?), ["cancelled"]);
    assert_eq!(lost(chat, run).await?, "replay_lost", "cancelled");

    // Controls: a run that failed half-way, one that failed at once, and one that was stopped but
    // never came to store its turn.
    let (chat, run) = (fx.chat(&app).await?, Uuid::now_v7());
    let body = json!({"content": "Question", "runId": run});
    let frames = Frames::of(ask(&app, token, chat, body).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["failed"]);
    assert_eq!(lost(chat, run).await?, "the run stopped responding");

    let (chat, run) = (fx.chat(&app).await?, Uuid::now_v7());
    let body = json!({"content": "Question", "runId": run, "agentId": Uuid::now_v7()});
    let refused = ask(&app, token, chat, body).await?;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    let deadline = Instant::now() + SOON;
    while fx.run_row(run).await?.0 == "running" && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(lost(chat, run).await?, "the run stopped responding");

    let (chat, run) = (fx.chat(&app).await?, Uuid::now_v7());
    stop(&app, token, chat, run).await?;
    assert_eq!(lost(chat, run).await?, "the run stopped responding");
    Ok(())
}

/// The process is a runtime of its own, shut down in the middle of the answer.
#[test]
fn a_run_whose_process_died_ends_the_reconnect() -> TestResult {
    let (Some(url), Some((_, app_url))) = (redis(), require_pg()) else {
        return Ok(());
    };
    let survivor = tokio::runtime::Runtime::new()?;
    let Some((fx, stub)) = survivor.block_on(async {
        let Some(fx) = Fx::new().await? else {
            return Ok(None);
        };
        let script = vec![text(HALF), Say::Wait(LONG), text(" never sent")];
        TestResult::Ok(Some((
            fx,
            stub(Duration::ZERO, vec![script], Vec::new()).await?,
        )))
    })?
    else {
        return Ok(());
    };
    let run = Uuid::now_v7();
    let doomed = tokio::runtime::Runtime::new()?;
    let chat = doomed.block_on(async {
        let app = server(DbPool::connect(&app_url, 4).await?, Some(&stub), Some(&url))?;
        let chat = chat(&app, &fx.me.token).await?;
        let body = json!({"content": "Question", "runId": run});
        let mut live = Frames::of(ask(&app, &fx.me.token, chat, body).await?);
        live.until("Half").await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        TestResult::Ok(chat)
    })?;
    doomed.shutdown_background();

    survivor.block_on(async {
        let app = fx.server(Some(&stub), Some(&url))?;
        // What the lease would say after its 30 seconds, without the wait.
        fx.lease(run, 3).await?;
        let began = Instant::now();
        let frames = Frames::rejoin(&app, &fx.me.token, chat, run, None)
            .await?
            .rest()
            .await?;
        assert!(
            began.elapsed() > Duration::from_secs(1),
            "a live lease is waited for"
        );
        assert!(began.elapsed() < Duration::from_secs(10));
        assert_eq!(terminals(&frames), ["failed"]);
        assert_eq!(reason(&frames)?, "the run stopped responding");
        assert!(
            format!("{frames:?}").contains("Half an answer"),
            "{frames:?}"
        );
        Ok(())
    })
}
