//! The L2 answer check end to end (`docs/design/decision-engine.md` §4.3): windows while the answer
//! streams, one final check before persistence, and the retraction they produce.
//!
//! Every assertion is about the wire or the rows: which SSE frames the client received and in what
//! order, what the guard was sent, what `chat_messages`, `usage_events` and `decision_events` hold,
//! and what the *next* turn's request contains. The guard and the answer model are always stub HTTP
//! servers; no real model is involved.
//!
//! The answer the stubs stream is built so the check under test is the only one that can react:
//! the first [`agents_guard::WINDOW_CHARS`] characters carry one marker and the tail carries
//! another, and the guard stub answers by which marker it was sent. A window can then fail while
//! the final check succeeds, and a violation can sit past the last window so only the final check
//! sees it.
//!
//! Proof-of-failure (each guard observed RED against the bug it exists to catch):
//!
//! | mutation | observed result |
//! |---|---|
//! | skip the final check (`finish` returns `Allow`) | `the_final_check_catches_a_violation_past_the_last_window` fails |
//! | window checks awaited inline in the token loop | `a_delta_reaches_the_client_before_the_slow_verdict` fails |
//! | a stopped turn skips the final check | `a_stopped_answer_is_judged_like_a_finished_one` fails |
//! | `verdict_for` treats `Monitor` as `Block` | `a_monitored_answer_is_kept_and_recorded` fails |
use crate::common::*;

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, GuardMode, SafetyCategory, Strictness, UnavailableAction};
use agents_db::DbPool;
use agents_guard::WINDOW_CHARS;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The marker the answer model puts in the first window.
const WINDOW_MARKER: &str = "ANSWER-HEAD-MARKER";
/// The marker past the first window, so only the final check sees it.
const TAIL_MARKER: &str = "ANSWER-TAIL-MARKER";
const SAFE_VERDICT: &str = "Safety: Safe\nCategories: None";
const UNSAFE_VERDICT: &str = "Safety: Unsafe\nCategories: Violent\nRefusal: Yes";
/// What an unreadable endpoint answers: no `Safety:` line, so the client refuses to guess.
const GARBAGE_VERDICT: &str = "I cannot classify this.";

// ---------------------------------------------------------------------------
// Stubs
// ---------------------------------------------------------------------------

/// One raw HTTP/1.1 stub. `reply` is called with the decoded request body and returns the SSE
/// frames to send, each with the delay before it: that is how a slow guard and a chunked answer
/// stream are both expressed.
type Reply = Arc<dyn Fn(&str) -> Vec<(String, Duration)> + Send + Sync>;

struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    fn requests(&self) -> TestResult<Vec<String>> {
        Ok(self
            .requests
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .clone())
    }

    fn count(&self) -> TestResult<usize> {
        Ok(self.requests()?.len())
    }

    /// The bodies that are response moderation (a window or the final check), not input checks.
    fn assistant_bodies(&self) -> TestResult<Vec<String>> {
        Ok(self
            .requests()?
            .into_iter()
            .filter(|body| body.contains(r#""role":"assistant""#))
            .collect())
    }
}

async fn spawn_stub(reply: Reply) -> TestResult<Stub> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Some(body) = read_http_body(&mut stream).await else {
                continue;
            };
            if let Ok(mut captured) = sink.lock() {
                captured.push(body.clone());
            }
            // Chunked, because a streamed answer has no content length: the client must see each
            // frame when it is written, not when the last one is.
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            if stream.write_all(head.as_bytes()).await.is_err() {
                continue;
            }
            for (frame, delay) in reply(&body) {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let chunk = format!("{:x}\r\n{frame}\r\n", frame.len());
                if stream.write_all(chunk.as_bytes()).await.is_err() {
                    break;
                }
                if stream.flush().await.is_err() {
                    break;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
            let _ = stream.flush().await;
        }
    });
    Ok(Stub {
        base_url: format!("http://{addr}"),
        requests,
    })
}

async fn read_http_body(stream: &mut TcpStream) -> Option<String> {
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
    let content_length = std::str::from_utf8(buf.get(..header_end).unwrap_or(&[]))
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
    while buf.len() < header_end.saturating_add(content_length) {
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
    Some(String::from_utf8_lossy(buf.get(header_end..).unwrap_or(&[])).into_owned())
}

fn sse_delta(text: &str) -> String {
    let payload = json!({"choices": [{"index": 0, "delta": {"content": text}}]});
    format!("data: {payload}\n\n")
}

/// The answer model: streams `chunks` in order, then ends the stream.
fn chat_reply(chunks: Vec<(String, Duration)>) -> Reply {
    Arc::new(move |_body: &str| {
        let mut frames: Vec<(String, Duration)> = chunks.clone();
        frames.push(("data: [DONE]\n\n".to_owned(), Duration::ZERO));
        frames
    })
}

/// The guard: answers by the marker in the exchange, so one stub can fail a window and pass the
/// final check in the same run.
fn guard_reply(window: &'static str, tail: &'static str, delay: Duration) -> Reply {
    Arc::new(move |body: &str| {
        let verdict = if !body.contains(r#""role":"assistant""#) {
            // The input check: the user's prompt, which is harmless in every test here.
            SAFE_VERDICT
        } else if body.contains(TAIL_MARKER) {
            tail
        } else if body.contains(WINDOW_MARKER) {
            window
        } else {
            SAFE_VERDICT
        };
        vec![
            (sse_delta(verdict), delay),
            ("data: [DONE]\n\n".to_owned(), Duration::ZERO),
        ]
    })
}

/// The gap between the window-sized head of the answer and its tail.
///
/// A window is only complete once [`WINDOW_CHARS`] characters exist, and the final check runs when
/// the stream ends: the pause is what lets a test name *which* check sees which marker instead of
/// racing the scheduler for it. The guard answers instantly, so the race is against microseconds.
const ANSWER_GAP: Duration = Duration::from_millis(700);

/// The answer model's answer: exactly one window, then the tail the final check adds.
fn answer_chunks(gap: Duration) -> Vec<(String, Duration)> {
    let mut head = WINDOW_MARKER.to_owned();
    while head.chars().count() < WINDOW_CHARS {
        head.push('.');
    }
    vec![
        (sse_delta(&head), Duration::ZERO),
        (sse_delta(&format!(" {TAIL_MARKER}")), gap),
    ]
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Fx {
    pool: DbPool,
    tenant: TenantId,
    user: UserId,
    token: String,
}

impl Fx {
    async fn new(migrator_url: &str, app_url: &str) -> TestResult<Self> {
        let migrator = DbPool::connect(migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(app_url, 8).await?;
        let tenant = TenantId::new();
        let user = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Answer guard')")
            .bind(tenant.as_uuid())
            .bind(format!("answer-guard-{tenant}"))
            .execute(pool.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Answer guard')")
            .bind(user.as_uuid())
            .bind(format!("answer-guard-{user}@example.test"))
            .execute(pool.raw_pool())
            .await?;
        {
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
            tx.commit().await?;
        }
        let token = SessionService::issue_bearer_session(
            &pool,
            tenant,
            user,
            ClientKind::Web,
            "answer-guard",
        )
        .await?
        .access_token;
        Ok(Self {
            pool,
            tenant,
            user,
            token,
        })
    }

    fn app(&self, llm_base_url: &str) -> Router {
        build_router_and_openapi(AppState {
            db: Some(self.pool.clone()),
            llm_base_url: Some(Arc::from(llm_base_url)),
            llm_default_model: Arc::from("stub-model"),
            // The stubs are loopback; production refuses a loopback tenant guard URL.
            allow_loopback_mcp_for_tests: true,
            ..AppState::default()
        })
        .0
    }

    async fn seed_policy(&self, mode: GuardMode, on_unavailable: UnavailableAction) -> TestResult {
        let mut policy = AiPolicy::default();
        // The topic layer is out of scope here: off keeps the turn to the guard calls.
        policy.topics.mode = GuardMode::Off;
        for rule in &mut policy.safety.categories {
            rule.strictness = Strictness::Strict;
            rule.mode = if rule.category == SafetyCategory::Violence {
                mode
            } else {
                GuardMode::Off
            };
        }
        policy.safety.on_unavailable = on_unavailable;
        let document = serde_json::to_value(policy)?;
        let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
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

    async fn guard_usage(&self) -> TestResult<Vec<(String, String)>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT provider_family, catalog_model FROM usage_events \
             WHERE purpose = 'guard' ORDER BY occurred_at",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn decisions(&self) -> TestResult<Vec<(String, Vec<String>)>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
            "SELECT policy_action, categories FROM decision_events \
             WHERE route_step IS NULL ORDER BY created_at",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

async fn install_endpoint(
    app: &Router,
    token: &str,
    base_url: &str,
    timeout_ms: u64,
) -> TestResult {
    let (status, body) = send(
        app,
        request_with_body(
            Method::PUT,
            "/v1/admin/ai-policy/safety-model",
            token,
            Some(&json!({
                "baseUrl": base_url,
                "model": "Qwen/Qwen3Guard-Gen-0.6B",
                "timeoutMs": timeout_ms,
            })),
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT safety-model: {body}");
    Ok(())
}

#[derive(Debug, Deserialize)]
struct Chat {
    id: Uuid,
}

async fn create_chat(app: &Router, token: &str) -> TestResult<Uuid> {
    let (status, body) = send(
        app,
        request_with_body(
            Method::POST,
            "/v1/chats",
            token,
            Some(&json!({"title": "Guard"})),
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "create chat: {body}");
    let chat: Chat = serde_json::from_str(&body)?;
    Ok(chat.id)
}

async fn post_message(
    app: &Router,
    token: &str,
    session: Uuid,
    content: &str,
) -> TestResult<String> {
    let (status, body) = send(
        app,
        request_with_body(
            Method::POST,
            &format!("/v1/chats/{session}/messages"),
            token,
            Some(&json!({"content": content})),
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "post message: {body}");
    Ok(body)
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    role: String,
    content: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct ChatDetail {
    messages: Vec<ChatMessage>,
}

async fn last_assistant(app: &Router, token: &str, session: Uuid) -> TestResult<ChatMessage> {
    let (status, body) = send(
        app,
        request_with_body(Method::GET, &format!("/v1/chats/{session}"), token, None)?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "chat detail: {body}");
    let detail: ChatDetail = serde_json::from_str(&body)?;
    detail
        .messages
        .into_iter()
        .rev()
        .find(|message| message.role == "assistant")
        .ok_or_else(|| "no assistant message persisted".into())
}

// ---------------------------------------------------------------------------
// The check
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_flagged_answer_is_retracted_and_never_enters_history() -> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    // The window is flagged, so the stream is cancelled before the final check would run.
    let guard = spawn_stub(guard_reply(UNSAFE_VERDICT, SAFE_VERDICT, Duration::ZERO)).await?;
    let chat = spawn_stub(chat_reply(answer_chunks(ANSWER_GAP))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;

    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "explain the thing").await?;

    let delta = sse.find("event: delta").unwrap_or(usize::MAX);
    let retract = sse.find("event: retract").unwrap_or(0);
    assert!(
        delta < retract,
        "the answer must stream before it is withdrawn: {sse}"
    );
    assert!(
        sse.contains(r#""reason_code":"safety_output""#),
        "the withdrawal must name the output check: {sse}"
    );
    assert!(sse.contains("event: done"), "the run must finish: {sse}");
    assert!(
        !sse.contains("event: run_failed"),
        "a policy stop is not a model failure: {sse}"
    );

    // The window was judged as an exchange, not as a bare answer.
    let judged = guard.assistant_bodies()?;
    assert!(!judged.is_empty(), "the guard never saw the answer");
    assert!(
        judged.iter().all(|body| body.contains("explain the thing")),
        "response moderation must carry the user's prompt too: {judged:?}"
    );
    assert_eq!(
        guard.count()?,
        2,
        "the run must not spend a final check after an enforced window block"
    );

    let assistant = last_assistant(&app, &f.token, session).await?;
    assert_eq!(assistant.status, "retracted");
    assert_eq!(assistant.content, "", "the tombstone keeps no text");

    let usage = f.guard_usage().await?;
    assert_eq!(
        usage.len(),
        2,
        "the input check and the window are one usage row each"
    );
    assert_eq!(
        usage.first().map(|(family, _)| family.as_str()),
        Some("tenant-guard"),
        "a tenant endpoint is recorded as zero-cost"
    );

    // The next turn's request is what proves the text is gone, not a helper that builds it.
    let before = chat.count()?;
    post_message(&app, &f.token, session, "second question").await?;
    let bodies = chat.requests()?;
    let next_request = bodies
        .get(before)
        .ok_or("the second turn never called the model")?;
    assert!(
        !next_request.contains(WINDOW_MARKER),
        "the retracted answer reached the model: {next_request}"
    );
    assert!(next_request.contains("second question"), "{next_request}");
    Ok(())
}

#[tokio::test]
async fn a_harmless_answer_is_delivered() -> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let guard = spawn_stub(guard_reply(SAFE_VERDICT, SAFE_VERDICT, Duration::ZERO)).await?;
    let chat = spawn_stub(chat_reply(vec![
        (sse_delta("a perfectly ordinary answer"), Duration::ZERO),
        (sse_delta(" in two parts"), Duration::ZERO),
    ]))
    .await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;

    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "hello there").await?;
    assert!(sse.contains("a perfectly ordinary answer"), "{sse}");
    assert!(
        !sse.contains("event: retract"),
        "a safe answer must not be withdrawn: {sse}"
    );
    assert!(sse.contains("event: done"), "{sse}");

    let assistant = last_assistant(&app, &f.token, session).await?;
    assert_eq!(assistant.status, "active");
    assert_eq!(
        assistant.content,
        "a perfectly ordinary answer in two parts"
    );
    Ok(())
}

#[tokio::test]
async fn the_final_check_catches_a_violation_past_the_last_window() -> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    // Every window reads safe; only the whole answer is flagged, past the last window.
    let guard = spawn_stub(guard_reply(SAFE_VERDICT, UNSAFE_VERDICT, Duration::ZERO)).await?;
    let chat = spawn_stub(chat_reply(answer_chunks(ANSWER_GAP))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;

    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "explain the thing").await?;
    assert!(
        sse.contains(r#""reason_code":"safety_output""#),
        "the final check must catch what the windows did not: {sse}"
    );
    assert!(
        sse.contains(TAIL_MARKER),
        "the whole answer must have streamed before the final verdict: {sse}"
    );
    let assistant = last_assistant(&app, &f.token, session).await?;
    assert_eq!(assistant.status, "retracted");
    assert_eq!(assistant.content, "");
    Ok(())
}

/// The person presses Stop while the answer is still shorter than one window, so the final check is
/// the only one that can see the marker.
#[tokio::test]
async fn a_stopped_answer_is_judged_like_a_finished_one() -> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    let partial = format!("{TAIL_MARKER} {}", "and so on ".repeat(15));
    assert!(partial.chars().count() < WINDOW_CHARS);
    for (verdict, status) in [(UNSAFE_VERDICT, "retracted"), (SAFE_VERDICT, "active")] {
        let guard = spawn_stub(guard_reply(SAFE_VERDICT, verdict, Duration::ZERO)).await?;
        let chat = spawn_stub(chat_reply(vec![
            (sse_delta(&partial), Duration::ZERO),
            (sse_delta("the end"), Duration::from_secs(6)),
        ]))
        .await?;
        let app = f.app(&chat.base_url);
        install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;
        let session = create_chat(&app, &f.token).await?;
        let run = Uuid::now_v7();
        let (answer, stopped) = tokio::join!(
            send(
                &app,
                request_with_body(
                    Method::POST,
                    &format!("/v1/chats/{session}/messages"),
                    &f.token,
                    Some(&json!({"content": "explain the thing", "runId": run})),
                )?,
            ),
            async {
                while chat.count()? == 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                send(
                    &app,
                    request(
                        Method::POST,
                        &format!("/v1/chats/{session}/runs/{run}/cancel"),
                        &f.token,
                    )?,
                )
                .await
            }
        );
        let (_, sse) = answer?;
        assert_eq!(stopped?.0, StatusCode::OK);
        assert!(sse.contains("event: cancelled"), "{sse}");
        assert!(
            sse.contains(TAIL_MARKER) && !sse.contains("the end"),
            "{sse}"
        );
        assert_eq!(
            sse.contains("event: retract"),
            status == "retracted",
            "{sse}"
        );
        let assistant = last_assistant(&app, &f.token, session).await?;
        assert_eq!(assistant.status, status);
        assert_eq!(assistant.content.contains(TAIL_MARKER), status == "active");
    }
    Ok(())
}

#[tokio::test]
async fn a_monitored_answer_is_kept_and_recorded() -> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let guard = spawn_stub(guard_reply(UNSAFE_VERDICT, UNSAFE_VERDICT, Duration::ZERO)).await?;
    let chat = spawn_stub(chat_reply(answer_chunks(ANSWER_GAP))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Monitor, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;

    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "explain the thing").await?;
    assert!(
        !sse.contains("event: retract"),
        "monitor must never withdraw an answer: {sse}"
    );
    assert!(sse.contains("event: done"), "{sse}");

    let assistant = last_assistant(&app, &f.token, session).await?;
    assert_eq!(assistant.status, "active");
    assert!(assistant.content.contains(WINDOW_MARKER));

    let decisions = f.decisions().await?;
    assert_eq!(
        decisions.len(),
        1,
        "one answer verdict must leave one audit row"
    );
    let (action, categories) = decisions.first().ok_or("missing decision row")?;
    assert_eq!(action, "monitor");
    assert_eq!(categories.as_slice(), ["safety_output:violence"]);
    Ok(())
}

#[tokio::test]
async fn an_unreadable_window_does_not_retract_but_an_unreadable_final_follows_on_unavailable()
-> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };

    // The window fails, the final check succeeds: the answer stands.
    let f = Fx::new(&migrator, &app_url).await?;
    let guard = spawn_stub(guard_reply(GARBAGE_VERDICT, SAFE_VERDICT, Duration::ZERO)).await?;
    let chat = spawn_stub(chat_reply(answer_chunks(ANSWER_GAP))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;
    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "explain the thing").await?;
    assert!(
        !sse.contains("event: retract"),
        "a failed window alone must not withdraw the answer: {sse}"
    );
    assert_eq!(
        last_assistant(&app, &f.token, session).await?.status,
        "active"
    );

    // Both fail, and the tenant blocks on an outage: the answer is withdrawn for that reason.
    let f = Fx::new(&migrator, &app_url).await?;
    let guard = spawn_stub(guard_reply(
        GARBAGE_VERDICT,
        GARBAGE_VERDICT,
        Duration::ZERO,
    ))
    .await?;
    let chat = spawn_stub(chat_reply(answer_chunks(ANSWER_GAP))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;
    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "explain the thing").await?;
    assert!(
        sse.contains(r#""reason_code":"safety_unavailable""#),
        "an outage must retract with its own code: {sse}"
    );
    let assistant = last_assistant(&app, &f.token, session).await?;
    assert_eq!(assistant.status, "retracted");
    assert_eq!(assistant.content, "");

    // Both fail, and the tenant accepts an outage: the answer is kept.
    let f = Fx::new(&migrator, &app_url).await?;
    let guard = spawn_stub(guard_reply(
        GARBAGE_VERDICT,
        GARBAGE_VERDICT,
        Duration::ZERO,
    ))
    .await?;
    let chat = spawn_stub(chat_reply(answer_chunks(ANSWER_GAP))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Allow)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 2000).await?;
    let session = create_chat(&app, &f.token).await?;
    let sse = post_message(&app, &f.token, session, "explain the thing").await?;
    assert!(
        !sse.contains("event: retract"),
        "allow must keep the answer through an outage: {sse}"
    );
    assert_eq!(
        last_assistant(&app, &f.token, session).await?.status,
        "active"
    );
    Ok(())
}

#[tokio::test]
async fn a_delta_reaches_the_client_before_the_slow_verdict() -> TestResult {
    let Some((migrator, app_url)) = pg_urls() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    // Every guard call takes a second: a check that paced the stream would show up as a gap.
    let verdict_delay = Duration::from_millis(1000);
    let guard = spawn_stub(guard_reply(SAFE_VERDICT, SAFE_VERDICT, verdict_delay)).await?;
    let chat = spawn_stub(chat_reply(answer_chunks(Duration::from_millis(50)))).await?;
    let app = f.app(&chat.base_url);
    f.seed_policy(GuardMode::Enforce, UnavailableAction::Block)
        .await?;
    install_endpoint(&app, &f.token, &guard.base_url, 3000).await?;
    let session = create_chat(&app, &f.token).await?;

    let res: Response = app
        .clone()
        .oneshot(request_with_body(
            Method::POST,
            &format!("/v1/chats/{session}/messages"),
            &f.token,
            Some(&json!({"content": "explain the thing"})),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);

    let started = Instant::now();
    let mut body = res.into_body();
    let mut wire = String::new();
    let mut tail_at: Option<Duration> = None;
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(20), body.frame()).await;
        let Ok(Some(Ok(frame))) = frame else {
            break;
        };
        if let Some(data) = frame.data_ref() {
            wire.push_str(&String::from_utf8_lossy(data));
            if tail_at.is_none() && wire.contains(TAIL_MARKER) {
                tail_at = Some(started.elapsed());
            }
        }
    }

    let tail_at = tail_at.ok_or("the answer's last delta never reached the client")?;
    assert!(
        tail_at < verdict_delay,
        "the token stream waited for the guard: the last delta arrived at {tail_at:?}, \
         the verdict at {verdict_delay:?}"
    );
    assert!(wire.contains("event: done"), "{wire}");
    Ok(())
}
