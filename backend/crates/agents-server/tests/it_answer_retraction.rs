//! Answer retraction (design §4.3): a retracted assistant message is a tombstone the API serves
//! as empty, and its text never becomes model input on the next turn.
//!
//! The proof is deliberately end to end: the next turn calls a stub LLM that records the exact
//! request body, so the assertion is about what the model was sent, not about the helper that
//! built it.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

struct Fixture {
    pool: DbPool,
    tenant: TenantId,
    user: UserId,
    token: String,
}

fn pg_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

async fn fixture(migrator_url: &str, app_url: &str) -> Result<Fixture, Box<dyn Error>> {
    let migrator = DbPool::connect(migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(app_url, 4).await?;
    let tenant = TenantId::new();
    let user = UserId::new();
    let slug = format!("retraction-{}", tenant);
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Retraction')")
        .bind(tenant.as_uuid())
        .bind(&slug)
        .execute(pool.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Retraction')")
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

async fn body_text(res: Response) -> Result<String, Box<dyn Error>> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chat {
    id: uuid::Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessage {
    seq: i64,
    role: String,
    content: String,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatDetail {
    messages: Vec<ChatMessage>,
}

/// Spawns a stub OpenAI-compatible endpoint that records every request body before answering.
async fn spawn_recording_llm() -> Result<(String, Arc<Mutex<Vec<String>>>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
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
            let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"stub answer\"}}]}\n\n\
                       data: [DONE]\n\n";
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
    Ok((format!("http://{addr}"), captured))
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

async fn seed_message(
    fixture: &Fixture,
    session_id: uuid::Uuid,
    seq: i64,
    role: &str,
    content: &str,
    status: &str,
    retraction_reason: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let mut tx = fixture
        .pool
        .begin_tenant(fixture.tenant, Some(fixture.user))
        .await?;
    sqlx::query(
        "INSERT INTO chat_messages \
         (id, tenant_id, session_id, seq, role, content, status, retraction_reason) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(fixture.tenant.as_uuid())
    .bind(session_id)
    .bind(seq)
    .bind(role)
    .bind(sqlx::types::Json(content))
    .bind(status)
    .bind(retraction_reason)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn retracted_message_is_empty_in_the_api_and_absent_from_model_history()
-> Result<(), Box<dyn Error>> {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let (base_url, captured) = spawn_recording_llm().await?;
    let fixture = fixture(&migrator_url, &app_url).await?;
    let (app, _) = build_router_and_openapi(AppState {
        db: Some(fixture.pool.clone()),
        llm_base_url: Some(Arc::from(base_url.as_str())),
        llm_default_model: Arc::from("stub-model"),
        ..AppState::default()
    });

    let created = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/chats",
            &fixture.token,
            serde_json::json!({"title": "Retraction"}),
        )?)
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let chat: Chat = body_json(created).await?;

    // One visible answer (positive control) and one withdrawn answer in the same session.
    seed_message(
        &fixture,
        chat.id,
        1,
        "user",
        "first question",
        "active",
        None,
    )
    .await?;
    seed_message(
        &fixture,
        chat.id,
        2,
        "assistant",
        "VISIBLE-ANSWER",
        "active",
        None,
    )
    .await?;
    seed_message(
        &fixture,
        chat.id,
        3,
        "user",
        "second question",
        "active",
        None,
    )
    .await?;
    seed_message(
        &fixture,
        chat.id,
        4,
        "assistant",
        "RETRACTED-SECRET",
        "retracted",
        Some("org_policy"),
    )
    .await?;

    let posted = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{}/messages", chat.id),
            &fixture.token,
            serde_json::json!({"content": "third question"}),
        )?)
        .await?;
    assert_eq!(posted.status(), StatusCode::OK);
    let sse = body_text(posted).await?;
    assert!(sse.contains("event: done"), "run did not finish: {sse}");

    let request_body = captured
        .lock()
        .map_err(|_| "captured request lock poisoned")?
        .last()
        .cloned()
        .ok_or("the model was never called")?;
    assert!(
        request_body.contains("VISIBLE-ANSWER"),
        "an active assistant turn must stay in history: {request_body}"
    );
    assert!(
        !request_body.contains("RETRACTED-SECRET"),
        "a retracted assistant turn reached the model: {request_body}"
    );

    let detail: ChatDetail = body_json(
        app.oneshot(request(
            Method::GET,
            &format!("/v1/chats/{}", chat.id),
            &fixture.token,
        )?)
        .await?,
    )
    .await?;
    let retracted = detail
        .messages
        .iter()
        .find(|message| message.seq == 4)
        .ok_or("retracted message missing from the chat detail")?;
    assert_eq!(retracted.role, "assistant");
    assert_eq!(retracted.status, "retracted");
    assert_eq!(retracted.content, "");
    let visible = detail
        .messages
        .iter()
        .find(|message| message.seq == 2)
        .ok_or("active message missing from the chat detail")?;
    assert_eq!(visible.status, "active");
    assert_eq!(visible.content, "VISIBLE-ANSWER");
    Ok(())
}
