//! Pod-kill SSE replay and live stub-LLM proof for Slice P3-A.
//!
//! Test 1 boots two independent routers around the same Redis URL: the first writes a run's SSE
//! frames to Redis, is dropped, and the second resumes the run from `Last-Event-ID` with no
//! in-process stream history. Test 2 points the server at an ephemeral OpenAI-compatible stub and
//! verifies sanitized streamed text plus real provider token usage in `usage_events`.

use std::error::Error;
use std::sync::Arc;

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
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    pool: DbPool,
    tenant: TenantId,
    user_a: UserId,
    user_b: UserId,
    token_a: String,
    token_b: String,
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
    let user_a = UserId::new();
    let user_b = UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'PK-A')")
        .bind(tenant.as_uuid())
        .bind(format!("pk-a-{tenant}"))
        .execute(pool.raw_pool())
        .await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
         ($1, $2, 'A'), ($3, $4, 'B')",
    )
    .bind(user_a.as_uuid())
    .bind(format!("pk-user-a-{user_a}@example.test"))
    .bind(user_b.as_uuid())
    .bind(format!("pk-user-b-{user_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;
    for user in [user_a, user_b] {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'member')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let token_a =
        SessionService::issue_bearer_session(&pool, tenant, user_a, ClientKind::Mobile, "ios")
            .await?
            .access_token;
    let token_b =
        SessionService::issue_bearer_session(&pool, tenant, user_b, ClientKind::Mobile, "android")
            .await?
            .access_token;
    Ok(Fixture {
        pool,
        tenant,
        user_a,
        user_b,
        token_a,
        token_b,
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
    id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatDetail {
    messages: Vec<ChatMessage>,
}

/// First `id:` cursor on a `delta` frame (the user message at `{run_id}:1`).
fn first_delta_cursor(sse: &str) -> Option<String> {
    sse.split("\n\n").find_map(|frame| {
        if frame.contains("event: delta") {
            frame
                .lines()
                .find_map(|line| line.strip_prefix("id: "))
                .map(str::to_owned)
        } else {
            None
        }
    })
}

#[tokio::test]
async fn pod_kill_sse_resume_via_real_redis() -> Result<(), Box<dyn Error>> {
    let (Some(redis_url), Some((migrator_url, app_url))) =
        (std::env::var("REDIS_URL").ok(), pg_urls())
    else {
        assert!(
            std::env::var("CI").is_err(),
            "REDIS_URL, DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let fixture = fixture(&migrator_url, &app_url).await?;

    // Router #1 owns the run and publishes its frames only to Redis.
    let (app_one, _) = build_router_and_openapi(AppState {
        db: Some(fixture.pool.clone()),
        redis_url: Some(Arc::from(redis_url.as_str())),
        ..AppState::default()
    });
    let created = app_one
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/chats",
            &fixture.token_a,
            serde_json::json!({"title": "Pod kill"}),
        )?)
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let chat: Chat = body_json(created).await?;

    let message_res = app_one
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{}/messages", chat.id),
            &fixture.token_a,
            serde_json::json!({"content": "resume me"}),
        )?)
        .await?;
    assert_eq!(message_res.status(), StatusCode::OK);
    let run_id = message_res
        .headers()
        .get("x-run-id")
        .and_then(|value| value.to_str().ok())
        .ok_or("missing x-run-id")?
        .to_owned();
    let first_cursor =
        first_delta_cursor(&body_text(message_res).await?).ok_or("missing first delta cursor")?;
    assert_eq!(first_cursor, format!("{run_id}:1"));

    // Router #1 is gone. The Redis path never wrote process-local stream history, so the fresh
    // router below can only resume from Redis.
    drop(app_one);

    let (app_two, _) = build_router_and_openapi(AppState {
        db: Some(fixture.pool.clone()),
        redis_url: Some(Arc::from(redis_url.as_str())),
        ..AppState::default()
    });
    let replay_uri = format!("/v1/chats/{}/runs/{}/stream", chat.id, run_id);
    let resumed = app_two
        .clone()
        .oneshot({
            let mut req = request(Method::GET, &replay_uri, &fixture.token_a)?;
            req.headers_mut()
                .insert("last-event-id", first_cursor.parse()?);
            Ok::<_, Box<dyn Error>>(req)
        }?)
        .await?;
    assert_eq!(resumed.status(), StatusCode::OK);
    assert!(
        resumed
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
    );
    let resumed_body = body_text(resumed).await?;
    assert!(
        resumed_body.contains(&format!("{run_id}:2")),
        "assistant delta was not replayed from Redis: {resumed_body}"
    );
    assert!(resumed_body.contains("event: done"));
    assert!(
        !resumed_body.contains(&first_cursor),
        "already-seen user delta was replayed: {resumed_body}"
    );

    // Another user in the same tenant cannot resume a run they do not own.
    let foreign = app_two
        .clone()
        .oneshot({
            let mut req = request(Method::GET, &replay_uri, &fixture.token_b)?;
            req.headers_mut()
                .insert("last-event-id", first_cursor.parse()?);
            Ok::<_, Box<dyn Error>>(req)
        }?)
        .await?;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);

    // A cursor minted for a different run fails closed with 400.
    let bad_cursor = app_two
        .oneshot({
            let mut req = request(Method::GET, &replay_uri, &fixture.token_a)?;
            req.headers_mut()
                .insert("last-event-id", format!("{}:1", Uuid::now_v7()).parse()?);
            Ok::<_, Box<dyn Error>>(req)
        }?)
        .await?;
    assert_eq!(bad_cursor.status(), StatusCode::BAD_REQUEST);

    let _ = (&fixture.tenant, fixture.user_a, fixture.user_b);
    Ok(())
}

async fn spawn_llm_stub() -> Result<(String, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello from live LLM ![bad](https://evil.example/x.png)\"}}]}\n\n\
               data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n\
               data: [DONE]\n\n";
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        sse.len(),
        sse
    );
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0_u8; 8192];
            let _ = stream.read(&mut buf).await;
            if stream.write_all(response.as_bytes()).await.is_err() {
                continue;
            }
            let _ = stream.flush().await;
        }
    });
    Ok((format!("http://{addr}"), server))
}

#[tokio::test]
async fn live_stub_llm_streams_tokens_and_records_usage() -> Result<(), Box<dyn Error>> {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let (base_url, server) = spawn_llm_stub().await?;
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
            &fixture.token_a,
            serde_json::json!({"title": "Live stub"}),
        )?)
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let chat: Chat = body_json(created).await?;

    let message_res = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{}/messages", chat.id),
            &fixture.token_a,
            serde_json::json!({"content": "Say hi"}),
        )?)
        .await?;
    assert_eq!(message_res.status(), StatusCode::OK);
    let run_id = message_res
        .headers()
        .get("x-run-id")
        .and_then(|value| value.to_str().ok())
        .ok_or("missing x-run-id")?
        .to_owned();
    let sse = body_text(message_res).await?;
    assert!(
        sse.contains("Hello from live LLM "),
        "live text delta missing: {sse}"
    );
    assert!(
        !sse.contains("evil.example"),
        "assistant image was not sanitized: {sse}"
    );

    let detail: ChatDetail = body_json(
        app.oneshot(request(
            Method::GET,
            &format!("/v1/chats/{}", chat.id),
            &fixture.token_a,
        )?)
        .await?,
    )
    .await?;
    let assistant = detail
        .messages
        .iter()
        .find(|message| message.role == "assistant")
        .ok_or("missing assistant message")?;
    assert!(assistant.content.contains("Hello from live LLM "));
    assert!(!assistant.content.contains("evil.example"));

    {
        let mut tx = fixture
            .pool
            .begin_tenant(fixture.tenant, Some(fixture.user_a))
            .await?;
        let usage: (String, i64, i64) = sqlx::query_as(
            "SELECT provider_family, input_tokens, output_tokens FROM usage_events WHERE run_id = $1",
        )
        .bind(Uuid::parse_str(&run_id)?)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(usage.0, "openai-compatible");
        assert!(usage.1 > 0, "input tokens were not recorded: {usage:?}");
        assert!(usage.2 > 0, "output tokens were not recorded: {usage:?}");
        tx.commit().await?;
    }

    server.abort();
    Ok(())
}
