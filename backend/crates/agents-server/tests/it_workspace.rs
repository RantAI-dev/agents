//! Live PostgreSQL 18 contract tests for Slice P2-B workspace/chat/SSE/memory routes.
//!
//! Proves end-to-end: project CRUD + RBAC grant, cross-tenant and same-tenant user isolation under
//! 0006 `FORCE ROW LEVEL SECURITY`, incognito memory exclusion, markdown-image sanitization on
//! assistant output, `{run_id}:{seq}` SSE cursors with `Last-Event-ID` replay, and strict project
//! memory siloing. Skips only when DB URLs are absent outside CI (same guard as `tests/it`).

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_runtime::stream::cursor_seq;
use agents_server::{AppState, build_router_and_openapi};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

fn test_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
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
struct Project {
    id: Uuid,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectPage {
    data: Vec<Project>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chat {
    id: Uuid,
    title: String,
    is_incognito: bool,
    expires_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatPage {
    data: Vec<Chat>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessage {
    seq: i64,
    role: String,
    content: String,
    exclude_from_memory: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatDetail {
    session: Chat,
    messages: Vec<ChatMessage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Memory {
    id: Uuid,
    source: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryPage {
    data: Vec<Memory>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Personalization {
    display_role: String,
    style_preferences: String,
    memory_enabled: bool,
    sensitive_topics_enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    code: String,
}

async fn assert_not_found(res: Response) -> Result<(), Box<dyn Error>> {
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let err: ErrorEnvelope = body_json(res).await?;
    assert_eq!(err.error.code, "not_found");
    Ok(())
}

#[tokio::test]
async fn workspace_project_chat_sse_memory_and_personalization_routes() -> Result<(), Box<dyn Error>>
{
    let Some((migrator_url, app_url)) = test_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };

    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();
    let user_b_tenant_b = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'WS-A'), ($3, $4, 'WS-B')")
        .bind(tenant_a.as_uuid())
        .bind(format!("ws-a-{tenant_a}"))
        .bind(tenant_b.as_uuid())
        .bind(format!("ws-b-{tenant_b}"))
        .execute(pool.raw_pool())
        .await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
         ($1, $2, 'User A'), ($3, $4, 'User B'), ($5, $6, 'Tenant B User')",
    )
    .bind(user_a.as_uuid())
    .bind(format!("ws-user-a-{user_a}@example.test"))
    .bind(user_b.as_uuid())
    .bind(format!("ws-user-b-{user_b}@example.test"))
    .bind(user_b_tenant_b.as_uuid())
    .bind(format!("ws-user-b-tenant-b-{user_b_tenant_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;

    for (tenant, user) in [
        (tenant_a, user_a),
        (tenant_a, user_b),
        (tenant_b, user_b_tenant_b),
    ] {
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
        SessionService::issue_bearer_session(&pool, tenant_a, user_a, ClientKind::Mobile, "ios")
            .await?
            .access_token;
    let token_b = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        user_b,
        ClientKind::Mobile,
        "android",
    )
    .await?
    .access_token;
    let token_tenant_b = SessionService::issue_bearer_session(
        &pool,
        tenant_b,
        user_b_tenant_b,
        ClientKind::Mobile,
        "ios",
    )
    .await?
    .access_token;

    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });

    for path in [
        "/v1/projects",
        "/v1/projects/{id}",
        "/v1/chats",
        "/v1/chats/{id}",
        "/v1/chats/{id}/messages",
        "/v1/chats/{id}/runs/{runId}/stream",
        "/v1/memories",
        "/v1/memories/{id}",
        "/v1/me/personalization",
    ] {
        assert!(
            openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }

    // Unauthenticated requests never reach a tenant transaction.
    let unauth = app
        .clone()
        .oneshot(request(Method::GET, "/v1/projects", "")?)
        .await?;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // ---- Projects: CRUD, creator Admin grant, cross-tenant isolation -------------------------
    let created = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/projects",
            &token_a,
            serde_json::json!({"name": "Q3 launch", "description": "Launch plan"}),
        )?)
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let project: Project = body_json(created).await?;
    assert_eq!(project.name, "Q3 launch");

    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        let level: Option<String> = sqlx::query_scalar(
            "SELECT access_level FROM resource_grants WHERE resource_kind = 'project' \
             AND resource_id = $1 AND principal_kind = 'user' AND principal_id = $2",
        )
        .bind(project.id)
        .bind(user_a.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        assert_eq!(level.as_deref(), Some("admin"));
        tx.commit().await?;
    }

    let list_a: ProjectPage = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/projects", &token_a)?)
            .await?,
    )
    .await?;
    assert!(list_a.data.iter().any(|row| row.id == project.id));
    let list_tenant_b: ProjectPage = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/projects", &token_tenant_b)?)
            .await?,
    )
    .await?;
    assert!(!list_tenant_b.data.iter().any(|row| row.id == project.id));

    let deleted = app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/v1/projects/{}", project.id),
            &token_a,
        )?)
        .await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_not_found(
        app.clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/v1/projects/{}", project.id),
                &token_a,
            )?)
            .await?,
    )
    .await?;

    // A second project is used for the project-memory silo proof.
    let scoped = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/projects",
            &token_a,
            serde_json::json!({"name": "Legal Audit"}),
        )?)
        .await?;
    assert_eq!(scoped.status(), StatusCode::CREATED);
    let scoped_project: Project = body_json(scoped).await?;

    // ---- Chats: user-level isolation, incognito invisibility ---------------------------------
    let general = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/chats",
            &token_a,
            serde_json::json!({"title": "General A"}),
        )?)
        .await?;
    assert_eq!(general.status(), StatusCode::CREATED);
    let chat_a: Chat = body_json(general).await?;
    assert!(!chat_a.is_incognito);
    assert_eq!(chat_a.title, "General A");
    assert_eq!(chat_a.expires_at, None);

    let incognito = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/chats",
            &token_a,
            serde_json::json!({"title": "Incognito", "isIncognito": true}),
        )?)
        .await?;
    assert_eq!(incognito.status(), StatusCode::CREATED);
    let incognito_chat: Chat = body_json(incognito).await?;
    assert!(incognito_chat.is_incognito);
    assert!(incognito_chat.expires_at.is_some());

    let other_user_chat = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/chats",
            &token_b,
            serde_json::json!({"title": "General B"}),
        )?)
        .await?;
    assert_eq!(other_user_chat.status(), StatusCode::CREATED);
    let chat_b: Chat = body_json(other_user_chat).await?;

    let recents_a: ChatPage = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/chats", &token_a)?)
            .await?,
    )
    .await?;
    assert!(recents_a.data.iter().any(|row| row.id == chat_a.id));
    assert!(!recents_a.data.iter().any(|row| row.id == incognito_chat.id));
    assert!(!recents_a.data.iter().any(|row| row.id == chat_b.id));

    let recents_b: ChatPage = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/chats", &token_b)?)
            .await?,
    )
    .await?;
    assert!(recents_b.data.iter().any(|row| row.id == chat_b.id));
    assert!(!recents_b.data.iter().any(|row| row.id == chat_a.id));

    let detail_b = app
        .clone()
        .oneshot(request(
            Method::GET,
            &format!("/v1/chats/{}", chat_b.id),
            &token_a,
        )?)
        .await?;
    assert_not_found(detail_b).await?;
    assert_not_found(
        app.clone()
            .oneshot(request(
                Method::GET,
                &format!("/v1/chats/{}", chat_a.id),
                &token_tenant_b,
            )?)
            .await?,
    )
    .await?;
    let detail_b_ok = app
        .clone()
        .oneshot(request(
            Method::GET,
            &format!("/v1/chats/{}", chat_b.id),
            &token_b,
        )?)
        .await?;
    assert_eq!(detail_b_ok.status(), StatusCode::OK);
    let detail_b_ok: ChatDetail = body_json(detail_b_ok).await?;
    assert!(detail_b_ok.messages.is_empty());

    // ---- SSE: sanitized assistant output, cursor framing and resume -------------------------
    let leaked_image = "![leak](https://evil.example/secret.png)";
    let message_res = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{}/messages", chat_a.id),
            &token_a,
            serde_json::json!({"content": format!("Look {leaked_image}"), "model": "local-echo"}),
        )?)
        .await?;
    assert_eq!(message_res.status(), StatusCode::OK);
    assert!(
        message_res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
    );
    assert_eq!(
        message_res
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-cache")
    );
    let run_id = message_res
        .headers()
        .get("x-run-id")
        .and_then(|value| value.to_str().ok())
        .ok_or("missing x-run-id")?
        .to_owned();
    let sse = body_text(message_res).await?;
    let first_cursor = sse
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .ok_or("missing SSE id frame")?;
    assert!(first_cursor.starts_with(&format!("{run_id}:")));
    assert!(cursor_seq(first_cursor).is_some());
    assert!(sse.contains("event: delta"));
    assert!(sse.contains("event: done"));
    assert!(sse.contains("Echo:"));
    assert!(
        !sse.contains("evil.example"),
        "assistant image was not sanitized: {sse}"
    );
    let first_cursor = first_cursor.to_owned();

    let detail: ChatDetail = body_json(
        app.clone()
            .oneshot(request(
                Method::GET,
                &format!("/v1/chats/{}", chat_a.id),
                &token_a,
            )?)
            .await?,
    )
    .await?;
    assert_eq!(detail.session.id, chat_a.id);
    assert_eq!(detail.messages.len(), 2);
    let user_message = detail.messages.first().ok_or("missing user message")?;
    let assistant_message = detail.messages.get(1).ok_or("missing assistant message")?;
    assert_eq!(user_message.seq, 1);
    assert_eq!(user_message.role, "user");
    assert_eq!(assistant_message.seq, 2);
    assert_eq!(assistant_message.role, "assistant");
    assert!(!user_message.exclude_from_memory);
    assert!(!assistant_message.exclude_from_memory);
    assert!(assistant_message.content.contains("Echo:"));
    assert!(!assistant_message.content.contains("evil.example"));

    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        let usage: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM usage_events WHERE run_id = $1 AND user_id = $2",
        )
        .bind(Uuid::parse_str(&run_id)?)
        .bind(user_a.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(usage, 1);
        let run_status: Option<String> =
            sqlx::query_scalar("SELECT status FROM chat_runs WHERE id = $1")
                .bind(Uuid::parse_str(&run_id)?)
                .fetch_optional(tx.conn())
                .await?;
        assert_eq!(run_status.as_deref(), Some("completed"));
        tx.commit().await?;
    }

    let replay_uri = format!("/v1/chats/{}/runs/{}/stream", chat_a.id, run_id);
    let replay_all = app
        .clone()
        .oneshot(request(Method::GET, &replay_uri, &token_a)?)
        .await?;
    assert_eq!(replay_all.status(), StatusCode::OK);
    let replay_all_body = body_text(replay_all).await?;
    assert!(replay_all_body.contains("event: delta"));
    assert!(replay_all_body.contains("event: done"));

    let replay_resumed = app
        .clone()
        .oneshot({
            let mut req = request(Method::GET, &replay_uri, &token_a)?;
            req.headers_mut()
                .insert("last-event-id", first_cursor.parse()?);
            Ok::<_, Box<dyn Error>>(req)
        }?)
        .await?;
    assert_eq!(replay_resumed.status(), StatusCode::OK);
    let resumed_body = body_text(replay_resumed).await?;
    assert!(resumed_body.contains("event: done"));
    assert!(
        !resumed_body.contains("secret.png"),
        "already-seen user delta was replayed: {resumed_body}"
    );

    assert_not_found(
        app.clone()
            .oneshot(request(Method::GET, &replay_uri, &token_b)?)
            .await?,
    )
    .await?;
    let bad_cursor = app
        .clone()
        .oneshot({
            let mut req = request(
                Method::GET,
                &format!("/v1/chats/{}/runs/{}/stream", chat_a.id, Uuid::now_v7()),
                &token_a,
            )?;
            req.headers_mut()
                .insert("last-event-id", "bad-cursor".parse()?);
            Ok::<_, Box<dyn Error>>(req)
        }?)
        .await?;
    assert_eq!(bad_cursor.status(), StatusCode::NOT_FOUND);

    // ---- Incognito: excluded from memory, telemetry and persistent facts --------------------
    let incognito_message = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            &format!("/v1/chats/{}/messages", incognito_chat.id),
            &token_a,
            serde_json::json!({"content": "Private note"}),
        )?)
        .await?;
    assert_eq!(incognito_message.status(), StatusCode::OK);
    let incognito_run = incognito_message
        .headers()
        .get("x-run-id")
        .and_then(|value| value.to_str().ok())
        .ok_or("missing incognito run id")?
        .to_owned();
    let _ = body_text(incognito_message).await?;

    let incognito_detail: ChatDetail = body_json(
        app.clone()
            .oneshot(request(
                Method::GET,
                &format!("/v1/chats/{}", incognito_chat.id),
                &token_a,
            )?)
            .await?,
    )
    .await?;
    assert_eq!(incognito_detail.messages.len(), 2);
    assert!(
        incognito_detail
            .messages
            .iter()
            .all(|m| m.exclude_from_memory)
    );

    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        let memories: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memory_entries WHERE user_id = $1")
                .bind(user_a.as_uuid())
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(memories, 0);
        let usage: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM usage_events WHERE run_id = $1")
            .bind(Uuid::parse_str(&incognito_run)?)
            .fetch_one(tx.conn())
            .await?;
        assert_eq!(usage, 0);
        tx.commit().await?;
    }

    // ---- Memory: manual entries, general/project silo, user and tenant isolation ------------
    let empty = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/memories",
            &token_a,
            serde_json::json!({"content": "   "}),
        )?)
        .await?;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    let general_memory = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/memories",
            &token_a,
            serde_json::json!({"content": "Prefers short answers"}),
        )?)
        .await?;
    assert_eq!(general_memory.status(), StatusCode::CREATED);
    let general_memory: Memory = body_json(general_memory).await?;
    assert_eq!(general_memory.source, "manual");
    assert_eq!(general_memory.content, "Prefers short answers");

    let project_memory = app
        .clone()
        .oneshot(request_json(
            Method::POST,
            "/v1/memories",
            &token_a,
            serde_json::json!({
                "content": "Client A uses metric units",
                "projectId": scoped_project.id
            }),
        )?)
        .await?;
    assert_eq!(project_memory.status(), StatusCode::CREATED);
    let project_memory: Memory = body_json(project_memory).await?;

    let general_list: MemoryPage = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/memories", &token_a)?)
            .await?,
    )
    .await?;
    assert_eq!(general_list.data.len(), 1);
    assert_eq!(
        general_list
            .data
            .first()
            .ok_or("missing general memory")?
            .id,
        general_memory.id
    );
    assert!(!general_list.data.iter().any(|m| m.id == project_memory.id));

    let scoped_list: MemoryPage = body_json(
        app.clone()
            .oneshot(request(
                Method::GET,
                &format!("/v1/memories?projectId={}", scoped_project.id),
                &token_a,
            )?)
            .await?,
    )
    .await?;
    assert_eq!(scoped_list.data.len(), 1);
    assert_eq!(
        scoped_list.data.first().ok_or("missing scoped memory")?.id,
        project_memory.id
    );

    for token in [&token_b, &token_tenant_b] {
        let isolated: MemoryPage = body_json(
            app.clone()
                .oneshot(request(Method::GET, "/v1/memories", token)?)
                .await?,
        )
        .await?;
        assert!(isolated.data.is_empty());
    }
    assert_not_found(
        app.clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/v1/memories/{}", project_memory.id),
                &token_b,
            )?)
            .await?,
    )
    .await?;

    let memory_deleted = app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/v1/memories/{}", general_memory.id),
            &token_a,
        )?)
        .await?;
    assert_eq!(memory_deleted.status(), StatusCode::NO_CONTENT);
    assert_not_found(
        app.clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/v1/memories/{}", general_memory.id),
                &token_a,
            )?)
            .await?,
    )
    .await?;

    // ---- Personalization: upsert and per-user isolation -------------------------------------
    let defaults: Personalization = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/me/personalization", &token_a)?)
            .await?,
    )
    .await?;
    assert_eq!(defaults.display_role, "");
    assert!(defaults.memory_enabled);
    assert!(!defaults.sensitive_topics_enabled);

    let patched = app
        .clone()
        .oneshot(request_json(
            Method::PATCH,
            "/v1/me/personalization",
            &token_a,
            serde_json::json!({
                "displayRole": "Staff",
                "stylePreferences": "concise",
                "memoryEnabled": false,
                "sensitiveTopicsEnabled": true
            }),
        )?)
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);
    let patched: Personalization = body_json(patched).await?;
    assert_eq!(patched.display_role, "Staff");
    assert_eq!(patched.style_preferences, "concise");
    assert!(!patched.memory_enabled);
    assert!(patched.sensitive_topics_enabled);

    let after: Personalization = body_json(
        app.clone()
            .oneshot(request(Method::GET, "/v1/me/personalization", &token_a)?)
            .await?,
    )
    .await?;
    assert_eq!(after.display_role, "Staff");

    for token in [&token_b, &token_tenant_b] {
        let isolated: Personalization = body_json(
            app.clone()
                .oneshot(request(Method::GET, "/v1/me/personalization", token)?)
                .await?,
        )
        .await?;
        assert_eq!(isolated.display_role, "");
        assert!(isolated.memory_enabled);
    }

    Ok(())
}
