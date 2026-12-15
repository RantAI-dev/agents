//! Creation intent, edit target, and permission for a chat turn (B2b): an explicit
//! `prismIntent` picks the Prism and version the prompt is built from, follow-ups start
//! from the saved head, long sources are never silently clipped, and the save that
//! follows honors the version the model was shown.
use crate::common::*;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, BuiltinEntity, GuardMode, PiiAction, SafetyCategory};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_mcp::jcs::sha256_hex;
use agents_server::routes_workspace::safety_guard::GuardPlatformConfig;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Barrier;
use uuid::Uuid;

fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}});
    format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

/// A raw SSE stream from arbitrary deltas, optionally cut short at the output limit.
fn sse_deltas(deltas: &[Value], finish_reason: Option<&str>) -> String {
    let mut out = String::new();
    for delta in deltas {
        let chunk = json!({"choices": [{"delta": delta}]});
        out.push_str(&format!("data: {chunk}\n\n"));
    }
    if let Some(reason) = finish_reason {
        let chunk = json!({"choices": [{"delta": {}, "finish_reason": reason}]});
        out.push_str(&format!("data: {chunk}\n\n"));
    }
    out.push_str("data: [DONE]\n\n");
    out
}

fn deck(heading: &str) -> String {
    format!(
        "{{\"title\":\"Review\",\"themeId\":\"corporate\",\"aspectRatio\":\"16:9\",\
         \"slides\":[{{\"slideNumber\":1,\"layoutKind\":\"bullets\",\"heading\":\"{heading}\",\
         \"bullets\":[\"One\"],\"speakerNotes\":null}}]}}"
    )
}

#[derive(Clone)]
struct QueuedReply {
    payload: String,
    raw: bool,
    gate: Option<Arc<Barrier>>,
}

impl QueuedReply {
    fn text(payload: &str) -> Self {
        Self {
            payload: payload.to_owned(),
            raw: false,
            gate: None,
        }
    }
}

/// Answers every model call with the next queued reply and keeps each request body, so a
/// test can read the system prompt and the model the turn actually sent.
struct Stub {
    base_url: String,
    replies: Arc<Mutex<VecDeque<QueuedReply>>>,
    captured: Arc<Mutex<Vec<String>>>,
    delay_ms: Arc<Mutex<u64>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let replies: Arc<Mutex<VecDeque<QueuedReply>>> = Arc::new(Mutex::new(VecDeque::new()));
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let delay_ms = Arc::new(Mutex::new(0_u64));
        let (r, c, d) = (
            Arc::clone(&replies),
            Arc::clone(&captured),
            Arc::clone(&delay_ms),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let (r, c, d) = (Arc::clone(&r), Arc::clone(&c), Arc::clone(&d));
                tokio::spawn(async move {
                    let Some(body) = read_http_body(&mut stream).await else {
                        return;
                    };
                    // The routing decision call is not an answer call: it gets the
                    // allow verdict and is not captured as an answer prompt.
                    if body.contains("\"response_format\"") {
                        let frame = sse_text(
                            &json!({
                                "standaloneQuery": "standalone",
                                "route": {"candidates": [], "switch": false},
                                "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
                            })
                            .to_string(),
                        );
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            frame.len(),
                            frame
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.flush().await;
                        return;
                    }
                    let delay = d.lock().map_or(0, |mut v| {
                        let taken = *v;
                        *v = 0;
                        taken
                    });
                    let reply = r
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(|| QueuedReply::text("stub answer"));
                    if let Ok(mut seen) = c.lock() {
                        seen.push(body);
                    }
                    if let Some(gate) = &reply.gate {
                        gate.wait().await;
                    }
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let frame = if reply.raw {
                        reply.payload
                    } else {
                        sse_text(&reply.payload)
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        frame.len(),
                        frame
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            replies,
            captured,
            delay_ms,
        })
    }

    fn enqueue(&self, reply: &str) -> TestResult<()> {
        let mut queue = self.replies.lock().map_err(|_| "reply queue lock")?;
        queue.push_back(QueuedReply::text(reply));
        Ok(())
    }

    fn enqueue_raw(&self, body: &str) -> TestResult<()> {
        let mut queue = self.replies.lock().map_err(|_| "reply queue lock")?;
        queue.push_back(QueuedReply {
            payload: body.to_owned(),
            raw: true,
            gate: None,
        });
        Ok(())
    }

    fn enqueue_gated(&self, reply: &str, gate: Arc<Barrier>) -> TestResult<()> {
        let mut queue = self.replies.lock().map_err(|_| "reply queue lock")?;
        queue.push_back(QueuedReply {
            payload: reply.to_owned(),
            raw: false,
            gate: Some(gate),
        });
        Ok(())
    }

    fn set_delay_ms(&self, ms: u64) -> TestResult<()> {
        *self.delay_ms.lock().map_err(|_| "delay lock")? = ms;
        Ok(())
    }

    fn captured_count(&self) -> usize {
        self.captured.lock().map_or(0, |seen| seen.len())
    }

    async fn wait_captured(&self, want: usize) -> TestResult<()> {
        for _ in 0..500 {
            if self.captured_count() >= want {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!(
            "model was called {} times, wanted {want}",
            self.captured_count()
        )
        .into())
    }

    fn bodies(&self) -> Vec<String> {
        self.captured
            .lock()
            .map_or_else(|_| Vec::new(), |seen| seen.clone())
    }

    /// The system prompt of the `index`-th model call (`0` is the first), or empty.
    fn system_prompt(&self, index: usize) -> String {
        let bodies = self.bodies();
        let Some(body) = bodies.get(index) else {
            return String::new();
        };
        let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        value
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|messages| messages.first())
            .and_then(|first| first.get("content"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    fn model_of(&self, index: usize) -> String {
        let bodies = self.bodies();
        let Some(body) = bodies.get(index) else {
            return String::new();
        };
        let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }
}

struct Fx {
    pool: DbPool,
    app: Router,
    state: AppState,
    tenant_a: TenantId,
    owner: UserId,
    tok_owner: String,
    tok_other: String,
    tok_outsider: String,
    stub: Stub,
}

impl Fx {
    async fn new() -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = pg_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 16).await?;

        let tenant_a = TenantId::new();
        let tenant_b = TenantId::new();
        let owner = UserId::new();
        let other = UserId::new();
        let outsider = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'A'), ($3, $4, 'B')")
            .bind(tenant_a.as_uuid())
            .bind(format!("prism-intent-a-{}", tenant_a.as_uuid().simple()))
            .bind(tenant_b.as_uuid())
            .bind(format!("prism-intent-b-{}", tenant_b.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        for (uid, name) in [(owner, "Owner"), (other, "Other"), (outsider, "Outsider")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(uid.as_uuid())
                .bind(format!(
                    "{}-{name}@prism-intent.local",
                    uid.as_uuid().simple()
                ))
                .bind(name)
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tid, uid) in [(tenant_a, owner), (tenant_a, other), (tenant_b, outsider)] {
            let mut tx = migrator.begin_tenant(tid, Some(uid)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, 'admin', 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tid.as_uuid())
            .bind(uid.as_uuid())
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
                 VALUES ($1, $2, $3, 'Admin', ARRAY['*'])",
            )
            .bind(Uuid::now_v7())
            .bind(tid.as_uuid())
            .bind(format!("admin-{}", uid.as_uuid().simple()))
            .execute(tx.conn())
            .await?;
            let role_id: Uuid = sqlx::query_scalar(
                "SELECT id FROM org_roles WHERE tenant_id = $1 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(tid.as_uuid())
            .fetch_one(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tid.as_uuid())
            .bind(uid.as_uuid())
            .bind(role_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let tok_owner = token(&pool, tenant_a, owner).await?;
        let tok_other = token(&pool, tenant_a, other).await?;
        let tok_outsider = SessionService::issue_bearer_session(
            &pool,
            tenant_b,
            outsider,
            ClientKind::Mobile,
            "outsider",
        )
        .await?
        .access_token;
        let stub = Stub::spawn().await?;
        let state = AppState {
            db: Some(pool.clone()),
            llm_base_url: Some(Arc::from(stub.base_url.as_str())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state.clone());
        Ok(Some(Self {
            pool,
            app,
            state,
            tenant_a,
            owner,
            tok_owner,
            tok_other,
            tok_outsider,
            stub,
        }))
    }

    fn rebuild(&mut self) {
        self.app = build_router_and_openapi(self.state.clone()).0;
    }

    async fn set_policy(&self, policy: &AiPolicy) -> TestResult<()> {
        let mut tx = self.pool.begin_tenant(self.tenant_a, None).await?;
        sqlx::query(
            "INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1) \
             ON CONFLICT (tenant_id) DO UPDATE SET policy = EXCLUDED.policy, \
               version = tenant_ai_policies.version + 1",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(serde_json::to_value(policy)?)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn wait_repair(&self, chat: Uuid, expected: &str) -> TestResult<Value> {
        for _ in 0..150 {
            let reg = self.registry(chat).await?;
            let occ = reg
                .pointer("/occurrences/0")
                .cloned()
                .unwrap_or(Value::Null);
            if occ.get("repairStatus").and_then(Value::as_str) == Some(expected) {
                return Ok(occ);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("repair never reached {expected}").into())
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, Value)> {
        let res = call(&self.app, method, uri, token, body).await?;
        let status = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    async fn post_message(
        &self,
        token: &str,
        chat: Uuid,
        body: Value,
    ) -> TestResult<(StatusCode, String)> {
        let res = call(
            &self.app,
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            token,
            Some(body),
        )
        .await?;
        let status = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        Ok((status, text))
    }

    async fn turn(&self, chat: Uuid, body: Value) -> TestResult<String> {
        let (status, text) = self.post_message(&self.tok_owner, chat, body).await?;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains("event: done"), "turn must finish: {text}");
        Ok(text)
    }

    async fn chat(&self, token: &str, incognito: bool) -> TestResult<Uuid> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/chats",
                token,
                Some(json!({ "title": "intent", "isIncognito": incognito })),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(
            value.get("id").cloned().ok_or("chat id")?,
        )?)
    }

    /// Creates an html Prism at v1 and returns its id.
    async fn make_prism(&self, title: &str, body: &str) -> TestResult<Uuid> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                &self.tok_owner,
                Some(json!({
                    "kind": "html", "title": title, "entryFile": "index.html",
                    "bodyContent": body,
                    "files": [{ "path": "index.html", "contentType": "text/html",
                                 "sizeBytes": body.len(), "sha256Hex": sha256_hex(body) }]
                })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(serde_json::from_value(
            value.get("id").cloned().ok_or("prism id")?,
        )?)
    }

    /// One Studio edit: a new immutable version from the person, not the chat.
    async fn studio_version(&self, prism: Uuid, body: &str, expected: i64) -> TestResult<()> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism}/versions"),
                &self.tok_owner,
                Some(json!({ "bodyContent": body, "expectedBaseVersion": expected })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    /// `(version, body)` pairs of a Prism, newest first.
    async fn versions(&self, prism: Uuid) -> TestResult<Vec<(i64, String)>> {
        let (status, value) = self
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism}"),
                &self.tok_owner,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let rows = value
            .get("versions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(rows
            .iter()
            .map(|row| {
                (
                    row.get("version")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                    row.get("bodyContent")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                )
            })
            .collect())
    }

    async fn registry(&self, chat: Uuid) -> TestResult<Value> {
        let (status, value) = self
            .call(
                Method::GET,
                &format!("/v1/chats/{chat}/prisms"),
                &self.tok_owner,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(value)
    }

    async fn save_artifact(
        &self,
        chat: Uuid,
        message_id: &str,
        ordinal: i64,
        extra: Value,
    ) -> TestResult<(StatusCode, Value)> {
        let mut body = json!({ "messageId": message_id, "ordinal": ordinal });
        if let Value::Object(map) = extra {
            body.as_object_mut()
                .ok_or("save body is not an object")?
                .extend(map);
        }
        self.call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &self.tok_owner,
            Some(body),
        )
        .await
    }

    async fn chat_messages(&self, chat: Uuid) -> TestResult<Vec<Value>> {
        let (status, value) = self
            .call(
                Method::GET,
                &format!("/v1/chats/{chat}"),
                &self.tok_owner,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(value
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    fn assistant_message_id(messages: &[Value], needle: &str) -> TestResult<String> {
        let found = messages
            .iter()
            .find(|m| {
                m.get("role").and_then(Value::as_str) == Some("assistant")
                    && m.get("content")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.contains(needle))
            })
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("no assistant message containing {needle}"))?;
        Ok(found.to_owned())
    }

    async fn set_prisms_pref(&self, on: bool) -> TestResult<()> {
        let (status, value) = self
            .call(
                Method::PATCH,
                "/v1/me/personalization",
                &self.tok_owner,
                Some(json!({ "preferencesJson": { "prisms": on } })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    fn tag(id: &str, body: &str) -> String {
        format!("<rantai-artifact id=\"{id}\" kind=\"html\" title=\"Doc\">{body}</rantai-artifact>")
    }
}

#[tokio::test]
async fn edit_of_old_version_sends_that_version_and_saves_as_the_next_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.make_prism("Doc", "<h1>OLDTOKEN</h1>").await?;
    fx.studio_version(prism, "<h1>MIDTOKEN</h1>", 1).await?;
    fx.studio_version(prism, "<h1>HEADTOKEN</h1>", 2).await?;
    // The chat knows this Prism as `doc` (bound by an earlier answer).
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let (status, value) = fx
        .call(
            Method::PUT,
            &format!("/v1/chats/{chat}/prisms/occurrences"),
            &fx.tok_owner,
            Some(json!({
                "messageId": "m-old", "ordinal": 0, "slug": "doc", "prismId": prism,
                "kind": "html", "version": 3, "contentSha256": sha256_hex("<h1>HEADTOKEN</h1>")
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");

    fx.stub
        .enqueue(&Fx::tag("doc", "<h1>EDITEDOLDTOKEN</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "change only the heading",
            "prismIntent": { "edit": { "prismId": prism, "version": 1, "restore": true } }
        }),
    )
    .await?;

    let system = fx.stub.system_prompt(0);
    assert!(system.contains("OLDTOKEN"), "chosen v1 sent: {system}");
    assert!(
        !system.contains("HEADTOKEN"),
        "head must not be sent: {system}"
    );
    assert!(
        system.contains(&prism.to_string()),
        "prism id sent: {system}"
    );
    assert!(system.contains("doc"), "tag id sent: {system}");
    assert!(
        system.contains("version: 1"),
        "chosen version named: {system}"
    );
    // The person chose v1, so the answer becomes the next version after the head (v3).
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 4, "{versions:?}");
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some("<h1>EDITEDOLDTOKEN</h1>")
    );
    Ok(())
}

#[tokio::test]
async fn edit_by_another_user_or_tenant_is_404_the_owner_succeeds() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.make_prism("Doc", "<h1>OWNED</h1>").await?;
    let other_chat = fx.chat(&fx.tok_other, false).await?;
    let outsider_chat = fx.chat(&fx.tok_outsider, false).await?;
    let owner_chat = fx.chat(&fx.tok_owner, false).await?;

    for (label, token, chat) in [
        ("another user", &fx.tok_other, other_chat),
        ("another tenant", &fx.tok_outsider, outsider_chat),
    ] {
        let (status, value) = fx
            .post_message(
                token,
                chat,
                json!({
                    "content": "edit it",
                    "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
                }),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{label}: {value}");
    }

    fx.stub.enqueue(&Fx::tag("doc", "<h1>OWNEREDIT</h1>"))?;
    fx.turn(
        owner_chat,
        json!({
            "content": "edit it",
            "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
        }),
    )
    .await?;
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 2, "{versions:?}");
    Ok(())
}

#[tokio::test]
async fn mismatched_tag_edit_still_versions_the_named_prism() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>V1</h1>"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;

    // The answer names a different tag id, but it is the only artifact and the same kind.
    fx.stub.enqueue(&Fx::tag("renamed", "<h1>V2</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "tweak it",
            "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
        }),
    )
    .await?;
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 2, "same Prism versioned: {versions:?}");
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some("<h1>V2</h1>")
    );
    Ok(())
}

#[tokio::test]
async fn studio_edit_between_turns_reaches_the_next_prompt_without_conflict() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>CHATV1</h1>"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;

    // A Studio edit the chat never saw.
    fx.studio_version(prism, "<h1>STUDIOTOKEN</h1>", 1).await?;

    fx.stub.enqueue(&Fx::tag("doc", "<h1>CHATV3</h1>"))?;
    fx.turn(chat, json!({ "content": "ubah judulnya saja" }))
        .await?;

    let system = fx.stub.system_prompt(1);
    assert!(
        system.contains("STUDIOTOKEN"),
        "next prompt starts from saved head: {system}"
    );
    assert!(
        system.contains("version: 2"),
        "head version named: {system}"
    );
    // The version the model was shown is the known one: no conflict, v3 lands.
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 3, "{versions:?}");
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some("<h1>CHATV3</h1>")
    );
    Ok(())
}

#[tokio::test]
async fn an_attached_prism_is_known_at_the_version_it_was_shown() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    for slug in ["first", "second"] {
        fx.stub.enqueue(&Fx::tag(slug, "<h1>ONE</h1>"))?;
        fx.turn(chat, json!({ "content": "make a page" })).await?;
    }
    let reg = fx.registry(chat).await?;
    let prism_of = |slug: &str| -> TestResult<Uuid> {
        let found = reg
            .get("bindings")
            .and_then(Value::as_array)
            .and_then(|all| {
                all.iter()
                    .find(|b| b.get("slug").and_then(Value::as_str) == Some(slug))
            })
            .and_then(|b| b.get("prismId"))
            .cloned()
            .ok_or("binding")?;
        Ok(serde_json::from_value(found)?)
    };
    let first = prism_of("first")?;
    // Both changed in Studio, the attached one earlier, so it is not the latest touched.
    fx.studio_version(first, "<h1>STUDIO-FIRST</h1>", 1).await?;
    fx.studio_version(prism_of("second")?, "<h1>STUDIO-SECOND</h1>", 1)
        .await?;

    fx.stub.enqueue(&Fx::tag("first", "<h1>THREE</h1>"))?;
    fx.turn(
        chat,
        json!({ "content": "ubah judulnya", "prismIds": [first] }),
    )
    .await?;
    let versions = fx.versions(first).await?;
    assert_eq!(
        versions.first().map(|(v, body)| (*v, body.as_str())),
        Some((3, "<h1>THREE</h1>")),
        "{versions:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_head_that_moves_during_the_answer_still_conflicts() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>CHATV1</h1>"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;

    // The second answer takes its time; a Studio edit lands while it is being written.
    fx.stub.set_delay_ms(1_500)?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>LATECHAT</h1>"))?;
    let app = fx.app.clone();
    let token = fx.tok_owner.clone();
    let (status_box, text_box) = tokio::join!(
        async move {
            let res = call(
                &app,
                Method::POST,
                &format!("/v1/chats/{chat}/messages"),
                &token,
                Some(json!({ "content": "change the heading" })),
            )
            .await;
            match res {
                Ok(res) => {
                    let status = res.status();
                    let text = match res.into_body().collect().await {
                        Ok(bytes) => {
                            String::from_utf8(bytes.to_bytes().to_vec()).unwrap_or_default()
                        }
                        Err(err) => err.to_string(),
                    };
                    (status, text)
                }
                Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
            }
        },
        async {
            fx.stub.wait_captured(2).await?;
            fx.studio_version(prism, "<h1>DURINGTOKEN</h1>", 1).await
        }
    );
    let (status, text) = status_box;
    assert_eq!(status, StatusCode::OK, "{text}");
    text_box?;

    let versions = fx.versions(prism).await?;
    assert_eq!(
        versions.len(),
        2,
        "the late answer must not save: {versions:?}"
    );
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some("<h1>DURINGTOKEN</h1>")
    );
    let reg = fx.registry(chat).await?;
    let occurrences = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(occurrences.len(), 2, "the lost answer is recorded: {reg}");
    let conflict = occurrences
        .iter()
        .find(|o| o.get("outcome").and_then(Value::as_str) == Some("conflict"))
        .ok_or("conflict occurrence missing")?;
    assert_eq!(conflict.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(conflict.get("baseVersion").and_then(Value::as_i64), Some(1));
    Ok(())
}

#[tokio::test]
async fn followup_shows_the_most_recent_head_and_lists_others_without_their_source() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let two = format!(
        "{}\n{}",
        Fx::tag("doc", "<h1>DOCBODYTOKEN</h1>"),
        "<rantai-artifact id=\"notes\" kind=\"html\" title=\"Notes\">\
         <h1>NOTESBODYTOKEN</h1></rantai-artifact>"
    );
    fx.stub.enqueue(&two)?;
    fx.turn(chat, json!({ "content": "make two things" }))
        .await?;
    let reg = fx.registry(chat).await?;
    let notes_prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/1/prismId")
            .cloned()
            .ok_or("notes prism")?,
    )?;
    // Studio touches `notes` last, so it is the most recently touched in this chat.
    fx.studio_version(notes_prism, "<h1>NOTESSTUDIOTOKEN</h1>", 1)
        .await?;

    fx.stub.enqueue("plain follow-up answer")?;
    fx.turn(chat, json!({ "content": "ubah judulnya saja" }))
        .await?;

    let system = fx.stub.system_prompt(1);
    assert!(
        system.contains("NOTESSTUDIOTOKEN"),
        "most recent head sent: {system}"
    );
    assert!(
        !system.contains("DOCBODYTOKEN"),
        "other Prism source must not be sent: {system}"
    );
    assert!(
        system.contains("doc") && system.contains("html"),
        "others listed by tag, title and kind: {system}"
    );
    Ok(())
}

#[tokio::test]
async fn long_attached_source_is_whole_or_named_and_too_many_attachments_is_400() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let mut body = String::from("<h1>STARTTOKEN</h1>\n");
    for line in 0..600 {
        body.push_str(&format!(
            "line-{line:04} filling text to make the source long\n"
        ));
    }
    body.push_str("<h1>ENDTOKEN</h1>\n");
    assert!(body.len() >= 15_000, "source is {} chars", body.len());
    let prism = fx.make_prism("Long", &body).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;

    // Five attachments are allowed (the unknown ids simply resolve to nothing).
    fx.stub.enqueue("five ok")?;
    let five: Vec<Uuid> = (0..5).map(|_| Uuid::now_v7()).collect();
    fx.turn(
        chat,
        json!({ "content": "look at these", "prismIds": five }),
    )
    .await?;

    // Six distinct attachments are a 400 naming the limit, never a silent drop.
    let mut six_ids = five.clone();
    six_ids.insert(0, prism);
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({ "content": "too many", "prismIds": six_ids }),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("/prismIds"), "names the field: {text}");
    assert!(text.contains('5'), "names the limit: {text}");

    // The 15,000-character source arrives whole, or with an explicit gap note.
    fx.stub.enqueue("long ok")?;
    fx.turn(
        chat,
        json!({ "content": "summarise it", "prismIds": [prism] }),
    )
    .await?;
    let system = fx.stub.system_prompt(1);
    assert!(system.contains("version: 1"), "version named: {system}");
    let whole = system.contains(&body);
    let gapped = system.contains("omitted");
    assert!(
        whole || gapped,
        "source whole or explicit gap (start={}, end={}): {}",
        system.contains("STARTTOKEN"),
        system.contains("ENDTOKEN"),
        &system[..system.len().min(2_000)]
    );
    if !whole {
        assert!(
            system.contains("STARTTOKEN") && system.contains("ENDTOKEN"),
            "head and tail are sent around the gap"
        );
    }
    Ok(())
}

#[tokio::test]
async fn prisms_off_blocks_auto_save_but_an_explicit_create_intent_saves() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_prisms_pref(false).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;

    fx.stub.enqueue(&Fx::tag("doc", "<h1>OFFTOKEN</h1>"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    let system_off = fx.stub.system_prompt(0);
    assert!(
        system_off.contains("turned Prism canvases off"),
        "off prompt: {system_off}"
    );
    let reg = fx.registry(chat).await?;
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "nothing saved while off without intent: {reg}"
    );

    // An explicit creation intent switches Prisms on for this turn.
    fx.stub.enqueue(&Fx::tag("doc", "<h1>ONTOKEN</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "make a page",
            "prismIntent": { "create": { "kind": "html" } }
        }),
    )
    .await?;
    let system_on = fx.stub.system_prompt(1);
    assert!(
        !system_on.contains("turned Prism canvases off"),
        "intent turns canvases on: {system_on}"
    );
    assert!(system_on.contains("html"), "suggested kind: {system_on}");
    assert!(
        system_on.contains("asked for a Prism"),
        "creation intent stated: {system_on}"
    );
    let reg = fx.registry(chat).await?;
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "explicit intent saves: {reg}"
    );
    Ok(())
}

#[tokio::test]
async fn incognito_follows_the_personal_setting_but_saves_nothing() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // Personal setting off: the incognito prompt follows it.
    fx.set_prisms_pref(false).await?;
    let chat = fx.chat(&fx.tok_owner, true).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>INCOTOKEN</h1>"))?;
    // A normal (non-incognito) chat created directly for the paired control below uses
    // the same helper token path; the incognito turn itself goes through the API chat.
    let (status, text) = fx
        .post_message(&fx.tok_owner, chat, json!({ "content": "make a page" }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");
    let system_off = fx.stub.system_prompt(0);
    assert!(
        system_off.contains("turned Prism canvases off"),
        "incognito follows the off setting: {system_off}"
    );

    // Personal setting on, explicit intent: the contract is in the prompt, but an
    // incognito turn still saves nothing.
    fx.set_prisms_pref(true).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>INCOTOKEN2</h1>"))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "make a page",
                "prismIntent": { "create": { "kind": "html" } }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let system_on = fx.stub.system_prompt(1);
    assert!(
        !system_on.contains("turned Prism canvases off"),
        "incognito follows the on setting: {system_on}"
    );
    let reg = fx.registry(chat).await?;
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "incognito saves nothing: {reg}"
    );

    // The owner in a normal chat with the same intent does save.
    let normal = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>NORMALTOKEN</h1>"))?;
    fx.turn(
        normal,
        json!({
            "content": "make a page",
            "prismIntent": { "create": { "kind": "html" } }
        }),
    )
    .await?;
    let reg = fx.registry(normal).await?;
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "normal chat saves: {reg}"
    );
    Ok(())
}

#[tokio::test]
async fn create_intent_reuses_the_version_model_unless_the_request_names_one() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;

    // Turn 1 writes v1 under an explicitly named model.
    fx.stub.enqueue(&Fx::tag("doc", "<h1>MODELV1</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "make a page",
            "model": "writer-model",
            "prismIntent": { "create": { "kind": "html" } }
        }),
    )
    .await?;
    assert_eq!(fx.stub.model_of(0), "writer-model");
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;

    // The model that wrote the version is recorded on it.
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let recorded: Option<String> =
        sqlx::query_scalar("SELECT model FROM prism_versions WHERE prism_id = $1 AND version = 1")
            .bind(prism)
            .fetch_optional(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(recorded.as_deref(), Some("writer-model"));

    // An edit naming no model reuses the writer's model.
    fx.stub.enqueue(&Fx::tag("doc", "<h1>MODELV2</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "edit it",
            "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
        }),
    )
    .await?;
    assert_eq!(fx.stub.model_of(1), "writer-model", "edit reuses writer");

    // An edit naming a model uses that one.
    fx.stub.enqueue(&Fx::tag("doc", "<h1>MODELV3</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "edit it again",
            "model": "explicit-model",
            "prismIntent": { "edit": { "prismId": prism, "version": 2 } }
        }),
    )
    .await?;
    assert_eq!(fx.stub.model_of(2), "explicit-model", "named model wins");
    Ok(())
}

#[tokio::test]
async fn an_invalid_answer_artifact_is_repaired_once_by_its_own_model() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let deck = |heading: &str| {
        format!(
            "{{\"title\":\"Review\",\"themeId\":\"corporate\",\"aspectRatio\":\"16:9\",\
             \"slides\":[{{\"slideNumber\":1,\"layoutKind\":\"bullets\",\"heading\":\"{heading}\",\
             \"bullets\":[\"One\"],\"speakerNotes\":null}}]}}"
        )
    };
    // First the model writes a deck with an empty heading; its one repair writes a fixed one.
    fx.stub.enqueue(&format!(
        "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{}</rantai-artifact>",
        deck("")
    ))?;
    fx.stub.enqueue(&deck("Fixed"))?;
    fx.turn(
        chat,
        json!({
            "content": "make a deck",
            "prismIntent": { "create": { "kind": "deck" } }
        }),
    )
    .await?;

    // The repair runs after the turn's last frame; poll the registry until it lands.
    let mut repaired = Value::Null;
    for _ in 0..100 {
        let reg = fx.registry(chat).await?;
        let occ = reg
            .get("occurrences")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .cloned()
            .unwrap_or(Value::Null);
        if occ.get("repairStatus").and_then(Value::as_str) == Some("repaired") {
            repaired = occ;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        repaired.get("repairStatus").and_then(Value::as_str),
        Some("repaired"),
        "occurrence after repair: {repaired}"
    );
    assert_eq!(repaired.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        repaired.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );

    // Exactly one repair call was made, carrying the stored source and the diagnostics.
    let repair_calls = fx
        .stub
        .bodies()
        .iter()
        .filter(|body| body.contains("failed its build check"))
        .count();
    assert_eq!(repair_calls, 1, "one repair per occurrence");
    Ok(())
}

#[tokio::test]
async fn a_repair_that_is_still_invalid_stores_nothing_but_is_paid_for() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let broken = "{\"title\":\"\",\"slides\":[]}";
    fx.stub.enqueue(&format!(
        "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{broken}</rantai-artifact>"
    ))?;
    fx.stub.enqueue(broken)?;
    fx.turn(chat, json!({ "content": "make a deck" })).await?;

    let mut occ = Value::Null;
    for _ in 0..100 {
        occ = fx
            .registry(chat)
            .await?
            .pointer("/occurrences/0")
            .cloned()
            .unwrap_or(Value::Null);
        if occ.get("repairStatus").and_then(Value::as_str) == Some("failed") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        occ.get("repairStatus").and_then(Value::as_str),
        Some("failed"),
        "{occ}"
    );
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(1));
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let paid: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM usage_events WHERE purpose = 'prism_repair'",
    )
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(paid, 1, "the repair call used tokens");
    Ok(())
}

#[tokio::test]
async fn editing_an_old_version_requires_restore() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.make_prism("Doc", "<h1>V1</h1>").await?;
    fx.studio_version(prism, "<h1>V2</h1>", 1).await?;
    fx.studio_version(prism, "<h1>V3</h1>", 2).await?;
    fx.studio_version(prism, "<h1>V4</h1>", 3).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;

    // v1 is not the head: without restore the turn is refused before any model call.
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "fix the heading",
                "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    let value: Value = serde_json::from_str(&text)?;
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_edit_not_current"),
        "{value}"
    );
    assert_eq!(
        value
            .pointer("/error/details/headVersion")
            .and_then(Value::as_i64),
        Some(4),
        "{value}"
    );
    assert_eq!(fx.stub.captured_count(), 0, "no model call");
    assert!(fx.chat_messages(chat).await?.is_empty(), "nothing stored");
    let reg = fx.registry(chat).await?;
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let usage: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM usage_events WHERE tenant_id = $1")
                .bind(fx.tenant_a.as_uuid())
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        assert_eq!(usage, 0, "no usage recorded");
    }
    assert_eq!(fx.versions(prism).await?.len(), 4);

    // Restore is allowed: the answer becomes v5 from v1's source.
    fx.stub.enqueue(&Fx::tag("doc", "<h1>RESTORED</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "fix the heading",
            "prismIntent": { "edit": { "prismId": prism, "version": 1, "restore": true } }
        }),
    )
    .await?;
    let system = fx.stub.system_prompt(0);
    assert!(system.contains("<h1>V1</h1>"), "v1 source sent: {system}");
    assert!(
        !system.contains("<h1>V4</h1>"),
        "head source not sent: {system}"
    );
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 5, "{versions:?}");
    assert_eq!(
        versions.first().map(|(v, body)| (*v, body.as_str())),
        Some((5, "<h1>RESTORED</h1>"))
    );

    // Editing the head works without restore.
    fx.stub.enqueue(&Fx::tag("doc", "<h1>HEADFIX</h1>"))?;
    fx.turn(
        chat,
        json!({
            "content": "fix the head",
            "prismIntent": { "edit": { "prismId": prism, "version": 5 } }
        }),
    )
    .await?;
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 6, "{versions:?}");
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some("<h1>HEADFIX</h1>")
    );
    Ok(())
}

fn svg_tag(body: &str) -> String {
    format!("<rantai-artifact id=\"doc\" kind=\"svg\" title=\"Doc\">{body}</rantai-artifact>")
}

fn keep_output_email() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Email {
            rule.output = PiiAction::Allow;
        }
    }
    policy
}

fn blocking_output_secret() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Secret {
            rule.output = PiiAction::Block;
        }
    }
    policy
}

fn enforced_safety() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.safety.categories {
        if rule.category == SafetyCategory::Violence {
            rule.mode = GuardMode::Enforce;
        }
    }
    policy
}

async fn spawn_guard_stub(marker: &'static str) -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Some(body) = read_http_body(&mut stream).await else {
                    return;
                };
                let verdict = if body.contains(marker) {
                    "Safety: Unsafe\nCategories: Violent"
                } else {
                    "Safety: Safe\nCategories: None"
                };
                let frame = sse_text(verdict);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    frame.len(),
                    frame
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });
    Ok(format!("http://{addr}/v1"))
}

#[tokio::test]
async fn a_clean_repair_restores_the_sources_real_email_after_the_guards() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&keep_output_email()).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let email = "budi.santoso@example.co.id";
    fx.stub
        .enqueue(&svg_tag(&format!("<svg><text>{email}</text>")))?;
    fx.stub.enqueue("<svg><text>[EMAIL_1]</text></svg>")?;
    fx.turn(
        chat,
        json!({
            "content": "make an svg",
            "prismIntent": {"create": {"kind": "svg"}}
        }),
    )
    .await?;
    let occ = fx.wait_repair(chat, "repaired").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        occ.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );

    let repair_calls: Vec<String> = fx
        .stub
        .bodies()
        .into_iter()
        .filter(|body| body.contains("failed its build check"))
        .collect();
    assert_eq!(repair_calls.len(), 1, "one repair call");
    let repair_call = repair_calls.first().ok_or("repair call missing")?;
    assert!(repair_call.contains("[EMAIL_1]"), "{repair_call}");
    assert!(
        !repair_call.contains(email),
        "the raw email reached the repair model: {repair_call}"
    );

    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;
    let versions = fx.versions(prism).await?;
    assert_eq!(
        versions.len(),
        2,
        "exactly one repaired version: {versions:?}"
    );
    let repaired = versions
        .iter()
        .find(|(version, _)| *version == 2)
        .ok_or("repaired version missing")?;
    assert!(repaired.1.contains(email), "{repaired:?}");
    assert!(!repaired.1.contains("[EMAIL_1]"), "{repaired:?}");
    Ok(())
}

#[tokio::test]
async fn a_repair_with_a_blocked_secret_two_tags_or_a_wrong_kind_creates_no_version() -> TestResult
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&blocking_output_secret()).await?;
    let secret = "sk-ABCDEFGHIJKLMNOPQRSTUVWX";
    let cases = [
        (
            "blocked-secret",
            format!("<svg><text>{secret}</text></svg>"),
        ),
        (
            "two-tags",
            "<rantai-artifact id=\"a\" kind=\"svg\"><svg/></rantai-artifact>\
             <rantai-artifact id=\"b\" kind=\"svg\"><svg/></rantai-artifact>"
                .to_owned(),
        ),
        (
            "wrong-kind",
            "<rantai-artifact id=\"a\" kind=\"html\"><p>x</p></rantai-artifact>".to_owned(),
        ),
    ];
    for (label, repair_reply) in cases {
        let chat = fx.chat(&fx.tok_owner, false).await?;
        fx.stub.enqueue(&svg_tag("<svg><text>broken</text>"))?;
        fx.stub.enqueue(&repair_reply)?;
        fx.turn(
            chat,
            json!({
                "content": "make an svg",
                "prismIntent": {"create": {"kind": "svg"}}
            }),
        )
        .await?;
        let occ = fx.wait_repair(chat, "failed").await?;
        assert_eq!(
            occ.get("version").and_then(Value::as_i64),
            Some(1),
            "{label}: {occ}"
        );
        let reg = fx.registry(chat).await?;
        let prism: Uuid = serde_json::from_value(
            reg.pointer("/occurrences/0/prismId")
                .cloned()
                .ok_or("occurrence prism")?,
        )?;
        assert_eq!(fx.versions(prism).await?.len(), 1, "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn conflicting_turn_is_recorded_and_save_needs_a_deliberate_overwrite() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>V1</h1>"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/bindings/0/prismId")
            .cloned()
            .ok_or("binding prism")?,
    )?;

    // Both turns start from v1. The gated one loads its context and waits at the model call; the
    // fast one finishes and saves v2 first; then the gated one finishes and conflicts.
    let gate = Arc::new(Barrier::new(2));
    fx.stub
        .enqueue_gated(&Fx::tag("doc", "<h1>SLOW</h1>"), Arc::clone(&gate))?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>FAST</h1>"))?;
    let slow_app = fx.app.clone();
    let slow_token = fx.tok_owner.clone();
    let slow = async {
        let res = call(
            &slow_app,
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            &slow_token,
            Some(json!({ "content": "change it slowly" })),
        )
        .await?;
        let status = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        Ok::<_, Box<dyn std::error::Error>>((status, text))
    };
    let fast = async {
        fx.stub.wait_captured(2).await?;
        fx.turn(chat, json!({ "content": "change it fast" }))
            .await?;
        gate.wait().await;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (slow_result, fast_result) = tokio::join!(slow, fast);
    fast_result?;
    let (status, text) = slow_result?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");

    let messages = fx.chat_messages(chat).await?;
    let slow_message = Fx::assistant_message_id(&messages, "SLOW")?;
    let reg = fx.registry(chat).await?;
    let slow_occ = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|o| o.get("messageId").and_then(Value::as_str) == Some(slow_message.as_str()))
        })
        .cloned()
        .ok_or("conflict occurrence missing")?;
    assert_eq!(
        slow_occ.get("outcome").and_then(Value::as_str),
        Some("conflict"),
        "{slow_occ}"
    );
    assert_eq!(
        slow_occ.get("baseVersion").and_then(Value::as_i64),
        Some(1),
        "{slow_occ}"
    );
    assert_eq!(
        slow_occ.get("version").and_then(Value::as_i64),
        Some(2),
        "the version it lost to"
    );
    assert_eq!(fx.versions(prism).await?.len(), 2);

    // The web's normal save is refused: the recorded conflict is not forgotten.
    let (status, value) = fx.save_artifact(chat, &slow_message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_conflict"),
        "{value}"
    );
    assert_eq!(
        value
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(2),
        "{value}"
    );
    assert_eq!(fx.versions(prism).await?.len(), 2, "head stays v2");

    // Overwriting a version that is not the current head is refused.
    let (status, value) = fx
        .save_artifact(
            chat,
            &slow_message,
            0,
            json!({ "replaceNewer": true, "expectedVersion": 1 }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_conflict")
    );
    assert_eq!(fx.versions(prism).await?.len(), 2);

    // Deliberately overwriting the current head succeeds and turns the row saved.
    let (status, value) = fx
        .save_artifact(
            chat,
            &slow_message,
            0,
            json!({ "replaceNewer": true, "expectedVersion": 2 }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(3));
    let reg = fx.registry(chat).await?;
    let saved = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|o| o.get("messageId").and_then(Value::as_str) == Some(slow_message.as_str()))
        })
        .cloned()
        .ok_or("overwritten occurrence missing")?;
    assert_eq!(saved.get("outcome").and_then(Value::as_str), Some("saved"));
    assert_eq!(saved.get("version").and_then(Value::as_i64), Some(3));
    let versions = fx.versions(prism).await?;
    assert_eq!(versions.len(), 3);
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some("<h1>SLOW</h1>")
    );

    // Positive control: a single turn saves normally and its web save replays.
    let single = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>ONCE</h1>"))?;
    fx.turn(single, json!({ "content": "make one" })).await?;
    let once_msg = Fx::assistant_message_id(&fx.chat_messages(single).await?, "ONCE")?;
    let (status, value) = fx.save_artifact(single, &once_msg, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(1));
    let reg = fx.registry(single).await?;
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn synth_closed_draft_is_not_saved_and_save_refuses_it() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let full = deck("Fixed");
    let step1 = sse_deltas(
        &[
            json!({"content": "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{\"title\":\"Review\",\"slides\":["}),
            json!({"tool_calls": [{
                "index": 0, "id": "c1", "type": "function",
                "function": {"name": "kb_search", "arguments": "{\"query\":\"x\"}"}
            }]}),
        ],
        None,
    );
    fx.stub.enqueue_raw(&step1)?;
    fx.stub.enqueue(&format!(
        "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{full}</rantai-artifact>"
    ))?;
    fx.turn(
        chat,
        json!({
            "content": "make a deck",
            "prismIntent": { "create": { "kind": "deck" } }
        }),
    )
    .await?;

    let messages = fx.chat_messages(chat).await?;
    let last = messages.last().ok_or("assistant message missing")?;
    let message_id = last
        .get("id")
        .and_then(Value::as_str)
        .ok_or("assistant id")?
        .to_owned();
    assert_eq!(
        last.get("prismDraftOrdinals").cloned(),
        Some(json!([0])),
        "{last}"
    );

    let reg = fx.registry(chat).await?;
    let occurrences = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(occurrences.len(), 1, "only the real artifact saves: {reg}");
    let occ = occurrences.first().ok_or("occurrence missing")?;
    assert_eq!(occ.get("ordinal").and_then(Value::as_i64), Some(1));
    assert_eq!(occ.get("outcome").and_then(Value::as_str), Some("saved"));
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(1));
    let binding = reg
        .get("bindings")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or("binding missing")?;
    assert_eq!(
        binding.get("bindingKey").and_then(Value::as_str),
        Some("deck")
    );
    assert!(
        !binding
            .get("bindingKey")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains(&message_id),
        "normal binding, not duplicate-scoped: {binding}"
    );
    let prism_id: Uuid =
        serde_json::from_value(binding.get("prismId").cloned().ok_or("prism id")?)?;
    let versions = fx.versions(prism_id).await?;
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert_eq!(
        versions.first().map(|(_, body)| body.as_str()),
        Some(full.as_str())
    );
    assert!(
        !fx.stub
            .bodies()
            .iter()
            .any(|body| body.contains("failed its build check")),
        "no repair call for a draft"
    );

    let (status, value) = fx.save_artifact(chat, &message_id, 0, json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_draft_not_saved"),
        "{value}"
    );
    let (status, value) = fx.save_artifact(chat, &message_id, 1, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(1));
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        1,
        "replay writes nothing"
    );

    // Positive control: a single-step answer with one artifact saves as today.
    let single = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&format!(
        "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{full}</rantai-artifact>"
    ))?;
    fx.turn(single, json!({ "content": "make a deck" })).await?;
    let reg = fx.registry(single).await?;
    let occ = reg
        .pointer("/occurrences/0")
        .cloned()
        .ok_or("single occurrence")?;
    assert_eq!(occ.get("ordinal").and_then(Value::as_i64), Some(0));
    assert_eq!(occ.get("outcome").and_then(Value::as_str), Some("saved"));
    Ok(())
}

#[tokio::test]
async fn truncated_answer_saves_nothing_and_web_save_needs_keep_incomplete() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let broken = format!(
        "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{}</rantai-artifact>\n<rantai-artifact id=\"cut\" kind=\"html\" title=\"Cut\"><p>half",
        deck("")
    );
    fx.stub
        .enqueue_raw(&sse_deltas(&[json!({ "content": broken })], Some("length")))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "make a deck",
                "prismIntent": { "create": { "kind": "deck" } }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    let messages = fx.chat_messages(chat).await?;
    let last = messages.last().ok_or("assistant message missing")?;
    let message_id = last
        .get("id")
        .and_then(Value::as_str)
        .ok_or("assistant id")?
        .to_owned();
    assert_eq!(
        last.get("finishOutcome").and_then(Value::as_str),
        Some("truncated"),
        "{last}"
    );
    let content = last
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        content.contains("<p>half"),
        "partial text replayed: {content}"
    );
    assert!(
        fx.registry(chat)
            .await?
            .get("occurrences")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "nothing saved"
    );
    assert_eq!(fx.stub.bodies().len(), 1, "no repair call");

    let (status, value) = fx.save_artifact(chat, &message_id, 0, json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_answer_truncated"),
        "{value}"
    );
    assert!(
        fx.registry(chat)
            .await?
            .get("occurrences")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "refused save stores nothing"
    );

    let (status, value) = fx
        .save_artifact(chat, &message_id, 0, json!({ "keepIncomplete": true }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(1));
    let (status, value) = fx
        .save_artifact(chat, &message_id, 0, json!({ "keepIncomplete": true }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(1));
    let reg = fx.registry(chat).await?;
    let occ = reg
        .pointer("/occurrences/0")
        .cloned()
        .ok_or("occurrence missing")?;
    assert_eq!(occ.get("outcome").and_then(Value::as_str), Some("saved"));
    assert_ne!(
        occ.get("repairStatus").and_then(Value::as_str),
        Some("repairing"),
        "{occ}"
    );
    assert_eq!(fx.stub.bodies().len(), 1, "no automatic repair queued");

    // Positive control: the same shape ending normally saves the closed artifact.
    let normal = fx.chat(&fx.tok_owner, false).await?;
    let complete = format!(
        "<rantai-artifact id=\"deck\" kind=\"deck\" title=\"Deck\">{}</rantai-artifact>\n<rantai-artifact id=\"cut\" kind=\"html\" title=\"Cut\"><p>half",
        deck("Fixed")
    );
    fx.stub.enqueue(&complete)?;
    fx.turn(normal, json!({ "content": "make a deck" })).await?;
    let reg = fx.registry(normal).await?;
    let occ = reg
        .pointer("/occurrences/0")
        .cloned()
        .ok_or("normal occurrence missing")?;
    assert_eq!(occ.get("ordinal").and_then(Value::as_i64), Some(0));
    assert_eq!(occ.get("outcome").and_then(Value::as_str), Some("saved"));
    Ok(())
}

#[tokio::test]
async fn recorded_conflict_uses_prism_head_when_binding_lags() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("doc", "<h1>V1</h1>"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    let message = Fx::assistant_message_id(&fx.chat_messages(chat).await?, "V1")?;
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/bindings/0/prismId")
            .cloned()
            .ok_or("binding prism")?,
    )?;
    fx.studio_version(prism, "<h1>V2</h1>", 1).await?;
    // A recorded conflict whose binding lags behind the Prism head the save must check.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE chat_prism_occurrences SET outcome = 'conflict', version = 2, base_version = 1 \
             WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = 0",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(&message)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    fx.studio_version(prism, "<h1>V3</h1>", 2).await?;

    let (status, value) = fx.save_artifact(chat, &message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_conflict")
    );
    assert_eq!(
        value
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(3),
        "Prism head, not the lagging binding: {value}"
    );
    let (status, value) = fx
        .save_artifact(
            chat,
            &message,
            0,
            json!({ "replaceNewer": true, "expectedVersion": 2 }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    let (status, value) = fx
        .save_artifact(
            chat,
            &message,
            0,
            json!({ "replaceNewer": true, "expectedVersion": 3 }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(4));
    Ok(())
}

#[tokio::test]
async fn a_repair_refused_by_the_safety_model_creates_no_version() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&enforced_safety()).await?;
    let guard = spawn_guard_stub("UNSAFE_REPAIR").await?;
    fx.state.guard_platform = Some(Arc::new(GuardPlatformConfig {
        base_url: guard,
        model: "stub-guard".to_owned(),
        api_key: String::new(),
        timeout: Duration::from_secs(5),
    }));
    fx.state.safety_model_configured = true;
    fx.rebuild();
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&svg_tag("<svg><text>broken</text>"))?;
    fx.stub.enqueue("<svg><text>UNSAFE_REPAIR</text></svg>")?;
    fx.turn(
        chat,
        json!({
            "content": "make an svg",
            "prismIntent": {"create": {"kind": "svg"}}
        }),
    )
    .await?;
    let occ = fx.wait_repair(chat, "failed").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(1));
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;
    assert_eq!(fx.versions(prism).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_unchecked_repair_leaves_the_version_and_occurrence_unchanged() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.state.sandbox = Arc::new(agents_sandbox::DockerSandboxExecutor::new(
        agents_sandbox::SandboxRuntimeConfig {
            mode: agents_sandbox::SandboxBackendMode::Docker,
            docker_bin: "/nonexistent/r1a-docker".to_owned(),
            ..Default::default()
        },
    ));
    fx.rebuild();
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(
        "<rantai-artifact id=\"doc\" kind=\"react\" title=\"App\">\
         export function helper() { return null; }</rantai-artifact>",
    )?;
    fx.stub
        .enqueue("export default function App() { return <div>Fixed</div>; }")?;
    fx.turn(
        chat,
        json!({
            "content": "make an app",
            "prismIntent": {"create": {"kind": "react"}}
        }),
    )
    .await?;
    let occ = fx.wait_repair(chat, "failed").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(1));
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;
    assert_eq!(fx.versions(prism).await?.len(), 1);
    Ok(())
}
