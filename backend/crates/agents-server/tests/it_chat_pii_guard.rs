//! The tenant's L0 personal-data rules on a real chat turn (design §4.1, §4.3).
//!
//! Every assertion is about what the stub model was sent or what the client and database actually
//! hold, never about the helper that produced it: the input test reads the captured request body,
//! the output tests read the SSE frames and the persisted message, and the blocked-input test
//! proves the stub was never called at all.
//!
//! Proof-of-failure: removing the `&input.masked` argument in `chats/chat_stream.rs` (passing the
//! raw `&content` instead) makes `masked_nik_reaches_the_model…` and
//! `history_user_personal_data_is_masked…` fail while the stored-message assertions still pass.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, BuiltinEntity, PiiAction};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const NIK: &str = "3171011708450001";
const JWT_PREFIX: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9";

struct Fixture {
    pool: DbPool,
    tenant: TenantId,
    user: UserId,
    token: String,
}

struct StubLlm {
    base_url: String,
    captured: Arc<Mutex<Vec<String>>>,
}

impl StubLlm {
    fn request_count(&self) -> TestResult<usize> {
        let captured = self.captured.lock().map_err(|_| "stub lock poisoned")?;
        Ok(captured.len())
    }

    /// Requests that are chat turns, not the per-turn decision call.
    ///
    /// Since the router landed, every turn carries a decision request too (the tenant's default
    /// topic policy is monitor with the injection check on). The guard tests are about what the
    /// answer model saw, so they count the requests without a `response_format`.
    fn chat_requests(&self) -> TestResult<Vec<String>> {
        let captured = self.captured.lock().map_err(|_| "stub lock poisoned")?;
        Ok(captured
            .iter()
            .filter(|body| !body.contains("\"response_format\""))
            .cloned()
            .collect())
    }

    fn last_chat_request(&self) -> TestResult<String> {
        self.chat_requests()?
            .last()
            .cloned()
            .ok_or_else(|| "the chat model was never called".into())
    }
}

async fn spawn_stub_llm(chunks: &[String]) -> TestResult<StubLlm> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let chunks = chunks.to_vec();
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_body(&mut stream).await else {
                continue;
            };
            if let Ok(mut bodies) = sink.lock() {
                bodies.push(body);
            }
            let mut sse = String::new();
            for chunk in &chunks {
                let payload = serde_json::json!({
                    "choices": [{"index": 0, "delta": {"content": chunk}}]
                });
                sse.push_str("data: ");
                sse.push_str(&payload.to_string());
                sse.push_str("\n\n");
            }
            sse.push_str("data: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            if stream.write_all(response.as_bytes()).await.is_ok() {
                let _ = stream.flush().await;
            }
        }
    });
    Ok(StubLlm {
        base_url: format!("http://{addr}"),
        captured,
    })
}

async fn read_http_body(stream: &mut tokio::net::TcpStream) -> Option<String> {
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

fn pg_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

async fn fixture(migrator_url: &str, app_url: &str, label: &str) -> TestResult<Fixture> {
    let migrator = DbPool::connect(migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(app_url, 4).await?;
    let tenant = TenantId::new();
    let user = UserId::new();
    let slug = format!("{label}-{}", tenant);
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'PII guard')")
        .bind(tenant.as_uuid())
        .bind(&slug)
        .execute(pool.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'PII guard')")
        .bind(user.as_uuid())
        .bind(format!("{}-{slug}@example.test", user.as_uuid()))
        .execute(pool.raw_pool())
        .await?;
    {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'member')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let token =
        SessionService::issue_bearer_session(&pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token;
    Ok(Fixture {
        pool,
        tenant,
        user,
        token,
    })
}

fn app_for(f: &Fixture, base_url: &str) -> Router {
    build_router_and_openapi(AppState {
        db: Some(f.pool.clone()),
        llm_base_url: Some(Arc::from(base_url)),
        llm_default_model: Arc::from("stub-model"),
        ..AppState::default()
    })
    .0
}

async fn set_policy(f: &Fixture, policy: &AiPolicy) -> TestResult {
    let document = sqlx::types::Json(policy.clone());
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.user)).await?;
    sqlx::query(
        "INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1) \
         ON CONFLICT (tenant_id) DO UPDATE SET policy = $2, version = 1",
    )
    .bind(f.tenant.as_uuid())
    .bind(&document)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

fn request(
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> TestResult<Request<Body>> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(value) => Ok(builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))?),
        None => Ok(builder.body(Body::empty())?),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chat {
    id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessage {
    role: String,
    content: String,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatDetail {
    messages: Vec<ChatMessage>,
}

async fn body_text(res: Response) -> TestResult<String> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

async fn create_chat(app: &Router, token: &str) -> TestResult<uuid::Uuid> {
    let created = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/chats",
            token,
            Some(serde_json::json!({"title": "PII guard"})),
        )?)
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let chat: Chat = serde_json::from_slice(&created.into_body().collect().await?.to_bytes())?;
    Ok(chat.id)
}

async fn post_message(
    app: &Router,
    token: &str,
    session: uuid::Uuid,
    content: &str,
) -> TestResult<String> {
    let posted = app
        .clone()
        .oneshot(request(
            Method::POST,
            &format!("/v1/chats/{session}/messages"),
            token,
            Some(serde_json::json!({"content": content})),
        )?)
        .await?;
    assert_eq!(posted.status(), StatusCode::OK);
    body_text(posted).await
}

async fn chat_detail(app: &Router, token: &str, session: uuid::Uuid) -> TestResult<ChatDetail> {
    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            &format!("/v1/chats/{session}"),
            token,
            None,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    Ok(serde_json::from_slice(
        &res.into_body().collect().await?.to_bytes(),
    )?)
}

fn last_assistant(detail: &ChatDetail) -> TestResult<&ChatMessage> {
    detail
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant")
        .ok_or_else(|| "no assistant message persisted".into())
}

async fn usage_events(f: &Fixture) -> TestResult<i64> {
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.user)).await?;
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM usage_events WHERE tenant_id = $1")
        .bind(f.tenant.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(count)
}

fn default_policy_with_secret_output_block() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Secret {
            rule.output = PiiAction::Block;
        }
    }
    policy
}

#[tokio::test]
async fn masked_nik_reaches_the_model_while_the_stored_turn_keeps_it() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let stub = spawn_stub_llm(&["stub answer".to_owned()]).await?;
    let f = fixture(&migrator_url, &app_url, "pii-input-mask").await?;
    let app = app_for(&f, &stub.base_url);
    let session = create_chat(&app, &f.token).await?;

    let sse = post_message(&app, &f.token, session, &format!("NIK saya {NIK}")).await?;
    assert!(sse.contains("event: done"), "run did not finish: {sse}");

    let request = stub.last_chat_request()?;
    assert!(
        request.contains("[NIK]"),
        "the model must receive the masked value: {request}"
    );
    assert!(
        !request.contains(NIK),
        "the model received the raw NIK: {request}"
    );

    let detail = chat_detail(&app, &f.token, session).await?;
    let user = detail
        .messages
        .iter()
        .find(|message| message.role == "user")
        .ok_or("user message missing")?;
    assert!(
        user.content.contains(NIK),
        "the stored user turn must keep the user's own text: {}",
        user.content
    );
    assert_eq!(user.content, format!("NIK saya {NIK}"));
    Ok(())
}

#[tokio::test]
async fn history_user_personal_data_is_masked_for_the_next_model_call() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let stub = spawn_stub_llm(&["stub answer".to_owned()]).await?;
    let f = fixture(&migrator_url, &app_url, "pii-history").await?;
    let app = app_for(&f, &stub.base_url);
    let session = create_chat(&app, &f.token).await?;

    let first = post_message(&app, &f.token, session, &format!("NIK saya {NIK}")).await?;
    assert!(first.contains("event: done"), "first run: {first}");
    let second = post_message(&app, &f.token, session, "apa itu?").await?;
    assert!(second.contains("event: done"), "second run: {second}");

    let request = stub.last_chat_request()?;
    assert_eq!(
        stub.chat_requests()?.len(),
        2,
        "both turns must reach the chat model"
    );
    assert!(
        request.contains("[NIK]"),
        "history must be masked for the model: {request}"
    );
    assert!(
        !request.contains(NIK),
        "the next turn replayed the raw NIK: {request}"
    );
    Ok(())
}

#[tokio::test]
async fn blocked_input_never_calls_the_model_and_persists_a_tombstone() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let stub = spawn_stub_llm(&["stub answer".to_owned()]).await?;
    let f = fixture(&migrator_url, &app_url, "pii-input-block").await?;
    let app = app_for(&f, &stub.base_url);
    let session = create_chat(&app, &f.token).await?;

    let sse = post_message(
        &app,
        &f.token,
        session,
        "my key is sk-ABCDEFGHIJKLMNOPQRSTUVWX",
    )
    .await?;
    assert!(sse.contains("event: start"), "missing start frame: {sse}");
    assert!(
        sse.contains("event: retract"),
        "missing retract frame: {sse}"
    );
    assert!(
        sse.contains(r#"{"kind":"retract","reason_code":"pii_input","slot":0}"#),
        "wrong retract frame: {sse}"
    );
    assert!(sse.contains("event: done"), "missing done frame: {sse}");
    assert_eq!(
        stub.request_count()?,
        0,
        "a refused turn must not reach the model"
    );

    let detail = chat_detail(&app, &f.token, session).await?;
    let assistant = last_assistant(&detail)?;
    assert_eq!(assistant.status, "retracted");
    assert_eq!(assistant.content, "");
    let user = detail
        .messages
        .iter()
        .find(|message| message.role == "user")
        .ok_or("user message missing")?;
    assert!(user.content.contains("sk-ABCDEFGHIJKLMNOPQRSTUVWX"));
    assert_eq!(
        usage_events(&f).await?,
        0,
        "a refused turn records no usage"
    );

    // Positive control: the same tenant and session still answer an ordinary turn.
    let after = post_message(&app, &f.token, session, "hello there").await?;
    assert!(after.contains("event: done"), "control run: {after}");
    assert_eq!(
        stub.chat_requests()?.len(),
        1,
        "the control turn must reach the chat model"
    );
    Ok(())
}

#[tokio::test]
async fn phone_in_the_answer_is_masked_before_it_is_streamed() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let stub = spawn_stub_llm(&[
        "Hubungi ".to_owned(),
        "081234567890".to_owned(),
        " sekarang".to_owned(),
    ])
    .await?;
    let f = fixture(&migrator_url, &app_url, "pii-output-phone").await?;
    let app = app_for(&f, &stub.base_url);
    let session = create_chat(&app, &f.token).await?;

    let sse = post_message(&app, &f.token, session, "nomor saya?").await?;
    assert!(sse.contains("event: done"), "run did not finish: {sse}");
    assert!(
        !sse.contains("081234567890"),
        "the client received the phone number: {sse}"
    );
    assert!(
        sse.contains("[PHONE]"),
        "the client never received the masked value: {sse}"
    );

    let detail = chat_detail(&app, &f.token, session).await?;
    let assistant = last_assistant(&detail)?;
    assert_eq!(assistant.status, "active");
    assert!(
        assistant.content.contains("[PHONE]"),
        "the stored answer is not masked: {}",
        assistant.content
    );
    assert!(!assistant.content.contains("081234567890"));
    Ok(())
}

#[tokio::test]
async fn a_long_jwt_slipping_through_the_hold_back_gets_a_redact_frame() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    // 200+ characters in one token, so the masker's 64-character hold-back cannot contain it.
    let jwt = format!(
        "{JWT_PREFIX}.eyJ{}.{}",
        "A1b2C3d4E5f6G7h8I9j0".repeat(5),
        "c".repeat(24)
    );
    assert!(jwt.chars().count() > 160);
    let chunks = vec![
        "Here is the token: ".to_owned(),
        jwt.get(..60).unwrap_or_default().to_owned(),
        jwt.get(60..120).unwrap_or_default().to_owned(),
        jwt.get(120..).unwrap_or_default().to_owned(),
        " use it".to_owned(),
    ];
    let stub = spawn_stub_llm(&chunks).await?;
    let f = fixture(&migrator_url, &app_url, "pii-output-jwt").await?;
    let app = app_for(&f, &stub.base_url);
    let session = create_chat(&app, &f.token).await?;

    let sse = post_message(&app, &f.token, session, "give me a token").await?;
    assert!(sse.contains("event: done"), "run did not finish: {sse}");
    assert!(
        sse.contains("event: redact"),
        "a long token needs a redact frame: {sse}"
    );
    assert!(
        sse.contains(r#""label":"SECRET""#),
        "the redact frame must name the entity: {sse}"
    );

    let detail = chat_detail(&app, &f.token, session).await?;
    let assistant = last_assistant(&detail)?;
    assert_eq!(assistant.status, "active");
    assert!(
        assistant.content.contains("[SECRET]"),
        "the stored answer is not masked: {}",
        assistant.content
    );
    assert!(!assistant.content.contains(&jwt));
    Ok(())
}

#[tokio::test]
async fn blocked_output_retracts_the_answer_and_persists_a_tombstone() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let stub = spawn_stub_llm(&[
        "Here is the key: ".to_owned(),
        "sk-ABCDEFGHIJKLMNOPQRSTUV".to_owned(),
        " bye".to_owned(),
    ])
    .await?;
    let f = fixture(&migrator_url, &app_url, "pii-output-block").await?;
    set_policy(&f, &default_policy_with_secret_output_block()).await?;
    let app = app_for(&f, &stub.base_url);
    let session = create_chat(&app, &f.token).await?;

    let sse = post_message(&app, &f.token, session, "show me a key").await?;
    assert!(sse.contains("event: done"), "run did not finish: {sse}");
    assert!(
        sse.contains("event: retract"),
        "a blocked answer needs a retract frame: {sse}"
    );
    assert!(
        sse.contains(r#"{"kind":"retract","reason_code":"pii_output","slot":0}"#),
        "wrong retract frame: {sse}"
    );
    assert!(
        !sse.contains("sk-ABCDEFGHIJKLMNOPQRSTUV"),
        "the client received the blocked secret: {sse}"
    );

    let detail = chat_detail(&app, &f.token, session).await?;
    let assistant = last_assistant(&detail)?;
    assert_eq!(assistant.status, "retracted");
    assert_eq!(assistant.content, "");
    Ok(())
}
