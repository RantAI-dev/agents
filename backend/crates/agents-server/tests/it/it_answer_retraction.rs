//! Answer retraction (design §4.3): a retracted assistant message is a tombstone the API serves
//! as empty, and its text never becomes model input on the next turn.
//!
//! The proof is deliberately end to end: the next turn calls a stub LLM that records the exact
//! request body, so the assertion is about what the model was sent, not about the helper that
//! built it.
use crate::common::*;

use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tower::ServiceExt;

struct Fixture {
    pool: DbPool,
    tenant: TenantId,
    user: UserId,
    token: String,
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

async fn seed_message(
    fixture: &Fixture,
    session_id: uuid::Uuid,
    seq: i64,
    role: &str,
    content: &str,
    status: &str,
    retraction_reason: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    seed_message_lifecycle(
        fixture,
        session_id,
        seq,
        role,
        content,
        status,
        retraction_reason,
        None,
        None,
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "test seed mirrors the stored row"
)]
async fn seed_message_lifecycle(
    fixture: &Fixture,
    session_id: uuid::Uuid,
    seq: i64,
    role: &str,
    content: &str,
    status: &str,
    retraction_reason: Option<&str>,
    stopped: Option<&str>,
    finish_outcome: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let mut tx = fixture
        .pool
        .begin_tenant(fixture.tenant, Some(fixture.user))
        .await?;
    sqlx::query(
        "INSERT INTO chat_messages \
         (id, tenant_id, session_id, seq, role, content, status, retraction_reason, stopped, finish_outcome) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(fixture.tenant.as_uuid())
    .bind(session_id)
    .bind(seq)
    .bind(role)
    .bind(sqlx::types::Json(content))
    .bind(status)
    .bind(retraction_reason)
    .bind(stopped)
    .bind(finish_outcome)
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

#[tokio::test]
async fn failed_and_stopped_without_text_answers_are_not_replayed_but_truncated_is()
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
            serde_json::json!({"title": "Replay rules"}),
        )?)
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let chat: Chat = body_json(created).await?;

    seed_message_lifecycle(
        &fixture,
        chat.id,
        1,
        "user",
        "failed question",
        "active",
        None,
        None,
        None,
    )
    .await?;
    seed_message_lifecycle(
        &fixture,
        chat.id,
        2,
        "assistant",
        "FAILED-ANSWER",
        "active",
        None,
        None,
        Some("failed"),
    )
    .await?;
    seed_message_lifecycle(
        &fixture,
        chat.id,
        3,
        "user",
        "truncated question",
        "active",
        None,
        None,
        None,
    )
    .await?;
    seed_message_lifecycle(
        &fixture,
        chat.id,
        4,
        "assistant",
        "TRUNCATED-ANSWER",
        "active",
        None,
        None,
        Some("truncated"),
    )
    .await?;
    // A question whose checks ran (checked) but whose stop landed before any answer text existed.
    seed_message_lifecycle(
        &fixture,
        chat.id,
        5,
        "user",
        "CHECKED-STOPPED-QUESTION",
        "active",
        None,
        Some("checked"),
        None,
    )
    .await?;
    seed_message_lifecycle(
        &fixture,
        chat.id,
        6,
        "user",
        "partial question",
        "active",
        None,
        None,
        None,
    )
    .await?;
    // Positive control: a checked stopped partial answer that has text stays replayable.
    seed_message_lifecycle(
        &fixture,
        chat.id,
        7,
        "assistant",
        "STOPPED-PARTIAL",
        "active",
        None,
        Some("checked"),
        None,
    )
    .await?;
    seed_message_lifecycle(
        &fixture,
        chat.id,
        8,
        "user",
        "empty stopped question",
        "active",
        None,
        None,
        None,
    )
    .await?;
    seed_message_lifecycle(
        &fixture,
        chat.id,
        9,
        "assistant",
        "   ",
        "active",
        None,
        Some("checked"),
        None,
    )
    .await?;

    let posted = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{}/messages", chat.id),
            &fixture.token,
            serde_json::json!({"content": "next question"}),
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
        !request_body.contains("FAILED-ANSWER"),
        "a failed answer must not replay: {request_body}"
    );
    assert!(
        request_body.contains("TRUNCATED-ANSWER"),
        "a truncated answer stays replayable: {request_body}"
    );
    assert!(
        !request_body.contains("CHECKED-STOPPED-QUESTION"),
        "a checked-stopped question with no answer text must not replay: {request_body}"
    );
    assert!(
        request_body.contains("STOPPED-PARTIAL"),
        "a checked stopped partial answer with text stays replayable: {request_body}"
    );
    let body: serde_json::Value = serde_json::from_str(&request_body)?;
    let empty_assistant = body
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                message.get("role").and_then(serde_json::Value::as_str) == Some("assistant")
                    && message
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .is_empty()
            })
        });
    assert!(
        !empty_assistant,
        "an assistant stopped before any text existed must not replay: {request_body}"
    );
    assert_eq!(
        body.get("max_tokens").and_then(serde_json::Value::as_u64),
        Some(8192),
        "OpenAI-compatible request carries an output budget: {request_body}"
    );
    Ok(())
}
