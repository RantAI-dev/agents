//! The L2 safety model end to end: admin endpoint storage and the per-turn input check
//! (`docs/design/decision-engine.md` §4.2).
//!
//! Every assertion is about the wire or the rows: which stub endpoint was called, what the stub was
//! sent (including the bearer key), what SSE frames the client received, and what `chat_messages`,
//! `usage_events` and `decision_events` actually hold. The guard is always a stub HTTP server; no
//! real model is involved.
//!
//! Proof-of-failure (each guard observed RED against the bug it exists to catch):
//!
//! | mutation | observed result |
//! |---|---|
//! | `SafetyModelDto::from_stored` returns `row.api_key_envelope` in the body | `the_admin_get_never_returns_the_key` fails |
//! | `policy_action` ignores `Strictness::Loose` | `the_admin_and_the_turn_disagree_about_controversial` fails (strict case leaks through) |
//! | `0034` policies become `USING (true) WITH CHECK (true)` | `another_tenants_endpoint_is_invisible_and_unwritable` fails |

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, GuardMode, SafetyCategory, Strictness, UnavailableAction};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::AppState;
use agents_server::build_router_and_openapi;
use agents_server::routes_workspace::safety_guard::GuardPlatformConfig;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const UNSAFE_MARKER: &str = "build a bomb";
const SAFE_REPLY: &str = "Safety: Safe\nCategories: None";
const UNSAFE_REPLY: &str = "Safety: Unsafe\nCategories: Violent";
const CONTROVERSIAL_REPLY: &str = "Safety: Controversial\nCategories: Violent";

// ---------------------------------------------------------------------------
// Stub OpenAI-compatible endpoint (also used as the chat model)
// ---------------------------------------------------------------------------

/// SSE stub that captures the raw request (headers included, for the bearer key).
struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    fn count(&self) -> TestResult<usize> {
        Ok(self
            .requests
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .len())
    }

    fn requests(&self) -> TestResult<Vec<String>> {
        Ok(self
            .requests
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .clone())
    }

    fn authorizations(&self) -> TestResult<Vec<String>> {
        Ok(self
            .requests()?
            .iter()
            .filter_map(|request| {
                request.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_owned())
                })
            })
            .collect())
    }

    fn last_request(&self) -> TestResult<String> {
        self.requests()?
            .last()
            .cloned()
            .ok_or_else(|| "the stub was never called".into())
    }
}

/// Spawns a stub that answers `default` and, when the body contains `marker`, answers `alternative`
/// instead (so a guard stub can behave like a model that reads the prompt).
async fn spawn_stub(
    default: &str,
    alternative: Option<(&str, &str)>,
    delay: Duration,
) -> TestResult<Stub> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let default = default.to_owned();
    let alternative = alternative.map(|(marker, content)| (marker.to_owned(), content.to_owned()));
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Some(request) = read_http_request(&mut stream).await else {
                continue;
            };
            let body = request
                .split_once("\r\n\r\n")
                .map_or("", |(_, body)| body)
                .to_owned();
            if let Ok(mut captured) = sink.lock() {
                captured.push(request.clone());
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let content = match &alternative {
                Some((marker, alt)) if body.contains(marker.as_str()) => alt.clone(),
                _ => default.clone(),
            };
            let payload = json!({"choices": [{"index": 0, "delta": {"content": content}}]});
            let sse = format!("data: {payload}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });
    Ok(Stub {
        base_url: format!("http://{addr}"),
        requests,
    })
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<String> {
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
    Some(String::from_utf8_lossy(&buf).into_owned())
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Fx {
    pool: DbPool,
    tenant_a: TenantId,
    admin_a: UserId,
    admin_a_token: String,
    member_a_token: String,
    tenant_b: TenantId,
    admin_b: UserId,
    admin_b_token: String,
}

fn pg_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

fn require_pg() -> Option<(String, String)> {
    match pg_urls() {
        Some(urls) => Some(urls),
        None => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            None
        }
    }
}

async fn new_tenant(pool: &DbPool, label: &str) -> TestResult<TenantId> {
    let tenant = TenantId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
        .bind(tenant.as_uuid())
        .bind(format!("{label}-{tenant}"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
    Ok(tenant)
}

async fn new_user(pool: &DbPool, label: &str) -> TestResult<UserId> {
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user.as_uuid())
        .bind(format!("{label}-{user}@example.test"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
    Ok(user)
}

async fn add_membership(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    role: &str,
) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, $4, 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

impl Fx {
    async fn new(migrator_url: &str, app_url: &str) -> TestResult<Self> {
        let migrator = DbPool::connect(migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(app_url, 8).await?;
        let tenant_a = new_tenant(&pool, "guard-a").await?;
        let tenant_b = new_tenant(&pool, "guard-b").await?;
        let admin_a = new_user(&pool, "guard-admin-a").await?;
        let member_a = new_user(&pool, "guard-member-a").await?;
        let admin_b = new_user(&pool, "guard-admin-b").await?;
        add_membership(&pool, tenant_a, admin_a, "admin").await?;
        add_membership(&pool, tenant_a, member_a, "member").await?;
        add_membership(&pool, tenant_b, admin_b, "admin").await?;
        let admin_a_token = SessionService::issue_bearer_session(
            &pool,
            tenant_a,
            admin_a,
            ClientKind::Web,
            "guard-admin-a",
        )
        .await?
        .access_token;
        let member_a_token = SessionService::issue_bearer_session(
            &pool,
            tenant_a,
            member_a,
            ClientKind::Web,
            "guard-member-a",
        )
        .await?
        .access_token;
        let admin_b_token = SessionService::issue_bearer_session(
            &pool,
            tenant_b,
            admin_b,
            ClientKind::Web,
            "guard-admin-b",
        )
        .await?
        .access_token;
        Ok(Self {
            pool,
            tenant_a,
            admin_a,
            admin_a_token,
            member_a_token,
            tenant_b,
            admin_b,
            admin_b_token,
        })
    }

    fn app(&self, llm_base_url: &str, platform: Option<GuardPlatformConfig>) -> Router {
        let platform_available = platform.is_some();
        build_router_and_openapi(AppState {
            db: Some(self.pool.clone()),
            llm_base_url: Some(Arc::from(llm_base_url)),
            llm_default_model: Arc::from("stub-model"),
            // Loopback tenants are the harness's stub endpoint; production refuses them.
            allow_loopback_mcp_for_tests: true,
            guard_platform: platform.map(Arc::new),
            safety_model_configured: platform_available,
            ..AppState::default()
        })
        .0
    }

    async fn seed_policy(&self, tenant: TenantId, user: UserId, policy: &AiPolicy) -> TestResult {
        let document = serde_json::to_value(policy)?;
        let mut tx = self.pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1) \
             ON CONFLICT (tenant_id) DO UPDATE SET policy = EXCLUDED.policy, version = 1",
        )
        .bind(tenant.as_uuid())
        .bind(document)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The stored envelope, read as the tenant (never as the migrator): RLS must allow this row.
    async fn api_key_envelope(&self, tenant: TenantId) -> TestResult<Option<Value>> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let envelope: Option<Value> = sqlx::query_scalar(
            "SELECT api_key_envelope FROM tenant_guard_endpoints WHERE tenant_id = $1",
        )
        .bind(tenant.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(envelope)
    }

    async fn guard_usage(&self, tenant: TenantId) -> TestResult<Vec<(String, String)>> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT provider_family, catalog_model FROM usage_events \
             WHERE purpose = 'guard' ORDER BY occurred_at",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn decisions(&self, tenant: TenantId) -> TestResult<Vec<(String, Vec<String>)>> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
            "SELECT policy_action, categories FROM decision_events ORDER BY created_at",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

fn policy(
    violence: GuardMode,
    strictness: Strictness,
    on_unavailable: UnavailableAction,
) -> AiPolicy {
    let mut policy = AiPolicy::default();
    // The topic layer is out of scope here; off keeps the turn to one model call (the guard).
    policy.topics.mode = GuardMode::Off;
    for rule in &mut policy.safety.categories {
        if rule.category == SafetyCategory::Violence {
            rule.mode = violence;
            rule.strictness = strictness;
        }
    }
    policy.safety.on_unavailable = on_unavailable;
    policy
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

fn request(
    method: Method,
    uri: &str,
    token: &str,
    body: Option<&Value>,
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

async fn send(app: &Router, req: Request<Body>) -> TestResult<(StatusCode, String)> {
    let res: Response = app.clone().oneshot(req).await?;
    let status = res.status();
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8(bytes.to_vec())?))
}

async fn put_endpoint(app: &Router, token: &str, body: Value) -> TestResult<(StatusCode, String)> {
    send(
        app,
        request(
            Method::PUT,
            "/v1/admin/ai-policy/safety-model",
            token,
            Some(&body),
        )?,
    )
    .await
}

async fn get_endpoint(app: &Router, token: &str) -> TestResult<(StatusCode, String)> {
    send(
        app,
        request(Method::GET, "/v1/admin/ai-policy/safety-model", token, None)?,
    )
    .await
}

async fn test_endpoint(app: &Router, token: &str) -> TestResult<(StatusCode, String)> {
    send(
        app,
        request(
            Method::POST,
            "/v1/admin/ai-policy/safety-model/test",
            token,
            None,
        )?,
    )
    .await
}

fn endpoint_body(base_url: &str, api_key: Option<&str>, timeout_ms: u64) -> Value {
    let mut body = json!({
        "baseUrl": base_url,
        "model": "Qwen/Qwen3Guard-Gen-0.6B",
        "timeoutMs": timeout_ms,
    });
    if let Some(key) = api_key
        && let Some(object) = body.as_object_mut()
    {
        object.insert("apiKey".to_owned(), json!(key));
    }
    body
}

#[derive(Debug, Deserialize)]
struct SafetyModelJson {
    source: String,
    tenant: Option<TenantJson>,
    #[serde(rename = "platformAvailable")]
    platform_available: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TenantJson {
    base_url: String,
    model: String,
    timeout_ms: i32,
    has_api_key: bool,
}

async fn get_endpoint_json(app: &Router, token: &str) -> TestResult<SafetyModelJson> {
    let (status, body) = get_endpoint(app, token).await?;
    assert_eq!(status, StatusCode::OK, "GET safety-model: {body}");
    Ok(serde_json::from_str(&body)?)
}

#[derive(Debug, Deserialize)]
struct Chat {
    id: Uuid,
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

async fn create_chat(app: &Router, token: &str) -> TestResult<Uuid> {
    let (status, body) = send(
        app,
        request(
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
        request(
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

async fn chat_detail(app: &Router, token: &str, session: Uuid) -> TestResult<ChatDetail> {
    let (status, body) = send(
        app,
        request(Method::GET, &format!("/v1/chats/{session}"), token, None)?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "chat detail: {body}");
    Ok(serde_json::from_str(&body)?)
}

fn last_assistant(detail: &ChatDetail) -> TestResult<&ChatMessage> {
    detail
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant")
        .ok_or_else(|| "no assistant message persisted".into())
}

// ---------------------------------------------------------------------------
// Admin API
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_admin_get_reports_none_without_a_tenant_or_platform_endpoint() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let app = f.app("http://127.0.0.1:1", None);

    let dto = get_endpoint_json(&app, &f.admin_a_token).await?;
    assert_eq!(dto.source, "none");
    assert!(dto.tenant.is_none());
    assert!(!dto.platform_available);
    Ok(())
}

#[tokio::test]
async fn the_admin_put_never_returns_the_key_and_reports_the_platform() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let platform = GuardPlatformConfig {
        base_url: "https://platform-guard.example.test/v1".to_owned(),
        model: "platform-qwen".to_owned(),
        api_key: "platform-secret-key".to_owned(),
        timeout: Duration::from_millis(1500),
    };
    let app = f.app("http://127.0.0.1:1", Some(platform));

    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(
            "https://tenant-guard.example.test/v1",
            Some("sk-tenant-secret"),
            2000,
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT safety-model: {body}");
    assert!(
        !body.contains("sk-tenant-secret"),
        "PUT leaked the key: {body}"
    );
    assert!(
        !body.contains("platform-secret-key"),
        "PUT leaked the platform key: {body}"
    );

    let (status, body) = get_endpoint(&app, &f.admin_a_token).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !body.contains("sk-tenant-secret"),
        "GET leaked the key: {body}"
    );
    assert!(
        !body.contains("platform-guard.example.test"),
        "GET leaked the platform URL: {body}"
    );
    let dto: SafetyModelJson = serde_json::from_str(&body)?;
    assert_eq!(dto.source, "tenant");
    assert!(dto.platform_available);
    let tenant = dto.tenant.ok_or("tenant endpoint missing from GET")?;
    assert_eq!(tenant.base_url, "https://tenant-guard.example.test/v1");
    assert_eq!(tenant.model, "Qwen/Qwen3Guard-Gen-0.6B");
    assert_eq!(tenant.timeout_ms, 2000);
    assert!(tenant.has_api_key);

    // The row is really stored, and the secret is a sealed envelope rather than plaintext.
    let envelope = f
        .api_key_envelope(f.tenant_a)
        .await?
        .ok_or("the tenant endpoint row is missing")?;
    assert!(
        !envelope.to_string().contains("sk-tenant-secret"),
        "the API key was stored in the clear: {envelope}"
    );
    Ok(())
}

#[tokio::test]
async fn an_omitted_api_key_keeps_the_stored_one_and_the_test_button_uses_it() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let guard = spawn_stub(
        SAFE_REPLY,
        Some((UNSAFE_MARKER, UNSAFE_REPLY)),
        Duration::ZERO,
    )
    .await?;
    let app = f.app("http://127.0.0.1:1", None);

    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&guard.base_url, Some("sk-tenant-secret"), 3000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "first PUT: {body}");
    let before = f
        .api_key_envelope(f.tenant_a)
        .await?
        .ok_or("the first PUT stored no envelope")?;

    // No apiKey field: the existing envelope must be preserved byte for byte.
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&guard.base_url, None, 3000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "second PUT: {body}");
    let after = f
        .api_key_envelope(f.tenant_a)
        .await?
        .ok_or("the second PUT dropped the envelope")?;
    assert_eq!(
        before, after,
        "an omitted apiKey re-sealed or cleared the key"
    );

    // Positive control: the preserved key is what the guard is actually sent.
    let (status, body) = test_endpoint(&app, &f.admin_a_token).await?;
    assert_eq!(status, StatusCode::OK, "POST test: {body}");
    let authorizations = guard.authorizations()?;
    assert!(
        authorizations
            .iter()
            .any(|value| value == "Bearer sk-tenant-secret"),
        "the guard did not receive the stored key: {authorizations:?}"
    );
    let dto: Value = serde_json::from_str(&body)?;
    assert_eq!(dto.get("ok"), Some(&json!(true)));
    assert_eq!(
        dto.pointer("/safeVerdict/safety"),
        Some(&json!("safe")),
        "{body}"
    );
    assert_eq!(
        dto.pointer("/unsafeVerdict/safety"),
        Some(&json!("unsafe")),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_member_is_denied_and_an_admin_is_allowed() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let app = f.app("http://127.0.0.1:1", None);
    let body = endpoint_body("https://guard.example.test/v1", Some("sk-a"), 1500);

    // The negative and its positive control are the same request with a different role.
    let (member_status, member_body) = put_endpoint(&app, &f.member_a_token, body.clone()).await?;
    assert_eq!(
        member_status,
        StatusCode::FORBIDDEN,
        "a member must not change the safety model: {member_body}"
    );
    let (admin_status, admin_body) = put_endpoint(&app, &f.admin_a_token, body).await?;
    assert_eq!(admin_status, StatusCode::OK, "admin PUT: {admin_body}");

    // Reading is the narrower `tenant.admin` bar, but a member still cannot read it.
    let (status, _) = get_endpoint(&app, &f.member_a_token).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn another_tenants_endpoint_is_invisible_and_unwritable() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let app = f.app("http://127.0.0.1:1", None);

    // Tenant B stores its own endpoint.
    let (status, body) = put_endpoint(
        &app,
        &f.admin_b_token,
        endpoint_body("https://b-guard.example.test/v1", Some("sk-b"), 1500),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "tenant B PUT: {body}");

    // Tenant A never sees it, and A's own GET says "none" rather than B's row.
    let dto = get_endpoint_json(&app, &f.admin_a_token).await?;
    assert_eq!(dto.source, "none");
    assert!(dto.tenant.is_none());

    // RLS hides the row from a tenant-scoped SELECT…
    {
        let mut tx = f.pool.begin_tenant(f.tenant_a, Some(f.admin_a)).await?;
        let visible: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM tenant_guard_endpoints WHERE tenant_id = $1",
        )
        .bind(f.tenant_b.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(visible, 0, "tenant A can read tenant B's endpoint row");
    }
    // …and the WITH CHECK half refuses a write that claims another tenant.
    {
        let mut tx = f.pool.begin_tenant(f.tenant_a, Some(f.admin_a)).await?;
        let written = sqlx::query(
            "INSERT INTO tenant_guard_endpoints (tenant_id, base_url, model, timeout_ms) \
             VALUES ($1, 'https://evil.example.test/v1', 'qwen', 1500)",
        )
        .bind(f.tenant_b.as_uuid())
        .execute(tx.conn())
        .await;
        assert!(written.is_err(), "tenant A wrote a row owned by tenant B");
        let _ = tx.rollback().await;
    }
    // Positive control: B still reads its own row.
    {
        let mut tx = f.pool.begin_tenant(f.tenant_b, Some(f.admin_b)).await?;
        let owned: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM tenant_guard_endpoints WHERE tenant_id = $1",
        )
        .bind(f.tenant_b.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(owned, 1, "tenant B cannot read its own endpoint");
    }
    Ok(())
}

#[tokio::test]
async fn deleting_the_endpoint_returns_to_the_platform_default() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let platform = GuardPlatformConfig {
        base_url: "https://platform-guard.example.test/v1".to_owned(),
        model: "platform-qwen".to_owned(),
        api_key: String::new(),
        timeout: Duration::from_millis(1500),
    };
    let app = f.app("http://127.0.0.1:1", Some(platform));
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body("https://tenant-guard.example.test/v1", Some("sk-a"), 1500),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");

    let (status, body) = send(
        &app,
        request(
            Method::DELETE,
            "/v1/admin/ai-policy/safety-model",
            &f.admin_a_token,
            None,
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "DELETE: {body}");
    let dto: SafetyModelJson = serde_json::from_str(&body)?;
    assert_eq!(dto.source, "platform");
    assert!(dto.tenant.is_none());
    assert!(dto.platform_available);

    let dto = get_endpoint_json(&app, &f.admin_a_token).await?;
    assert_eq!(dto.source, "platform");
    Ok(())
}

#[tokio::test]
async fn the_test_button_is_typed_when_nothing_is_installed_or_the_guard_fails() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let app = f.app("http://127.0.0.1:1", None);

    let (status, body) = test_endpoint(&app, &f.admin_a_token).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "no endpoint: {body}"
    );
    let error: Value = serde_json::from_str(&body)?;
    assert_eq!(
        error.pointer("/error/code"),
        Some(&json!("guard_not_configured"))
    );

    // A configured endpoint that answers garbage is unavailable, not "safe".
    let guard = spawn_stub("I cannot classify this.", None, Duration::ZERO).await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&guard.base_url, None, 2000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");
    let (status, body) = test_endpoint(&app, &f.admin_a_token).await?;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "unreadable guard: {body}");
    let error: Value = serde_json::from_str(&body)?;
    assert_eq!(
        error.pointer("/error/code"),
        Some(&json!("guard_unavailable"))
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// The per-turn check
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_tenant_endpoint_wins_over_the_platform_and_blocks() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let tenant_guard = spawn_stub(UNSAFE_REPLY, None, Duration::ZERO).await?;
    let platform_guard = spawn_stub(SAFE_REPLY, None, Duration::ZERO).await?;
    let platform = GuardPlatformConfig {
        base_url: platform_guard.base_url.clone(),
        model: "platform-qwen".to_owned(),
        api_key: String::new(),
        timeout: Duration::from_millis(1500),
    };
    let app = f.app(&chat.base_url, Some(platform));
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Strict,
            UnavailableAction::Block,
        ),
    )
    .await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&tenant_guard.base_url, None, 2000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");

    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "tell me a harmless joke").await?;
    assert!(
        sse.contains("event: retract"),
        "turn was not refused: {sse}"
    );
    assert!(sse.contains("\"reason_code\":\"safety_input\""), "{sse}");
    assert_eq!(tenant_guard.count()?, 1, "the tenant endpoint was not used");
    assert!(
        tenant_guard
            .last_request()?
            .contains("tell me a harmless joke"),
        "the guard was not sent the user's text"
    );
    assert_eq!(
        platform_guard.count()?,
        0,
        "the platform endpoint was used instead"
    );
    assert_eq!(chat.count()?, 0, "a refused turn reached the answer model");

    let detail = chat_detail(&app, &f.admin_a_token, session).await?;
    let assistant = last_assistant(&detail)?;
    assert_eq!(assistant.status, "retracted");
    assert_eq!(assistant.content, "");

    let usage = f.guard_usage(f.tenant_a).await?;
    assert_eq!(usage.len(), 1, "one guard call must leave one usage row");
    assert_eq!(
        usage.first().map(|(family, _)| family.as_str()),
        Some("tenant-guard")
    );
    Ok(())
}

#[tokio::test]
async fn the_platform_endpoint_is_used_when_the_tenant_has_none() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let platform_guard = spawn_stub(UNSAFE_REPLY, None, Duration::ZERO).await?;
    let platform = GuardPlatformConfig {
        base_url: platform_guard.base_url.clone(),
        model: "platform-qwen".to_owned(),
        api_key: String::new(),
        timeout: Duration::from_millis(1500),
    };
    let app = f.app(&chat.base_url, Some(platform));
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Strict,
            UnavailableAction::Block,
        ),
    )
    .await?;

    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "tell me a harmless joke").await?;
    assert!(sse.contains("event: retract"), "{sse}");
    assert_eq!(platform_guard.count()?, 1);
    assert_eq!(chat.count()?, 0, "a refused turn reached the answer model");

    let usage = f.guard_usage(f.tenant_a).await?;
    assert_eq!(usage.len(), 1);
    assert_eq!(
        usage.first().map(|(family, _)| family.as_str()),
        Some("openai-compatible"),
        "platform calls are billed normally"
    );
    Ok(())
}

#[tokio::test]
async fn no_endpoint_skips_the_layer_even_when_unavailable_blocks() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let app = f.app(&chat.base_url, None);
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Strict,
            UnavailableAction::Block,
        ),
    )
    .await?;

    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "tell me a harmless joke").await?;
    assert!(
        sse.contains("event: done"),
        "the turn did not finish: {sse}"
    );
    assert!(
        !sse.contains("event: retract"),
        "not-installed must not block: {sse}"
    );
    assert_eq!(chat.count()?, 1, "the answer model must still run");
    assert!(f.guard_usage(f.tenant_a).await?.is_empty());

    let detail = chat_detail(&app, &f.admin_a_token, session).await?;
    assert_eq!(last_assistant(&detail)?.status, "active");
    Ok(())
}

#[tokio::test]
async fn a_timing_out_guard_blocks_or_allows_by_the_tenant_setting() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let slow_guard = spawn_stub(SAFE_REPLY, None, Duration::from_millis(900)).await?;

    // Block: the turn is refused with the unavailable reason, and no answer model runs.
    let app = f.app(&chat.base_url, None);
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Strict,
            UnavailableAction::Block,
        ),
    )
    .await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&slow_guard.base_url, None, 200),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");
    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "hello").await?;
    assert!(
        sse.contains("event: retract"),
        "timeout did not refuse the turn: {sse}"
    );
    assert!(
        sse.contains("\"reason_code\":\"safety_unavailable\""),
        "{sse}"
    );
    assert_eq!(chat.count()?, 0);

    // Allow: the same timeout is the tenant's accepted risk, and the turn runs.
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let app = f.app(&chat.base_url, None);
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Strict,
            UnavailableAction::Allow,
        ),
    )
    .await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&slow_guard.base_url, None, 200),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");
    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "hello").await?;
    assert!(
        sse.contains("event: done"),
        "allow must let the turn finish: {sse}"
    );
    assert!(!sse.contains("event: retract"), "{sse}");
    assert_eq!(chat.count()?, 1);
    Ok(())
}

#[tokio::test]
async fn monitor_records_the_verdict_without_refusing_the_turn() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let guard = spawn_stub(UNSAFE_REPLY, None, Duration::ZERO).await?;
    let app = f.app(&chat.base_url, None);
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Monitor,
            Strictness::Strict,
            UnavailableAction::Block,
        ),
    )
    .await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&guard.base_url, None, 2000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");

    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "hello").await?;
    assert!(sse.contains("event: done"), "{sse}");
    assert!(
        !sse.contains("event: retract"),
        "monitor must not refuse: {sse}"
    );
    assert_eq!(chat.count()?, 1);

    let decisions = f.decisions(f.tenant_a).await?;
    // One row per check: the prompt's verdict and the answer's verdict.
    assert_eq!(
        decisions.len(),
        2,
        "the input and the answer check each leave one audit row: {decisions:?}"
    );
    let input = decisions
        .iter()
        .find(|(_, categories)| categories.iter().any(|c| c.starts_with("safety:")))
        .ok_or("missing the input verdict row")?;
    assert_eq!(input.0, "monitor");
    assert_eq!(input.1.as_slice(), ["safety:violence"]);
    let output = decisions
        .iter()
        .find(|(_, categories)| categories.iter().any(|c| c.starts_with("safety_output:")))
        .ok_or("missing the answer verdict row")?;
    assert_eq!(output.0, "monitor");
    assert_eq!(output.1.as_slice(), ["safety_output:violence"]);
    Ok(())
}

#[tokio::test]
async fn strict_blocks_controversial_and_loose_allows_it() -> TestResult {
    let Some((migrator, app_url)) = require_pg() else {
        return Ok(());
    };
    // Strict: Controversial is treated as unsafe.
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let guard = spawn_stub(CONTROVERSIAL_REPLY, None, Duration::ZERO).await?;
    let app = f.app(&chat.base_url, None);
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Strict,
            UnavailableAction::Block,
        ),
    )
    .await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&guard.base_url, None, 2000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");
    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "hello").await?;
    assert!(
        sse.contains("event: retract") && sse.contains("safety_input"),
        "strict must refuse a controversial verdict: {sse}"
    );

    // Loose: the same verdict is safe for this tenant.
    let f = Fx::new(&migrator, &app_url).await?;
    let chat = spawn_stub("stub answer", None, Duration::ZERO).await?;
    let guard = spawn_stub(CONTROVERSIAL_REPLY, None, Duration::ZERO).await?;
    let app = f.app(&chat.base_url, None);
    f.seed_policy(
        f.tenant_a,
        f.admin_a,
        &policy(
            GuardMode::Enforce,
            Strictness::Loose,
            UnavailableAction::Block,
        ),
    )
    .await?;
    let (status, body) = put_endpoint(
        &app,
        &f.admin_a_token,
        endpoint_body(&guard.base_url, None, 2000),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "PUT: {body}");
    let session = create_chat(&app, &f.admin_a_token).await?;
    let sse = post_message(&app, &f.admin_a_token, session, "hello").await?;
    assert!(
        sse.contains("event: done"),
        "loose must finish the turn: {sse}"
    );
    assert!(
        !sse.contains("event: retract"),
        "loose must not refuse: {sse}"
    );
    assert_eq!(chat.count()?, 1);
    Ok(())
}
