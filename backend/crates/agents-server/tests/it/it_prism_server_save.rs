//! Server-side Prism save of an answer's artifacts (B2a): one locked save per
//! `(tenant, chat, message, ordinal)`, saved when the answer becomes final, repaired through
//! `POST /v1/chats/{id}/prisms/save`, with design-system and script-language pinning.
use crate::common::*;

mod identity;
mod motion;
mod r3b_fixes;
mod r4b_fixes;

use std::error::Error;
use std::sync::Arc;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_mcp::jcs::sha256_hex;
use agents_server::routes_prisms_billing::dto::{
    ChatPrismRegistryDto, PrismDetailDto, PrismDto, SaveChatPrismResponse,
};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

struct Fx {
    migrator: DbPool,
    pool: DbPool,
    app: Router,
    tenant_a: TenantId,
    owner: UserId,
    tok_owner: String,
    tok_other: String,
    tok_outsider: String,
}

fn request(
    method: Method,
    uri: impl AsRef<str>,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<Request<Body>, Box<dyn Error>> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri.as_ref())
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let bytes = body
        .map(|v| serde_json::to_vec(&v))
        .transpose()?
        .unwrap_or_default();
    Ok(builder.body(Body::from(bytes))?)
}

async fn text_of(response: Response) -> Result<String, Box<dyn Error>> {
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

impl Fx {
    async fn new() -> Result<Option<Self>, Box<dyn Error>> {
        if !enter_motion_enabled_test().await? {
            return Ok(None);
        }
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
            .bind(format!("prism-save-a-{}", tenant_a.as_uuid().simple()))
            .bind(tenant_b.as_uuid())
            .bind(format!("prism-save-b-{}", tenant_b.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        for (uid, name) in [(owner, "Owner"), (other, "Other"), (outsider, "Outsider")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(uid.as_uuid())
                .bind(format!(
                    "{}-{name}@prism-save.local",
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
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            ..AppState::default()
        });
        Ok(Some(Self {
            migrator,
            pool,
            app,
            tenant_a,
            owner,
            tok_owner,
            tok_other,
            tok_outsider,
        }))
    }

    async fn send(&self, req: Request<Body>) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let res = self.app.clone().oneshot(req).await?;
        let status = res.status();
        let text = text_of(res).await?;
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((status, value))
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(request(method, uri, Some(token), body)?).await
    }

    async fn call_with_key(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
        idempotency_key: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut req = request(method, uri, Some(token), body)?;
        req.headers_mut().insert(
            header::HeaderName::from_static("idempotency-key"),
            header::HeaderValue::from_str(idempotency_key)?,
        );
        self.send(req).await
    }

    async fn chat(&self, incognito: bool) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title, is_incognito, expires_at) \
             VALUES ($1, $2, $3, 'save', $4, CASE WHEN $4 THEN now() + interval '1 day' END)",
        )
        .bind(id)
        .bind(self.tenant_a.as_uuid())
        .bind(self.owner.as_uuid())
        .bind(incognito)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one argument per stored message column the cases vary"
    )]
    async fn message(
        &self,
        chat: Uuid,
        content: &str,
        status: &str,
        stopped: Option<&str>,
        finish: Option<&str>,
    ) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1",
        )
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, stopped, finish_outcome) \
             VALUES ($1, $2, $3, $4, 'assistant', $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(self.tenant_a.as_uuid())
        .bind(chat)
        .bind(seq)
        .bind(sqlx::types::Json(content.to_owned()))
        .bind(status)
        .bind(stopped)
        .bind(finish)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn save(
        &self,
        token: &str,
        chat: Uuid,
        message: Uuid,
        ordinal: i32,
        extra: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut body = json!({ "messageId": message, "ordinal": ordinal });
        if let Value::Object(map) = extra {
            body.as_object_mut().map(|o| o.extend(map)).unwrap_or(());
        }
        self.call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            token,
            Some(body),
        )
        .await
    }

    async fn registry(&self, chat: Uuid) -> Result<ChatPrismRegistryDto, Box<dyn Error>> {
        let (status, _) = self
            .call(
                Method::GET,
                &format!("/v1/chats/{chat}/prisms"),
                &self.tok_owner,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let res = self
            .app
            .clone()
            .oneshot(request(
                Method::GET,
                format!("/v1/chats/{chat}/prisms"),
                Some(&self.tok_owner),
                None,
            )?)
            .await?;
        Ok(serde_json::from_str(&text_of(res).await?)?)
    }

    async fn prism(&self, prism_id: Uuid) -> Result<PrismDetailDto, Box<dyn Error>> {
        let res = self
            .app
            .clone()
            .oneshot(request(
                Method::GET,
                format!("/v1/prisms/{prism_id}"),
                Some(&self.tok_owner),
                None,
            )?)
            .await?;
        assert_eq!(res.status(), StatusCode::OK);
        Ok(serde_json::from_str(&text_of(res).await?)?)
    }

    async fn make_prism(&self, title: &str) -> Result<PrismDto, Box<dyn Error>> {
        let body = format!("<h1>{title}</h1>");
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                &self.tok_owner,
                Some(json!({
                    "kind": "html", "title": title, "entryFile": "index.html",
                    "bodyContent": body,
                    "files": [{ "path": "index.html", "contentType": "text/html",
                                 "sizeBytes": body.len(), "sha256Hex": sha256_hex(&body) }]
                })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one argument per stored legacy occurrence column"
    )]
    async fn legacy_occurrence(
        &self,
        chat: Uuid,
        prism: Uuid,
        message_id: &str,
        ordinal: i32,
        slug: &str,
        version: i32,
        sha: &str,
    ) -> Result<(), Box<dyn Error>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (tenant_id, chat_id, message_id, ordinal) DO NOTHING",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(chat)
        .bind(message_id)
        .bind(ordinal)
        .bind(slug)
        .bind(prism)
        .bind(version)
        .bind(sha)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn legacy_binding(
        &self,
        chat: Uuid,
        prism: Uuid,
        slug: &str,
        kind: &str,
        version: i32,
        sha: &str,
    ) -> Result<(), Box<dyn Error>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO chat_prism_bindings \
               (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
             ON CONFLICT (tenant_id, chat_id, slug) DO UPDATE SET \
               prism_id = EXCLUDED.prism_id, kind = EXCLUDED.kind, \
               latest_version = CASE WHEN chat_prism_bindings.prism_id <> EXCLUDED.prism_id \
                 THEN EXCLUDED.latest_version \
                 WHEN EXCLUDED.latest_version >= chat_prism_bindings.latest_version \
                 THEN EXCLUDED.latest_version ELSE chat_prism_bindings.latest_version END, \
               latest_sha256 = CASE WHEN chat_prism_bindings.prism_id <> EXCLUDED.prism_id \
                 THEN EXCLUDED.latest_sha256 \
                 WHEN EXCLUDED.latest_version >= chat_prism_bindings.latest_version \
                 THEN EXCLUDED.latest_sha256 ELSE chat_prism_bindings.latest_sha256 END, \
               updated_at = now()",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(chat)
        .bind(slug)
        .bind(prism)
        .bind(kind)
        .bind(version)
        .bind(sha)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn count(&self, sql: &str, prism: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        let n: i64 = sqlx::query_scalar(sql)
            .bind(prism)
            .fetch_one(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(n)
    }
}

fn tag(id: &str, kind: &str, title: &str, body: &str) -> String {
    format!(
        "<rantai-artifact id=\"{id}\" kind=\"{kind}\" title=\"{title}\">{body}</rantai-artifact>"
    )
}

#[tokio::test]
async fn concurrent_saves_give_one_prism_one_version_one_occurrence() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let content = tag("page", "html", "Page", "<h1>Hi</h1>");
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;

    // Eight saves of the same occurrence fired together.
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let app = fx.app.clone();
        let token = fx.tok_owner.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let res = app
                .oneshot(
                    request(
                        Method::POST,
                        format!("/v1/chats/{chat}/prisms/save"),
                        Some(&token),
                        Some(json!({ "messageId": message, "ordinal": 0 })),
                    )
                    .unwrap_or_else(|_| {
                        Request::builder()
                            .method(Method::POST)
                            .uri("/v1/chats/x/prisms/save")
                            .body(Body::empty())
                            .unwrap_or_else(|_| Request::new(Body::empty()))
                    }),
                )
                .await;
            match res {
                Ok(res) => {
                    let status = res.status();
                    let text = text_of(res).await.unwrap_or_default();
                    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    (status, value)
                }
                Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Value::Null),
            }
        }));
    }
    let mut prism_ids = Vec::new();
    for handle in handles {
        let (status, value) = handle.await?;
        assert_eq!(status, StatusCode::OK, "concurrent save failed: {value}");
        prism_ids.push(
            value
                .get("prismId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        );
        assert_eq!(value.get("latestVersion").and_then(Value::as_i64), Some(1));
    }
    assert!(
        prism_ids.iter().all(|id| Some(id) == prism_ids.first()),
        "{prism_ids:?}"
    );
    let prism_id: Uuid = prism_ids.first().ok_or("no prism")?.parse()?;
    assert_eq!(
        fx.count(
            "SELECT count(*) FROM prism_versions WHERE prism_id = $1",
            prism_id,
        )
        .await?,
        1
    );
    assert_eq!(
        fx.count(
            "SELECT count(*) FROM chat_prism_occurrences WHERE prism_id = $1",
            prism_id,
        )
        .await?,
        1
    );
    let reg = fx.registry(chat).await?;
    assert_eq!(reg.bindings.len(), 1);
    assert_eq!(reg.occurrences.len(), 1);
    assert_eq!(
        reg.bindings.first().map(|b| b.status.as_str()),
        Some("saved")
    );
    assert_eq!(
        reg.bindings.first().map(|b| b.binding_key.as_str()),
        Some("page")
    );
    Ok(())
}

#[tokio::test]
async fn a_b_a_versions_and_an_equal_body_skips_a_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let mut prism_id = Uuid::nil();
    for (body, want_version) in [("<h1>A</h1>", 1_i64), ("<h1>B</h1>", 2), ("<h1>A</h1>", 3)] {
        let content = tag("doc", "html", "Doc", body);
        let message = fx
            .message(chat, &content, "active", None, Some("completed"))
            .await?;
        let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
        prism_id = saved.prism_id;
        assert_eq!(
            saved.latest_version,
            i32::try_from(want_version).unwrap_or_default()
        );
        assert_eq!(saved.occurrence.version, saved.latest_version);
    }
    let detail = fx.prism(prism_id).await?;
    let v3 = detail
        .versions
        .iter()
        .find(|v| v.version == 3)
        .ok_or("v3 missing")?;
    assert_eq!(v3.body_content, "<h1>A</h1>");

    // The same body as the head again: no new version, the occurrence points at the head.
    let content = tag("doc", "html", "Doc", "<h1>A</h1>");
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(saved.latest_version, 3);
    assert_eq!(saved.occurrence.version, 3);
    Ok(())
}

#[tokio::test]
async fn kind_switch_moves_the_binding_to_a_new_prism() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let first = fx
        .message(
            chat,
            &tag("thing", "html", "Thing", "<p>h</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (_, value) = fx.save(&fx.tok_owner, chat, first, 0, json!({})).await?;
    let first_saved: SaveChatPrismResponse = serde_json::from_value(value)?;

    let second = fx
        .message(
            chat,
            &tag("thing", "markdown", "Thing", "# md"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, second, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let second_saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_ne!(second_saved.prism_id, first_saved.prism_id);
    assert_eq!(second_saved.latest_version, 1);
    let reg = fx.registry(chat).await?;
    let binding = reg
        .bindings
        .iter()
        .find(|b| b.slug == "thing")
        .ok_or("binding")?;
    assert_eq!(binding.prism_id, second_saved.prism_id);
    assert_eq!(binding.latest_version, 1);
    assert_eq!(binding.kind, "markdown");
    Ok(())
}

#[tokio::test]
async fn two_artifacts_with_one_id_in_an_answer_get_separate_prisms() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let content = format!(
        "{}\n{}",
        tag("dup", "html", "One", "<p>1</p>"),
        tag("dup", "html", "Two", "<p>2</p>")
    );
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let mut ids = Vec::new();
    for ordinal in [0, 1] {
        let (status, value) = fx
            .save(&fx.tok_owner, chat, message, ordinal, json!({}))
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
        if ordinal == 1 {
            assert_ne!(saved.binding_key, "dup");
            assert!(
                saved.binding_key.starts_with("dup-") && saved.binding_key.len() <= 64,
                "second binding key must be a bounded scoped slug: {}",
                saved.binding_key
            );
            assert_eq!(
                agents_sandbox::artifact_tags::slugify(&saved.binding_key),
                saved.binding_key,
                "scoped binding key must round-trip through slugify"
            );
        }
        ids.push(saved.prism_id);
    }
    assert_ne!(
        ids.first(),
        ids.get(1),
        "the second duplex must never version the first Prism"
    );
    Ok(())
}

#[tokio::test]
async fn conflict_then_replace_newer() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let first = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>1</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (_, value) = fx.save(&fx.tok_owner, chat, first, 0, json!({})).await?;
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;

    // Someone saves v2 elsewhere; this chat still knows v1.
    let (status, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", saved.prism_id),
            &fx.tok_owner,
            Some(json!({ "bodyContent": "<p>elsewhere</p>", "expectedBaseVersion": 1 })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    let reg = fx.registry(chat).await?;
    assert_eq!(
        reg.bindings.first().map(|b| b.status.as_str()),
        Some("conflict")
    );

    let second = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>mine</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, second, 0, json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value
            .pointer("/error/details/prismId")
            .and_then(Value::as_str),
        Some(saved.prism_id.to_string().as_str())
    );
    assert_eq!(
        value
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(2)
    );
    // Nothing was written for the conflicted save.
    let reg = fx.registry(chat).await?;
    assert_eq!(reg.occurrences.len(), 1);

    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            second,
            0,
            json!({ "replaceNewer": true }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let replaced: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(replaced.latest_version, 3);
    let detail = fx.prism(saved.prism_id).await?;
    let v3 = detail
        .versions
        .iter()
        .find(|v| v.version == 3)
        .ok_or("v3")?;
    assert_eq!(v3.body_content, "<p>mine</p>");
    Ok(())
}

#[tokio::test]
async fn ineligible_answers_save_nothing_next_to_a_normal_one() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let content = tag("page", "html", "Page", "<p>x</p>");
    for (label, status, stopped, finish) in [
        ("retracted", "retracted", None, None),
        ("stopped", "active", Some("checked"), None),
        ("failed", "active", None, Some("failed")),
    ] {
        let chat = fx.chat(false).await?;
        let bad = fx.message(chat, &content, status, stopped, finish).await?;
        let (bad_status, _) = fx.save(&fx.tok_owner, chat, bad, 0, json!({})).await?;
        assert_eq!(bad_status, StatusCode::NOT_FOUND, "{label}");
        let reg = fx.registry(chat).await?;
        assert!(reg.occurrences.is_empty(), "{label} saved something");
        // The normal answer beside it saves.
        let good = fx
            .message(chat, &content, "active", None, Some("completed"))
            .await?;
        let (good_status, value) = fx.save(&fx.tok_owner, chat, good, 0, json!({})).await?;
        assert_eq!(good_status, StatusCode::OK, "{label}: {value}");
    }
    // Incognito saves nothing; the same answer in a normal chat saves.
    let incognito = fx.chat(true).await?;
    let msg = fx
        .message(incognito, &content, "active", None, Some("completed"))
        .await?;
    let (status, _) = fx.save(&fx.tok_owner, incognito, msg, 0, json!({})).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let reg = fx.registry(incognito).await?;
    assert!(reg.occurrences.is_empty() && reg.bindings.is_empty());
    Ok(())
}

#[tokio::test]
async fn another_tenant_and_another_user_get_404_the_owner_gets_200() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let message = fx
        .message(
            chat,
            &tag("page", "html", "Page", "<p>x</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, _) = fx
        .save(&fx.tok_outsider, chat, message, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "other tenant");
    let (status, _) = fx.save(&fx.tok_other, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "another user, same tenant");
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "owner: {value}");
    Ok(())
}

#[tokio::test]
async fn fence_body_must_occur_in_the_stored_message() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let message = fx
        .message(
            chat,
            "Here is code:\n\nprint('hello')\n",
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let fence = json!({
        "fence": { "kind": "code", "language": "python", "title": "Script", "body": "print('hello')" }
    });
    let (status, value) = fx
        .save(&fx.tok_owner, chat, message, 0, fence.clone())
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    let detail = fx.prism(saved.prism_id).await?;
    assert_eq!(
        detail.versions.first().and_then(|v| v.language.as_deref()),
        Some("python")
    );
    assert_eq!(
        detail
            .versions
            .first()
            .and_then(|v| v.entry_file.as_deref()),
        Some("main.py")
    );

    let wrong = json!({
        "fence": { "kind": "code", "title": "Nope", "body": "print('not in the answer')" }
    });
    let (status, _) = fx.save(&fx.tok_owner, chat, message, 1, wrong).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn javascript_stays_javascript_after_an_edit() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let body = "<rantai-artifact id=\"s\" kind=\"code\" language=\"javascript\" title=\"S\">console.log(1)</rantai-artifact>";
    let message = fx
        .message(chat, body, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    let detail = fx.prism(saved.prism_id).await?;
    assert_eq!(
        detail.versions.first().and_then(|v| v.language.as_deref()),
        Some("javascript")
    );
    assert_eq!(
        detail
            .versions
            .first()
            .and_then(|v| v.entry_file.as_deref()),
        Some("main.js")
    );

    // A text-only edit naming neither entry nor language inherits both.
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", saved.prism_id),
            &fx.tok_owner,
            Some(json!({ "bodyContent": "console.log(2)", "expectedBaseVersion": 1 })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let detail = fx.prism(saved.prism_id).await?;
    let v2 = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2")?;
    assert_eq!(v2.language.as_deref(), Some("javascript"));
    assert_eq!(v2.entry_file.as_deref(), Some("main.js"));

    // Duplicate carries them onto the copy.
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/duplicate", saved.prism_id),
            &fx.tok_owner,
            Some(json!({})),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let copied: PrismDto = serde_json::from_value(value)?;
    let dup = fx.prism(copied.id).await?;
    assert_eq!(
        dup.versions.first().and_then(|v| v.language.as_deref()),
        Some("javascript")
    );
    assert_eq!(
        dup.versions.first().and_then(|v| v.entry_file.as_deref()),
        Some("main.js")
    );
    Ok(())
}

#[tokio::test]
async fn design_snapshot_survives_a_text_only_edit_after_the_system_changed() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let ds_id = Uuid::now_v7();
    let tokens_v1 = json!({ "color": { "primary": "#b45309", "background": "#fefcf8" } });
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md) \
             VALUES ($1, $2, 'DS', $3, '- calm')",
        )
        .bind(ds_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(tokens_v1)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let body = "<h1>One</h1>";
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "html", "title": "Doc", "entryFile": "index.html",
                "designSystemId": ds_id, "bodyContent": body,
                "files": [{ "path": "index.html", "contentType": "text/html",
                             "sizeBytes": body.len(), "sha256Hex": sha256_hex(body) }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let created: PrismDto = serde_json::from_value(value)?;

    // The design system changes after v1 pinned its snapshot.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query("UPDATE design_systems SET tokens_json = $2 WHERE id = $1")
            .bind(ds_id)
            .bind(json!({ "color": { "primary": "#16a34a", "background": "#ecfdf5" } }))
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }

    // A text-only edit naming no design system keeps v1's snapshot on v2.
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", created.id),
            &fx.tok_owner,
            Some(json!({ "bodyContent": "<h1>Two</h1>", "expectedBaseVersion": 1 })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let render = fx
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/versions/2/render", created.id),
            Some(&fx.tok_owner),
            None,
        )?)
        .await?;
    assert_eq!(render.status(), StatusCode::OK);
    let html = text_of(render).await?;
    assert!(
        html.contains("--ds-accent:#b45309"),
        "v2 kept the old snapshot: {html}"
    );
    assert!(!html.contains("#16a34a"), "v2 took today's tokens: {html}");
    Ok(())
}

#[tokio::test]
async fn an_answer_nobody_watches_is_saved_when_it_finishes() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/chats",
            &fx.tok_owner,
            Some(json!({ "title": "unwatched" })),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let chat: Uuid = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or("chat id")?
        .parse()?;

    // Nobody calls the save endpoint: the turn itself must save the artifact it finishes with.
    // (The local echo answers with the question's tag, as a model repeating it would.)
    let question = format!(
        "make this {}",
        tag("watched", "html", "Watched", "<h1>Saved</h1>")
    );
    let res = fx
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/chats/{chat}/messages"),
            Some(&fx.tok_owner),
            Some(json!({ "content": question })),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let sse = text_of(res).await?;
    assert!(sse.contains("event: done"), "the turn must finish: {sse}");

    let reg = fx.registry(chat).await?;
    assert_eq!(
        reg.occurrences.len(),
        1,
        "saved without any client save call"
    );
    assert_eq!(
        reg.occurrences.first().map(|o| o.status.as_str()),
        Some("saved")
    );
    let only_occurrence = reg.occurrences.first().ok_or("occurrence")?;
    let detail = fx.prism(only_occurrence.prism_id).await?;
    assert_eq!(detail.versions.len(), 1);
    assert!(
        detail
            .versions
            .first()
            .is_some_and(|v| v.body_content.contains("Saved"))
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_legacy_and_canonical_saves_give_one_consistent_binding_and_occurrence()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let content = tag("doc", "html", "Doc", "<h1>Legacy or canonical</h1>");
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let legacy_prism = fx.make_prism("Legacy").await?;
    let sha = sha256_hex("<h1>Legacy or canonical</h1>");
    let legacy_id = format!("a-{}", Uuid::now_v7());
    // Both writes of the one answer start together: the old browser's occurrence row and the
    // canonical server save. Either may land first.
    let (legacy_res, save_res) = tokio::join!(
        fx.legacy_occurrence(chat, legacy_prism.id, &legacy_id, 0, "doc", 1, &sha,),
        fx.save(&fx.tok_owner, chat, message, 0, json!({})),
    );
    legacy_res?;
    let (status, value) = save_res?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    let reg = fx.registry(chat).await?;
    let canonical = reg
        .occurrences
        .iter()
        .find(|o| o.message_id == message.to_string())
        .ok_or("canonical occurrence missing")?;
    assert_eq!(canonical.prism_id, saved.prism_id);
    assert_eq!(canonical.version, saved.latest_version);
    let binding = reg
        .bindings
        .iter()
        .find(|b| b.binding_key == saved.binding_key)
        .ok_or("binding missing")?;
    assert_eq!(
        (binding.prism_id, binding.latest_version),
        (canonical.prism_id, canonical.version),
        "the binding and canonical occurrence must name the same version"
    );
    Ok(())
}

#[tokio::test]
async fn identical_source_in_two_prism_kinds_does_not_cross_match() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let body = "<svg><rect width=\"4\" height=\"4\"/></svg>";
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "html", "title": "Not SVG", "entryFile": "index.html",
                "bodyContent": body,
                "files": [{ "path": "index.html", "contentType": "text/html",
                             "sizeBytes": body.len(), "sha256Hex": sha256_hex(body) }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let html: PrismDto = serde_json::from_value(value)?;
    fx.legacy_binding(chat, html.id, "art", "html", 1, &sha256_hex(body))
        .await?;
    fx.legacy_occurrence(
        chat,
        html.id,
        &format!("a-{}", Uuid::now_v7()),
        0,
        "art",
        1,
        &sha256_hex(body),
    )
    .await?;
    let message = fx
        .message(
            chat,
            &tag("art", "svg", "Art", body),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_ne!(saved.prism_id, html.id, "must not reuse the html Prism");
    assert_eq!(saved.kind, "svg");
    Ok(())
}

#[tokio::test]
async fn legacy_reconciliation_needs_a_unique_match() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let body = "<h1>Twice saved by old browsers</h1>";
    let content = tag("doc", "html", "Doc", body);
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let replica = fx.make_prism("Replica").await?;
    let sha = sha256_hex(body);
    // Two legacy rows match the same digest, kind and ordinal: ambiguous, so nothing is reconciled.
    for n in 0..2 {
        fx.legacy_occurrence(
            chat,
            replica.id,
            &format!("a-{n}-{}", Uuid::now_v7()),
            0,
            "doc",
            1,
            &sha,
        )
        .await?;
    }
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_ne!(saved.prism_id, replica.id);
    // The legitimate unique case still reconciles.
    let unique_chat = fx.chat(false).await?;
    let unique_message = fx
        .message(unique_chat, &content, "active", None, Some("completed"))
        .await?;
    fx.legacy_occurrence(
        unique_chat,
        replica.id,
        &format!("a-{}", Uuid::now_v7()),
        0,
        "doc",
        1,
        &sha,
    )
    .await?;
    let (status, value) = fx
        .save(&fx.tok_owner, unique_chat, unique_message, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let reconciled: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(reconciled.prism_id, replica.id);
    Ok(())
}

#[tokio::test]
async fn without_prism_edit_the_artifact_is_not_saved() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let first = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>1</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (_, value) = fx.save(&fx.tok_owner, chat, first, 0, json!({})).await?;
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;

    // Drop the owner's grant to view-only: saving a new version must refuse.
    {
        let mut tx = fx
            .migrator
            .begin_tenant(fx.tenant_a, Some(fx.owner))
            .await?;
        sqlx::query(
            "UPDATE resource_grants SET access_level = 'view' \
             WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(saved.prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let second = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>2</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, _) = fx.save(&fx.tok_owner, chat, second, 0, json!({})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        fx.count(
            "SELECT count(*) FROM prism_versions WHERE prism_id = $1",
            saved.prism_id,
        )
        .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_card_whose_prism_was_deleted_saves_a_new_one() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let content = tag("doc", "html", "Doc", "<h1>A</h1>");
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let (_, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    let first: SaveChatPrismResponse = serde_json::from_value(value)?;
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{}", first.prism_id),
            &fx.tok_owner,
            None,
        )
        .await?;
    assert!(status.is_success(), "{status}");

    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let again: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_ne!(again.prism_id, first.prism_id);
    assert_eq!(fx.prism(again.prism_id).await?.versions.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_old_card_the_browser_saved_opens_its_own_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let mut messages = Vec::new();
    for body in ["<h1>One</h1>", "<h1>Two</h1>"] {
        let content = tag("doc", "html", "Doc", body);
        messages.push(
            fx.message(chat, &content, "active", None, Some("completed"))
                .await?,
        );
    }
    let prism = fx.make_prism("One").await?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", prism.id),
            &fx.tok_owner,
            Some(json!({ "bodyContent": "<h1>Two</h1>", "expectedBaseVersion": 1 })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    for (version, body) in [(1, "<h1>One</h1>"), (2, "<h1>Two</h1>")] {
        fx.legacy_binding(chat, prism.id, "doc", "html", version, &sha256_hex(body))
            .await?;
        fx.legacy_occurrence(
            chat,
            prism.id,
            &format!("a-{}-{version}", Uuid::now_v7()),
            0,
            "doc",
            version,
            &sha256_hex(body),
        )
        .await?;
    }

    let first = *messages.first().ok_or("first message")?;
    let (status, value) = fx.save(&fx.tok_owner, chat, first, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!((saved.prism_id, saved.occurrence.version), (prism.id, 1));
    assert_eq!(fx.prism(prism.id).await?.versions.len(), 2);

    // A later answer that goes back to that text is a new version, not the old card again.
    let content = tag("doc", "html", "Doc", "<h1>One</h1>");
    let later = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, later, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(saved.occurrence.version, 3);
    Ok(())
}

fn deck_body(heading: &str, aspect_ratio: &str) -> String {
    format!(
        "{{\"title\":\"Review\",\"themeId\":\"corporate\",\"aspectRatio\":\"{aspect_ratio}\",\
         \"slides\":[{{\"slideNumber\":1,\"layoutKind\":\"bullets\",\"heading\":\"{heading}\",\
         \"bullets\":[\"One\"],\"speakerNotes\":null}}]}}"
    )
}

#[tokio::test]
async fn an_invalid_answer_deck_stays_invalid_and_the_shown_version_stays_valid() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let valid = deck_body("First", "16:9");
    let message = fx
        .message(
            chat,
            &tag("deck", "deck", "Deck", &valid),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(saved.latest_version, 1);
    assert_eq!(saved.validation_status, "pending");
    assert_eq!(
        saved.current_version, None,
        "a queued version is not published"
    );
    let prism_id = saved.prism_id;
    let mut first_ok = false;
    for _ in 0..100 {
        let detail = fx.prism(prism_id).await?;
        if let Some(v1) = detail.versions.iter().find(|v| v.version == 1)
            && v1.validation_status == "ok"
            && detail.prism.current_version == Some(1)
        {
            assert_eq!(v1.repair_status.as_deref(), Some("first_pass"));
            first_ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(first_ok, "first deck version never settled ok");

    // The owner-succeeds pair breaks the deck; the save still lands, marked invalid.
    let broken = deck_body("", "21:9");
    let message = fx
        .message(
            chat,
            &tag("deck", "deck", "Deck", &broken),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(
        saved.latest_version, 2,
        "the invalid head is still the highest number"
    );
    assert_eq!(saved.validation_status, "pending");
    assert_eq!(
        saved.current_version,
        Some(1),
        "the shown version stays the valid one"
    );

    let mut settled = None;
    for _ in 0..100 {
        let detail = fx.prism(saved.prism_id).await?;
        if let Some(v2) = detail.versions.iter().find(|v| v.version == 2)
            && v2.validation_status == "invalid"
        {
            settled = Some(detail);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let detail = settled.ok_or("second deck version never settled invalid")?;
    assert_eq!(detail.prism.current_version, Some(1));
    assert_eq!(detail.prism.published_version, Some(1));
    assert_eq!(detail.prism.latest_version, 2);
    let invalid = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2 missing")?;
    assert_eq!(invalid.validation_status, "invalid");
    assert!(
        invalid
            .validation_diagnostics
            .iter()
            .any(|d| d.contains("heading"))
    );

    let reg = fx.registry(chat).await?;
    let occ = reg
        .occurrences
        .iter()
        .find(|o| o.version == 2)
        .ok_or("occurrence for v2 missing")?;
    assert_eq!(occ.validation_status, "invalid");
    assert_eq!(
        reg.bindings.first().and_then(|b| b.current_version),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn a_studio_save_becomes_current_even_when_invalid_with_diagnostics() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let valid = deck_body("First", "16:9");
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "deck", "title": "Studio Deck", "entryFile": "deck.json",
                "bodyContent": valid,
                "files": [{ "path": "deck.json", "contentType": "application/json",
                             "sizeBytes": valid.len(), "sha256Hex": sha256_hex(&valid) }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let prism: PrismDto = serde_json::from_value(value)?;
    assert_eq!(prism.validation_status, "ok");

    let broken = deck_body("", "16:9");
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", prism.id),
            &fx.tok_owner,
            Some(json!({ "bodyContent": broken })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let version: serde_json::Value = value;
    assert_eq!(
        version.get("validationStatus").and_then(Value::as_str),
        Some("invalid")
    );
    let detail = fx.prism(prism.id).await?;
    assert_eq!(detail.prism.latest_version, 2);
    assert_eq!(
        detail.prism.current_version,
        Some(2),
        "a person's own Studio save always becomes current"
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_render_reports_failed_and_is_not_cached() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let broken = deck_body("", "16:9");
    let message = fx
        .message(
            chat,
            &tag("deck", "deck", "Deck", &broken),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;

    let res = fx
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/versions/1/render", saved.prism_id),
            Some(&fx.tok_owner),
            None,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get("x-prism-build-status")
            .and_then(|v| v.to_str().ok()),
        Some("failed")
    );
    assert_eq!(
        res.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    Ok(())
}

#[tokio::test]
async fn a_new_save_refuses_turn_placeholders_while_normal_saves_work() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let placeholder = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>mail [EMAIL_1]</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(&fx.tok_owner, chat, placeholder, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_placeholder_unrestored")
    );
    assert!(fx.registry(chat).await?.occurrences.is_empty());

    // A normal save still works, and saving the same occurrence again is a replay.
    let normal = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>plain source</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, first) = fx.save(&fx.tok_owner, chat, normal, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first: SaveChatPrismResponse = serde_json::from_value(first)?;
    assert_eq!(first.latest_version, 1);
    let (status, replay) = fx.save(&fx.tok_owner, chat, normal, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let replay: SaveChatPrismResponse = serde_json::from_value(replay)?;
    assert_eq!(replay.latest_version, 1);
    assert_eq!(replay.prism_id, first.prism_id);
    Ok(())
}

#[tokio::test]
async fn replacing_a_recorded_conflict_never_writes_turn_placeholders() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let prism = fx.make_prism("Doc").await?;
    let message = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<p>mail [EMAIL_1]</p>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    // What a turn records when its save lost to a newer head: the text still has placeholders.
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO chat_prism_occurrences \
           (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
            outcome, base_version) \
         VALUES ($1, $2, $3, 0, 'doc', $4, 1, 'x', 'conflict', 0)",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(message.to_string())
    .bind(prism.id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({ "replaceNewer": true, "expectedVersion": 1 }),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_placeholder_unrestored")
    );
    assert_eq!(
        fx.prism(prism.id).await?.versions.len(),
        1,
        "no version written"
    );
    Ok(())
}
