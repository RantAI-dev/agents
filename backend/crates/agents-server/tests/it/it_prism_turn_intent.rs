//! Creation intent, edit target, and permission for a chat turn (B2b): an explicit
//! `prismIntent` picks the Prism and version the prompt is built from, follow-ups start
//! from the saved head, long sources are never silently clipped, and the save that
//! follows honors the version the model was shown.
use crate::common::*;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_mcp::jcs::sha256_hex;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use uuid::Uuid;

fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}});
    format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

/// Answers every model call with the next queued reply and keeps each request body, so a
/// test can read the system prompt and the model the turn actually sent.
struct Stub {
    base_url: String,
    replies: Arc<Mutex<VecDeque<String>>>,
    captured: Arc<Mutex<Vec<String>>>,
    delay_ms: Arc<Mutex<u64>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let replies: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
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
                        .unwrap_or_else(|| "stub answer".to_owned());
                    if let Ok(mut seen) = c.lock() {
                        seen.push(body);
                    }
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let frame = sse_text(&reply);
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
        queue.push_back(reply.to_owned());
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
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            llm_base_url: Some(Arc::from(stub.base_url.as_str())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        });
        Ok(Some(Self {
            pool,
            app,
            tenant_a,
            owner,
            tok_owner,
            tok_other,
            tok_outsider,
            stub,
        }))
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
            "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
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
    assert_eq!(
        reg.get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "only the first answer saved: {reg}"
    );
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
