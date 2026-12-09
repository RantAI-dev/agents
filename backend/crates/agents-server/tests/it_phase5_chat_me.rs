//! Phase 5 contract tests: live multi-turn SSE, chat rename/filter/delete, and real `/v1/me`
//! profile, session and usage data against local Postgres 18 plus a loopback OpenAI SSE stub.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;
use uuid::Uuid;

fn request(method: Method, uri: &str, token: &str) -> Result<Request<Body>, Box<dyn Error>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())?)
}

fn request_json(
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> Result<Request<Body>, Box<dyn Error>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?)
}

async fn body_json<T: for<'de> Deserialize<'de>>(res: Response) -> Result<T, Box<dyn Error>> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Default)]
struct MockState {
    requests: Mutex<Vec<Value>>,
}

/// Accepts OpenAI-compatible streaming completions and pauses after the first text delta so the
/// test can prove bytes arrive before the upstream response has finished.
async fn serve_mock(listener: TcpListener, state: Arc<MockState>, gate: Arc<Notify>) {
    while let Ok((mut stream, _)) = listener.accept().await {
        let (state, gate) = (Arc::clone(&state), Arc::clone(&gate));
        tokio::spawn(async move {
            if let Err(err) = mock_completion(&mut stream, &state, &gate).await {
                eprintln!("mock LLM error: {err}");
            }
        });
    }
}

async fn mock_completion(
    stream: &mut tokio::net::TcpStream,
    state: &MockState,
    gate: &Notify,
) -> Result<(), String> {
    let (mut data, mut buf) = (Vec::new(), [0_u8; 8192]);
    let header_end = loop {
        let read = stream.read(&mut buf).await.map_err(|err| err.to_string())?;
        if read == 0 {
            return Ok(());
        }
        data.extend_from_slice(buf.get(..read).ok_or("short read")?);
        if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let header = String::from_utf8_lossy(data.get(..header_end).ok_or("short header")?);
    let content_length = header
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .ok_or("missing content-length")?;
    while data.len() < header_end + content_length {
        let read = stream.read(&mut buf).await.map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buf.get(..read).ok_or("short body read")?);
    }
    let body: Value = serde_json::from_slice(
        data.get(header_end..header_end + content_length)
            .ok_or("incomplete request body")?,
    )
    .map_err(|err| err.to_string())?;
    state
        .requests
        .lock()
        .map_err(|poisoned| poisoned.to_string())?
        .push(body.clone());
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .map_err(|err| err.to_string())?;
    // The per-turn decision call also lands here. It is answered at once and never waits on the
    // gate: the gate exists to prove the *chat* stream is not buffered, and a decision call that
    // took a gate permit would starve the chat connection behind it.
    if body.get("response_format").is_some() {
        let verdict = json!({
            "standaloneQuery": "",
            "route": {"candidates": [], "switch": false},
            "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
        });
        let payload = json!({"choices": [{"index": 0, "delta": {"content": verdict.to_string()}}]});
        write_sse(stream, &format!("data: {payload}")).await?;
        write_sse(stream, "data: [DONE]").await?;
        return Ok(());
    }
    write_sse(
        stream,
        r#"data: {"choices":[{"index":0,"delta":{"content":"Hello "}}]}"#,
    )
    .await?;
    gate.notified().await;
    for payload in [
        r#"data: {"choices":[{"index":0,"delta":{"content":"world"}}]}"#,
        r#"data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":5}}"#,
        "data: [DONE]",
    ] {
        write_sse(stream, payload).await?;
    }
    Ok(())
}

async fn write_sse(stream: &mut tokio::net::TcpStream, line: &str) -> Result<(), String> {
    stream
        .write_all(format!("{line}\n\n").as_bytes())
        .await
        .map_err(|err| err.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chat {
    id: Uuid,
    title: String,
    project_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatPage {
    data: Vec<Chat>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeProfile {
    email: String,
    display_name: String,
    nickname: String,
    work_type: String,
    role_slug: String,
    is_admin: bool,
    plan_tier: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sessions {
    data: Vec<Session>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    id: Uuid,
    client_kind: String,
    is_current: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageSummary {
    window_days: i64,
    total_requests: i64,
    total_input_tokens: i64,
    total_output_tokens: i64,
    by_model: Vec<Value>,
    by_day: Vec<Value>,
}

struct Fixture {
    pool: DbPool,
    tenant: TenantId,
    user_a: UserId,
    token_a: String,
    token_b: String,
    app: Router,
    mock: Arc<MockState>,
    gate: Arc<Notify>,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let (migrator_url, app_url) = (
        std::env::var("MIGRATOR_DATABASE_URL")?,
        std::env::var("DATABASE_URL")?,
    );
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;

    let tenant = TenantId::new();
    let (user_a, user_b) = (UserId::new(), UserId::new());
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Phase 5 Tenant')")
        .bind(tenant.as_uuid())
        .bind(format!("phase5-{tenant}"))
        .execute(pool.raw_pool())
        .await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
         ($1, $2, 'Original Name'), ($3, $4, 'Peer User')",
    )
    .bind(user_a.as_uuid())
    .bind(format!("phase5-a-{user_a}@example.test"))
    .bind(user_b.as_uuid())
    .bind(format!("phase5-b-{user_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;
    for user in [user_a, user_b] {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let mut tokens = Vec::new();
    for (user, label) in [(user_a, "phase5-a"), (user_b, "phase5-b")] {
        tokens.push(
            SessionService::issue_bearer_session(&pool, tenant, user, ClientKind::Mobile, label)
                .await?
                .access_token,
        );
    }
    let (token_a, token_b) = (tokens.remove(0), tokens.remove(0));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let (mock, gate) = (Arc::new(MockState::default()), Arc::new(Notify::new()));
    tokio::spawn(serve_mock(listener, Arc::clone(&mock), Arc::clone(&gate)));
    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(format!("http://127.0.0.1:{port}/v1"))),
        llm_default_model: Arc::from("stub-model"),
        ..AppState::default()
    });
    for path in [
        "/v1/chats/{id}",
        "/v1/me",
        "/v1/me/sessions",
        "/v1/me/sessions/{id}",
        "/v1/usage/summary",
    ] {
        assert!(
            openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }
    Ok(Fixture {
        pool,
        tenant,
        user_a,
        token_a,
        token_b,
        app,
        mock,
        gate,
    })
}

async fn call(
    f: &Fixture,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> Result<Response, Box<dyn Error>> {
    let req = match body {
        Some(value) => request_json(method, uri, token, value)?,
        None => request(method, uri, token)?,
    };
    Ok(f.app.clone().oneshot(req).await?)
}

async fn json_call<T: for<'de> Deserialize<'de>>(
    f: &Fixture,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> Result<T, Box<dyn Error>> {
    body_json(call(f, method, uri, token, body).await?).await
}

/// Releases the mock gate only after the first model delta is observed on the HTTP body. A
/// buffered implementation would block here until the timeout fires.
async fn send_turn(
    f: &Fixture,
    chat_id: Uuid,
    token: &str,
    content: &str,
) -> Result<(), Box<dyn Error>> {
    let res = call(
        f,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        token,
        Some(json!({"content": content, "model": "stub-model"})),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let mut body = res.into_body();
    let mut collected = String::new();
    let read = async {
        while let Some(frame) = body.frame().await {
            if let Some(bytes) = frame?.data_ref() {
                let text = String::from_utf8_lossy(bytes);
                collected.push_str(&text);
                if text.contains("Hello ") {
                    f.gate.notify_one();
                }
            }
        }
        Ok::<_, Box<dyn Error>>(())
    };
    match tokio::time::timeout(Duration::from_secs(15), read).await {
        Ok(result) => result?,
        Err(_) => return Err("SSE body never produced a live delta".into()),
    }
    assert!(collected.contains("event: start"));
    assert!(collected.contains("event: done"));
    assert!(
        collected.matches("event: delta").count() >= 3,
        "stream: {collected}"
    );
    Ok(())
}

#[tokio::test]
async fn multi_turn_chat_receives_history_and_streams_live_deltas() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let chat: Chat = json_call(
        &f,
        Method::POST,
        "/v1/chats",
        &f.token_a,
        Some(json!({"title": "Multi turn"})),
    )
    .await?;
    send_turn(&f, chat.id, &f.token_a, "first question").await?;
    send_turn(&f, chat.id, &f.token_a, "second question").await?;

    // Every turn also asks the per-turn decision question; the history assertions are about the
    // chat requests, which are the ones without a `response_format`.
    let requests: Vec<Value> = f
        .mock
        .requests
        .lock()
        .map_err(|poisoned| poisoned.to_string())?
        .iter()
        .filter(|request| request.get("response_format").is_none())
        .cloned()
        .collect();
    assert_eq!(requests.len(), 2);
    let messages = requests
        .get(1)
        .and_then(|request| request.get("messages"))
        .and_then(Value::as_array)
        .ok_or("missing Turn 2 messages")?;
    // Track 2 always supplies a leading system prompt with the `<rantai-artifact>` protocol.
    let turns: Vec<&Value> = messages
        .iter()
        .filter(|m| m.get("role") != Some(&json!("system")))
        .collect();
    assert_eq!(turns.len(), 3, "messages: {messages:?}");
    for (index, role, content) in [
        (0, "user", "first question"),
        (1, "assistant", "Hello world"),
        (2, "user", "second question"),
    ] {
        let message = turns.get(index).ok_or("missing history message")?;
        assert_eq!(message.get("role"), Some(&json!(role)));
        assert_eq!(message.get("content"), Some(&json!(content)));
    }
    Ok(())
}

#[tokio::test]
async fn chat_rename_filter_and_soft_delete_are_scoped_to_the_caller() -> Result<(), Box<dyn Error>>
{
    let f = fixture().await?;
    let projects = [Uuid::now_v7(), Uuid::now_v7()];
    {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.user_a)).await?;
        for (index, id) in projects.iter().enumerate() {
            sqlx::query(
                "INSERT INTO projects (id, tenant_id, owner_user_id, name) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(f.tenant.as_uuid())
            .bind(f.user_a.as_uuid())
            .bind(format!("Project {index}"))
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }
    let mut chats = Vec::new();
    for (index, project) in projects.iter().enumerate() {
        let chat: Chat = json_call(
            &f,
            Method::POST,
            "/v1/chats",
            &f.token_a,
            Some(json!({"title": format!("Chat {index}"), "projectId": project})),
        )
        .await?;
        chats.push(chat.id);
    }
    let (target, other) = (chats.first(), chats.get(1));
    let (target, other) = (target.ok_or("missing chat")?, other.ok_or("missing chat")?);
    let uri = format!("/v1/chats/{target}");

    let renamed: Chat = json_call(
        &f,
        Method::PATCH,
        &uri,
        &f.token_a,
        Some(json!({"title": "  Renamed chat  "})),
    )
    .await?;
    assert_eq!(renamed.title, "Renamed chat");

    let filtered: ChatPage = json_call(
        &f,
        Method::GET,
        &format!("/v1/chats?projectId={}", projects[1]),
        &f.token_a,
        None,
    )
    .await?;
    assert_eq!(filtered.data.len(), 1);
    let filtered_chat = filtered.data.first().ok_or("missing filtered chat")?;
    assert_eq!(filtered_chat.id, *other);
    assert_eq!(filtered_chat.project_id, Some(projects[1]));

    for method in [Method::PATCH, Method::DELETE] {
        let res = call(
            &f,
            method,
            &uri,
            &f.token_b,
            Some(json!({"title": "Stolen"})),
        )
        .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
    let bad = call(
        &f,
        Method::PATCH,
        &uri,
        &f.token_a,
        Some(json!({"title": "   "})),
    )
    .await?;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let deleted = call(&f, Method::DELETE, &uri, &f.token_a, None).await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        call(&f, Method::DELETE, &uri, &f.token_a, None)
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let remaining: ChatPage = json_call(&f, Method::GET, "/v1/chats", &f.token_a, None).await?;
    assert!(remaining.data.iter().all(|chat| chat.id != *target));
    Ok(())
}

#[tokio::test]
async fn me_profile_sessions_and_usage_summary_read_real_rows() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let before: UsageSummary =
        json_call(&f, Method::GET, "/v1/usage/summary", &f.token_a, None).await?;
    assert_eq!(before.window_days, 30);

    let profile: MeProfile = json_call(&f, Method::GET, "/v1/me", &f.token_a, None).await?;
    assert_eq!(profile.display_name, "Original Name");
    assert_eq!(profile.nickname, "");
    assert_eq!(profile.work_type, "");
    assert_eq!(profile.role_slug, "admin");
    assert!(profile.is_admin);
    assert_eq!(profile.plan_tier, "free");
    assert!(profile.email.contains("phase5-a-"));

    let patch = Some(json!({
        "displayName": "  Renamed User  ",
        "nickname": "Ara",
        "workType": "engineer"
    }));
    let patched: MeProfile = json_call(&f, Method::PATCH, "/v1/me", &f.token_a, patch).await?;
    assert_eq!(patched.display_name, "Renamed User");
    assert_eq!(patched.nickname, "Ara");
    assert_eq!(patched.work_type, "engineer");
    let persisted: MeProfile = json_call(&f, Method::GET, "/v1/me", &f.token_a, None).await?;
    assert_eq!(persisted.display_name, "Renamed User");
    assert_eq!(persisted.nickname, "Ara");
    assert_eq!(persisted.work_type, "engineer");

    let extra = SessionService::issue_bearer_session(
        &f.pool,
        f.tenant,
        f.user_a,
        ClientKind::Mobile,
        "phase5-extra",
    )
    .await?;
    let sessions: Sessions =
        json_call(&f, Method::GET, "/v1/me/sessions", &f.token_a, None).await?;
    assert!(sessions.data.iter().any(|session| session.is_current));
    assert!(
        sessions
            .data
            .iter()
            .any(|session| session.id == extra.session_id.as_uuid())
    );
    assert!(
        sessions
            .data
            .iter()
            .all(|session| session.client_kind == "mobile")
    );
    let session_uri = format!("/v1/me/sessions/{}", extra.session_id);
    let revoked = call(&f, Method::DELETE, &session_uri, &f.token_a, None).await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        call(&f, Method::DELETE, &session_uri, &f.token_a, None)
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let after_revoke: Sessions =
        json_call(&f, Method::GET, "/v1/me/sessions", &f.token_a, None).await?;
    assert!(
        after_revoke
            .data
            .iter()
            .all(|session| session.id != extra.session_id.as_uuid())
    );

    let billable: Chat = json_call(
        &f,
        Method::POST,
        "/v1/chats",
        &f.token_a,
        Some(json!({"title": "Usage"})),
    )
    .await?;
    send_turn(&f, billable.id, &f.token_a, "billable question").await?;
    let after: UsageSummary =
        json_call(&f, Method::GET, "/v1/usage/summary", &f.token_a, None).await?;
    // The turn writes two usage rows now: the chat answer and the decision call that routed it.
    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    let decision: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*)::bigint, COALESCE(sum(input_tokens), 0)::bigint, \
                COALESCE(sum(output_tokens), 0)::bigint \
         FROM usage_events WHERE purpose = 'decision'",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(decision.0, 1, "one decision usage row per routed turn");
    assert_eq!(after.total_requests, before.total_requests + 1 + decision.0);
    assert_eq!(
        after.total_input_tokens,
        before.total_input_tokens + 12 + decision.1
    );
    assert_eq!(
        after.total_output_tokens,
        before.total_output_tokens + 5 + decision.2
    );
    assert!(
        after
            .by_model
            .iter()
            .any(|row| row["model"] == "stub-model")
    );
    assert_eq!(after.by_day.len(), 1);

    let incognito: Chat = json_call(
        &f,
        Method::POST,
        "/v1/chats",
        &f.token_a,
        Some(json!({"title": "Private", "isIncognito": true})),
    )
    .await?;
    send_turn(&f, incognito.id, &f.token_a, "private question").await?;
    let after_private: UsageSummary =
        json_call(&f, Method::GET, "/v1/usage/summary", &f.token_a, None).await?;
    assert_eq!(after_private.total_requests, after.total_requests);
    assert_eq!(after_private.total_input_tokens, after.total_input_tokens);
    Ok(())
}
