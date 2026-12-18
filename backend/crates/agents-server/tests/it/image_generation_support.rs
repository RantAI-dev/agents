//! Shared fixture, stubbed LLM and stubbed provider HTTP transport for image-generation suites.

use std::collections::VecDeque;
use std::error::Error;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_runtime::image_generation::{
    BoxFuture, HttpImageProvider, ImageHttpRequest, ImageHttpResponse, ImageHttpTransport,
    ImageProviderConfig, ImageProviderError, ImageProviderPort,
};
use agents_server::storage::ObjectStore;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

pub(crate) fn sse_tool_calls(calls: &[(&str, &str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (id, name, args)) in calls.iter().enumerate() {
        let chunk = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": idx,
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    }]
                }
            }]
        });
        out.push_str("data: ");
        out.push_str(&chunk.to_string());
        out.push_str("\n\n");
    }
    out.push_str("data: [DONE]\n\n");
    out
}

fn default_decision() -> String {
    json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
    .to_string()
}

pub(crate) struct StubLlm {
    pub base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<VecDeque<String>>>,
    chat_script: Arc<Mutex<VecDeque<String>>>,
}

impl StubLlm {
    pub(crate) async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let decisions: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let chat_script: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let (sink, dec, script) = (
            Arc::clone(&requests),
            Arc::clone(&decisions),
            Arc::clone(&chat_script),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let Some(body) = crate::common::read_http_body(&mut stream).await else {
                    continue;
                };
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(body.clone());
                }
                let frame = if body.contains("\"response_format\"") {
                    let payload = dec
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(default_decision);
                    sse_text(&payload)
                } else {
                    script
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(|| sse_text("stub answer"))
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    frame.len(),
                    frame
                );
                if stream.write_all(response.as_bytes()).await.is_ok() {
                    let _ = stream.flush().await;
                }
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            requests,
            decisions,
            chat_script,
        })
    }

    pub(crate) fn enqueue_chat(&self, frame: String) -> TestResult<()> {
        let mut q = self.chat_script.lock().map_err(|_| "chat queue lock")?;
        q.push_back(frame);
        Ok(())
    }

    pub(crate) fn enqueue_decision(&self) -> TestResult<()> {
        let mut q = self.decisions.lock().map_err(|_| "decision queue lock")?;
        q.push_back(default_decision());
        Ok(())
    }

    pub(crate) fn chat_requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .map(|bodies| {
                bodies
                    .iter()
                    .filter(|body| !body.contains("\"response_format\""))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub(crate) enum StubReply {
    Json(String),
    Image(Vec<u8>, String),
    Error(ImageProviderError),
}

#[derive(Clone)]
pub(crate) struct StubHttpTransport {
    replies: Arc<Mutex<VecDeque<StubReply>>>,
    captured: Arc<Mutex<Vec<ImageHttpRequest>>>,
}

impl StubHttpTransport {
    pub(crate) fn new(replies: Vec<StubReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(VecDeque::from(replies))),
            captured: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(crate) fn captured(&self) -> Vec<ImageHttpRequest> {
        self.captured
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }

    pub(crate) fn push(&self, reply: StubReply) {
        if let Ok(mut queue) = self.replies.lock() {
            queue.push_back(reply);
        }
    }
}

impl ImageHttpTransport for StubHttpTransport {
    fn send<'a>(
        &'a self,
        request: ImageHttpRequest,
    ) -> BoxFuture<'a, Result<ImageHttpResponse, ImageProviderError>> {
        Box::pin(async move {
            if let Ok(mut seen) = self.captured.lock() {
                seen.push(request);
            }
            let next = self
                .replies
                .lock()
                .ok()
                .and_then(|mut queue| queue.pop_front());
            match next {
                Some(StubReply::Json(body)) => Ok(ImageHttpResponse {
                    status: 200,
                    content_type: Some("application/json".to_owned()),
                    body: body.into_bytes(),
                }),
                Some(StubReply::Image(bytes, mime)) => Ok(ImageHttpResponse {
                    status: 200,
                    content_type: Some(mime),
                    body: bytes,
                }),
                Some(StubReply::Error(error)) => Err(error),
                None => Err(ImageProviderError::not_configured("stub_exhausted")),
            }
        })
    }
}

pub(crate) fn provider(transport: Arc<StubHttpTransport>) -> Arc<dyn ImageProviderPort> {
    Arc::new(HttpImageProvider::new(
        transport,
        ImageProviderConfig {
            tokenhub_api_key: Some(Arc::from("test-tokenhub-key")),
            openrouter_api_key: Some(Arc::from("test-openrouter-key")),
            ..ImageProviderConfig::default()
        },
    ))
}

pub(crate) struct Member {
    pub user_id: UserId,
    pub token: String,
}

pub(crate) struct Fixture {
    pub pool: DbPool,
    pub app: Router,
    pub store: ObjectStore,
    storage_dir: std::path::PathBuf,
    pub tenant: TenantId,
    pub other_tenant: TenantId,
    pub owner: Member,
    pub member: Member,
    pub outsider: Member,
    pub llm: StubLlm,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_dir);
    }
}

async fn make_member(
    pool: &DbPool,
    tenant: TenantId,
    label: &str,
    wildcard: bool,
    tenant_admin: bool,
) -> TestResult<Member> {
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user.as_uuid())
        .bind(format!("{label}-{user}@example.test"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, 'member', 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    let perms: Vec<String> = if wildcard {
        vec!["*".to_owned()]
    } else {
        vec!["tenant.view".to_owned()]
    };
    let role = RbacStore::create_role(&mut tx, label, label, &perms).await?;
    RbacStore::assign_role(&mut tx, user, role, None).await?;
    if tenant_admin {
        RbacStore::upsert_resource_grant(
            &mut tx,
            "tenant",
            tenant.as_uuid(),
            PrincipalKind::User,
            user.as_uuid(),
            AccessLevel::Admin,
        )
        .await?;
    }
    tx.commit().await?;
    let token = SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "t")
        .await?
        .access_token;
    Ok(Member {
        user_id: user,
        token,
    })
}

impl Fixture {
    pub(crate) async fn new(cloud: bool) -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = crate::common::pg_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 8).await?;
        let tenant = TenantId::new();
        let other_tenant = TenantId::new();
        for (id, name) in [(tenant, "Image Gen"), (other_tenant, "Image Gen Other")] {
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
                .bind(id.as_uuid())
                .bind(format!("image-gen-{id}"))
                .bind(name)
                .execute(migrator.raw_pool())
                .await?;
        }
        let owner = make_member(&pool, tenant, "image_owner", true, true).await?;
        let member = make_member(&pool, tenant, "image_member", true, false).await?;
        let outsider = make_member(&pool, other_tenant, "image_outsider", true, true).await?;
        for current_tenant in [tenant, other_tenant] {
            let mut tx = pool
                .begin_tenant(current_tenant, Some(owner.user_id))
                .await?;
            for (kind, credits) in [("included", 100_i64), ("pooled", 50), ("topup", 500)] {
                sqlx::query(
                    "INSERT INTO credit_grants \
                       (id, tenant_id, bucket_kind, initial_credits, remaining_credits, expires_at) \
                     VALUES ($1, $2, $3, $4, $4, NULL)",
                )
                .bind(Uuid::now_v7())
                .bind(current_tenant.as_uuid())
                .bind(kind)
                .bind(credits)
                .execute(tx.conn())
                .await?;
            }
            tx.commit().await?;
        }
        let llm = StubLlm::spawn().await?;
        let storage_dir =
            std::env::temp_dir().join(format!("rantai-it-image-gen-{}", Uuid::now_v7()));
        let store = ObjectStore::local(&storage_dir);
        let state = AppState {
            edition: if cloud {
                agents_server::Edition::Cloud
            } else {
                agents_server::Edition::Onprem
            },
            db: Some(pool.clone()),
            storage: store.clone(),
            llm_base_url: Some(Arc::from(llm.base_url.as_str())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state);
        Ok(Some(Self {
            pool,
            app,
            store,
            storage_dir,
            tenant,
            other_tenant,
            owner,
            member,
            outsider,
            llm,
        }))
    }

    pub(crate) async fn raw_call(
        &self,
        method: Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> TestResult<(StatusCode, String)> {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(token) = auth {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(key) = idem {
            builder = builder.header("idempotency-key", key);
        }
        let payload = body
            .map(|value| serde_json::to_vec(&value))
            .transpose()?
            .unwrap_or_default();
        let res: Response = self
            .app
            .clone()
            .oneshot(builder.body(Body::from(payload))?)
            .await?;
        let status = res.status();
        let bytes = res.into_body().collect().await?.to_bytes();
        Ok((status, String::from_utf8(bytes.to_vec())?))
    }

    pub(crate) async fn raw_bytes(
        &self,
        method: Method,
        path: &str,
        token: &str,
    ) -> TestResult<(StatusCode, HeaderMap, Vec<u8>)> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok((status, headers, bytes))
    }

    pub(crate) async fn call_json(
        &self,
        method: Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> TestResult<(StatusCode, Value)> {
        let (status, text) = self.raw_call(method, path, auth, body, idem).await?;
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        Ok((status, value))
    }

    pub(crate) async fn enable_model(&self, key: &str, is_default: bool) -> TestResult<()> {
        let (status, value) = self
            .call_json(
                Method::PUT,
                &format!("/v1/admin/image-models/{key}"),
                Some(&self.owner.token),
                Some(json!({
                    "isEnabled": true,
                    "isDefault": is_default
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "enable {key}: {value}");
        Ok(())
    }

    pub(crate) async fn put_image_settings(
        &self,
        token: &str,
        body: Value,
    ) -> TestResult<(StatusCode, Value)> {
        self.call_json(
            Method::PUT,
            "/v1/admin/image-generation/settings",
            Some(token),
            Some(body),
            None,
        )
        .await
    }

    pub(crate) async fn decline_proposal(
        &self,
        token: &str,
        proposal_id: Uuid,
        reason: &str,
        key: &str,
    ) -> TestResult<(StatusCode, Value)> {
        self.call_json(
            Method::POST,
            &format!("/v1/image-generation-proposals/{proposal_id}/decline"),
            Some(token),
            Some(json!({ "reason": reason })),
            Some(key),
        )
        .await
    }

    pub(crate) async fn create_chat(&self, token: &str) -> TestResult<Uuid> {
        let (status, value) = self
            .call_json(
                Method::POST,
                "/v1/chats",
                Some(token),
                Some(json!({})),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "create chat: {value}");
        Ok(serde_json::from_value(
            value.get("id").cloned().ok_or("chat id")?,
        )?)
    }

    pub(crate) async fn chat_turn(
        &self,
        token: &str,
        chat: Uuid,
        content: &str,
    ) -> TestResult<String> {
        self.llm.enqueue_decision()?;
        let (status, text) = self
            .raw_call(
                Method::POST,
                &format!("/v1/chats/{chat}/messages"),
                Some(token),
                Some(json!({"content": content})),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "chat turn: {text}");
        Ok(text)
    }

    pub(crate) async fn available_credits(&self, tenant: TenantId) -> TestResult<i64> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(remaining_credits), 0)::bigint FROM credit_grants \
             WHERE tenant_id = $1",
        )
        .bind(tenant.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(total)
    }

    pub(crate) async fn job_count(&self, tenant: TenantId) -> TestResult<i64> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM image_generation_jobs")
            .fetch_one(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(count)
    }
}

/// Base64 payload of the synthetic PNG bytes used by provider stubs.
pub(crate) fn tiny_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ]
}

pub(crate) type TestFut<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

pub(crate) async fn join_all<'a, T>(mut futures: Vec<TestFut<'a, T>>) -> Vec<T> {
    let mut outputs: Vec<Option<T>> = (0..futures.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut pending = false;
        for (index, future) in futures.iter_mut().enumerate() {
            if outputs.get(index).is_some_and(Option::is_some) {
                continue;
            }
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => {
                    if let Some(slot) = outputs.get_mut(index) {
                        *slot = Some(value);
                    }
                }
                Poll::Pending => pending = true,
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(outputs.iter_mut().filter_map(Option::take).collect())
        }
    })
    .await
}

pub(crate) fn error_code(value: &Value) -> String {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) async fn create_proposal_via_db(fx: &Fixture, chat: Uuid) -> TestResult<(Uuid, Uuid)> {
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let proposal_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM image_generation_proposals \
         WHERE tenant_id = $1 AND chat_id = $2 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(chat)
    .fetch_one(tx.conn())
    .await?;
    let quote_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM image_generation_quotes \
         WHERE tenant_id = $1 AND proposal_id = $2 AND consumed_by_job_id IS NULL \
           AND superseded_at IS NULL ORDER BY revision DESC LIMIT 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((proposal_id, quote_id))
}

pub(crate) async fn propose_with_tool(
    fx: &Fixture,
    chat: Uuid,
    model: &str,
    aspect_ratio: &str,
    settings: Value,
) -> TestResult<(Uuid, Uuid)> {
    let args = json!({
        "purpose": "background",
        "prompt": "Abstract deep blue paper shapes with soft shadows. Leave the left half clear for live text. No text or logos.",
        "aspectRatio": aspect_ratio,
        "placement": "Landing page hero",
        "referenceHandles": [],
        "model": model,
        "settings": settings,
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "c1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Propose a background")
        .await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let proposal_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM image_generation_proposals \
         WHERE tenant_id = $1 AND chat_id = $2 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(chat)
    .fetch_optional(tx.conn())
    .await?;
    let Some(proposal_id) = proposal_id else {
        return Err("proposal was not created".into());
    };
    let quote_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM image_generation_quotes \
         WHERE tenant_id = $1 AND proposal_id = $2 ORDER BY revision DESC LIMIT 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((proposal_id, quote_id))
}

pub(crate) async fn approve(
    fx: &Fixture,
    chat: Uuid,
    proposal_id: Uuid,
    quote_id: Uuid,
    key: &str,
    extra: Value,
) -> TestResult<(StatusCode, Value)> {
    let mut body = json!({
        "proposalId": proposal_id,
        "quoteId": quote_id,
        "applyOnSuccess": false,
    });
    if let Some(object) = body.as_object_mut()
        && let Some(extra) = extra.as_object()
    {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    fx.call_json(
        Method::POST,
        &format!("/v1/chats/{chat}/image-generations"),
        Some(&fx.owner.token),
        Some(body),
        Some(key),
    )
    .await
}

pub(crate) async fn job_row(
    fx: &Fixture,
    job_id: Uuid,
) -> TestResult<(String, Option<i64>, Option<Uuid>)> {
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let row: (String, Option<i64>, Option<Uuid>) = sqlx::query_as(
        "SELECT status, charged_credits, output_asset_id \
         FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn drain_asset_jobs(fx: &Fixture, tenant: TenantId) -> TestResult<()> {
    for _ in 0..20 {
        if !agents_worker::assets::run_next_asset_normalization_job(
            &fx.pool,
            &fx.store,
            Some(tenant),
        )
        .await?
        {
            break;
        }
    }
    Ok(())
}

/// Drains the shared asset normalization job and then settles the finalizing image job.
pub(crate) async fn settle_generation(
    fx: &Fixture,
    provider: &dyn ImageProviderPort,
) -> TestResult<Option<agents_worker::image_generation::ImageJobRunOutcome>> {
    drain_asset_jobs(fx, fx.tenant).await?;
    Ok(
        agents_worker::image_generation::process_next_job_for_tenant(
            &fx.pool, &fx.store, fx.tenant, provider,
        )
        .await?,
    )
}

/// Uploads a PNG into a chat, normalizes it through the shared asset service, and binds it as one
/// turn-local handle (`asset:a1`) in that chat for `generate_image` reference tests.
pub(crate) async fn seed_chat_reference_asset(
    fx: &Fixture,
    chat: Uuid,
    handle: &str,
) -> TestResult<Uuid> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(tiny_png());
    let (status, uploaded) = fx
        .call_json(
            Method::POST,
            "/v1/files",
            Some(&fx.owner.token),
            Some(json!({
                "filename": "reference.png",
                "dataBase64": encoded,
                "isIncognito": false,
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{uploaded}");
    let attachment: Uuid =
        serde_json::from_value(uploaded.get("id").cloned().ok_or("attachment id")?)?;
    fx.llm.enqueue_decision()?;
    let (status, posted) = fx
        .call_json(
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            Some(&fx.owner.token),
            Some(json!({
                "content": "Attach this reference image",
                "attachmentIds": [attachment],
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{posted}");
    drain_asset_jobs(fx, fx.tenant).await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let (asset_id, source_sha): (Uuid, String) = sqlx::query_as(
        "SELECT id, source_sha256 FROM assets \
         WHERE tenant_id = $1 AND source_kind = 'chat_attachment' AND source_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(attachment)
    .fetch_one(tx.conn())
    .await?;
    let run_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO chat_runs (id, tenant_id, session_id, user_id, status) \
         VALUES ($1, $2, $3, $4, 'completed')",
    )
    .bind(run_id)
    .bind(fx.tenant.as_uuid())
    .bind(chat)
    .bind(fx.owner.user_id.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO turn_assets \
           (id, tenant_id, chat_id, run_id, actor_user_id, message_id, handle, asset_id, \
            asset_sha256, asset_revision, allowed_use, audience) \
         VALUES ($1, $2, $3, $4, $5, NULL, $6, $7, $8, 1, 'place', 'chat')",
    )
    .bind(Uuid::now_v7())
    .bind(fx.tenant.as_uuid())
    .bind(chat)
    .bind(run_id)
    .bind(fx.owner.user_id.as_uuid())
    .bind(handle)
    .bind(asset_id)
    .bind(&source_sha)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(asset_id)
}
