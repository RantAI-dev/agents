//! Usage accounting for LLM calls that are not a chat turn.
//!
//! Proves that memory extraction and agent drafting file a `usage_events` row with their own
//! purpose instead of disappearing, and that the row carries the token counts the provider
//! reported. Incognito is covered next to the helper in `routes_workspace::usage`, because no
//! endpoint can reach a memory or draft call from an incognito turn.

use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const DRAFT_JSON: &str = "{\"name\":\"Stub Agent\",\"description\":\"A stub draft\",\
\"systemPrompt\":\"You are a stub.\",\"modelId\":\"stub-model\",\"answerLength\":\"balanced\",\
\"citeSources\":true,\"onlyFromSources\":false,\"openingQuestions\":[\"What now?\"],\
\"summary\":\"Stubbed a draft.\"}";

const MEMORY_JSON: &str = "{\"summary\":\"Stubbed the memory plan.\",\"ops\":[]}";

/// Answers every completion with a JSON document chosen by the system prompt, and records the
/// request bodies so a test can tell what the side call actually asked for.
async fn spawn_stub_llm() -> Result<(String, Arc<Mutex<Vec<Value>>>), Box<dyn Error>> {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let server_captured = Arc::clone(&captured);
    let app = Router::new().route(
        "/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let server_captured = Arc::clone(&server_captured);
            async move {
                let system = body
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|messages| {
                        messages.iter().find(|message| {
                            message.get("role").and_then(Value::as_str) == Some("system")
                        })
                    })
                    .and_then(|message| message.get("content").and_then(Value::as_str))
                    .unwrap_or("");
                let content = if system.starts_with("You configure AI agents") {
                    DRAFT_JSON
                } else {
                    MEMORY_JSON
                };
                if let Ok(mut list) = server_captured.lock() {
                    list.push(body);
                }
                let chunk = json!({"choices": [{"delta": {"content": content}}]});
                let usage = json!({
                    "choices": [],
                    "usage": {"prompt_tokens": 17, "completion_tokens": 5},
                });
                let sse = format!(
                    "data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n",
                    chunk = chunk,
                    usage = usage
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap_or_else(|_| Response::new(Body::empty()))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), captured))
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
) -> TestResult<Response> {
    let bytes = body
        .map(|value| serde_json::to_vec(&value))
        .transpose()?
        .unwrap_or_default();
    Ok(app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {auth}"))
                .body(Body::from(bytes))?,
        )
        .await?)
}

async fn json_expect(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
) -> TestResult<Value> {
    let response = call(app, method.clone(), path, auth, body).await?;
    let status = response.status();
    let text = String::from_utf8(response.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {text}");
    Ok(serde_json::from_str(&text)?)
}

/// Rows written for one tenant, as `(purpose, catalog_model, input_tokens, output_tokens)`.
///
/// Read inside a tenant transaction: `usage_events` is `FORCE ROW LEVEL SECURITY`, so a migrator
/// session would legitimately see nothing and the assertion would test the wrong thing.
async fn usage_rows(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
) -> TestResult<Vec<(String, String, i64, i64)>> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    let rows = sqlx::query_as(
        "SELECT purpose, catalog_model, input_tokens, output_tokens FROM usage_events \
         WHERE tenant_id = $1 ORDER BY occurred_at",
    )
    .bind(tenant.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}

async fn seed_member(migrator: &DbPool, pool: &DbPool) -> TestResult<(TenantId, UserId, String)> {
    let tenant = TenantId::new();
    let user = UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Side usage')")
        .bind(tenant.as_uuid())
        .bind(format!("side-usage-{tenant}"))
        .execute(migrator.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Side Usage')")
        .bind(user.as_uuid())
        .bind(format!("side-usage-{user}@example.test"))
        .execute(migrator.raw_pool())
        .await?;
    {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let role = RbacStore::create_role(
            &mut tx,
            &format!("admin-{user}"),
            "Admin",
            &["*".to_owned()],
        )
        .await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        RbacStore::assign_role(&mut tx, user, role, None).await?;
        tx.commit().await?;
    }
    let token = SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Web, "web")
        .await?
        .access_token;
    Ok((tenant, user, token))
}

#[tokio::test]
async fn draft_and_memory_side_calls_record_their_purpose() -> TestResult {
    let (Ok(migrator_url), Ok(app_url)) = (
        std::env::var("MIGRATOR_DATABASE_URL"),
        std::env::var("DATABASE_URL"),
    ) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;
    let (tenant, user, token) = seed_member(&migrator, &pool).await?;
    let (stub_url, captured) = spawn_stub_llm().await?;

    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(stub_url.into()),
        llm_api_key: Some("stub-key".into()),
        ..AppState::default()
    });

    let draft = json_expect(
        &app,
        Method::POST,
        "/v1/agents/draft",
        &token,
        Some(json!({"prompt": "A policy assistant that cites sources"})),
    )
    .await?;
    assert_eq!(draft.get("usedLlm").and_then(Value::as_bool), Some(true));

    let command = json_expect(
        &app,
        Method::POST,
        "/v1/memories/command",
        &token,
        Some(json!({"instruction": "Remember that I prefer short answers"})),
    )
    .await?;
    assert_eq!(
        command.get("summary").and_then(Value::as_str),
        Some("Stubbed the memory plan."),
        "the stub plan must be used, not the local fallback"
    );

    // Drafting uses the workspace default model; memory resolves the `nano` alias.
    let nano_model = std::env::var("RANTAI_LLM_NANO_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "hy4-flash".to_owned());
    let rows = usage_rows(&pool, tenant, user).await?;
    assert_eq!(
        rows,
        vec![
            ("draft".to_owned(), "local-echo".to_owned(), 17_i64, 5_i64),
            ("memory".to_owned(), nano_model, 17_i64, 5_i64),
        ],
        "one row per side call, each tagged with its purpose"
    );

    let requests = captured.lock().map_err(|_| "capture lock poisoned")?;
    assert_eq!(requests.len(), 2, "both side calls reached the provider");
    Ok(())
}
