//! Shared fixture for Motion pilot capability-switch integration tests.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_prisms_billing::dto::PrismCommentDto;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use super::common::pg_urls;
use super::motion_proposal_support::Stub;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) struct Fx {
    pub pool: DbPool,
    pub maint: Option<DbPool>,
    pub app: Router,
    pub tenant_a: TenantId,
    pub tenant_b: TenantId,
    pub owner_a: UserId,
    pub owner_b: UserId,
    pub tok_a: String,
    pub tok_b: String,
    pub stub: Stub,
    pub storage: agents_server::storage::ObjectStore,
    storage_root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_root);
    }
}

impl Fx {
    pub(crate) async fn from_env() -> TestResult<Self> {
        let (migrator_url, app_url) = pg_urls().ok_or("database urls missing")?;
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 16).await?;
        let tenant_a =
            TenantId::from_uuid(Uuid::parse_str(&std::env::var("MOTION_TEST_TENANT_A")?)?);
        let tenant_b =
            TenantId::from_uuid(Uuid::parse_str(&std::env::var("MOTION_TEST_TENANT_B")?)?);
        let owner_a = UserId::new();
        let owner_b = UserId::new();
        sqlx::query(
            "INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Controls A'), ($3, $4, 'Controls B')",
        )
        .bind(tenant_a.as_uuid())
        .bind(format!("controls-a-{}", tenant_a.as_uuid().simple()))
        .bind(tenant_b.as_uuid())
        .bind(format!("controls-b-{}", tenant_b.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;
        for (user, label) in [(owner_a, "Owner A"), (owner_b, "Owner B")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!(
                    "{}-{}@motion-controls.local",
                    label.replace(' ', "-"),
                    user.as_uuid().simple()
                ))
                .bind(label)
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tenant, user, role) in [(tenant_a, owner_a, "admin"), (tenant_b, owner_b, "admin")] {
            let mut tx = migrator.begin_tenant(tenant, Some(user)).await?;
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
            let role_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
                 VALUES ($1, $2, $3, 'Admin', ARRAY['*'])",
            )
            .bind(role_id)
            .bind(tenant.as_uuid())
            .bind(role)
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .bind(role_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let tok_a =
            SessionService::issue_bearer_session(&pool, tenant_a, owner_a, ClientKind::Mobile, "a")
                .await?
                .access_token;
        let tok_b =
            SessionService::issue_bearer_session(&pool, tenant_b, owner_b, ClientKind::Mobile, "b")
                .await?
                .access_token;
        let maint = match std::env::var("MAINTENANCE_DATABASE_URL") {
            Ok(url) if !url.is_empty() => Some(DbPool::connect(&url, 4).await?),
            _ => None,
        };
        let stub = Stub::spawn().await?;
        let storage_root =
            std::env::temp_dir().join(format!("motion-controls-store-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&storage_root)?;
        let storage = agents_server::storage::ObjectStore::local(&storage_root);
        let state = AppState {
            db: Some(pool.clone()),
            storage: storage.clone(),
            llm_base_url: Some(Arc::from(stub.base_url())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state);
        Ok(Self {
            pool,
            maint,
            app,
            tenant_a,
            tenant_b,
            owner_a,
            owner_b,
            tok_a,
            tok_b,
            stub,
            storage,
            storage_root,
        })
    }

    pub(crate) async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> TestResult<(StatusCode, Value, HeaderMap)> {
        let mut builder = Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(key) = idem {
            builder = builder.header("Idempotency-Key", key);
        }
        let bytes = body
            .map(|value| serde_json::to_vec(&value))
            .transpose()?
            .unwrap_or_default();
        let response = self
            .app
            .clone()
            .oneshot(builder.body(Body::from(bytes))?)
            .await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value, headers))
    }

    pub(crate) async fn create_motion_prism(&self, token: &str, scene: &Value) -> TestResult<Uuid> {
        let (status, value, _) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(token),
                Some(json!({
                    "kind": "motion",
                    "title": "Motion Controls",
                    "entryFile": "motion.json",
                    "bodyContent": scene.to_string(),
                    "files": [],
                })),
                Some(&format!("controls-create-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let prism_id =
            serde_json::from_value::<Uuid>(value.get("id").cloned().unwrap_or(Value::Null))?;
        let (tenant, actor) = if token == self.tok_a {
            (self.tenant_a, self.owner_a)
        } else if token == self.tok_b {
            (self.tenant_b, self.owner_b)
        } else {
            return Err("create_motion_prism called with an unknown token".into());
        };
        crate::motion_export_fixture::seed_ready_source_artifact(
            &self.pool, tenant, actor, prism_id, 1,
        )
        .await?;
        Ok(prism_id)
    }

    pub(crate) async fn add_root(
        &self,
        token: &str,
        prism_id: Uuid,
        anchor: &Value,
        body: &str,
    ) -> TestResult<PrismCommentDto> {
        let key = format!("root-{}", Uuid::now_v7());
        let (status, value, _) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(token),
                Some(json!({
                    "version": 1,
                    "anchorKind": "motion",
                    "anchor": anchor,
                    "body": body,
                })),
                Some(&key),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    pub(crate) async fn invite_token(
        &self,
        token: &str,
        prism_id: Uuid,
        email: &str,
    ) -> TestResult<String> {
        let (status, value, _) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(token),
                Some(json!({
                    "principalKind": "user",
                    "email": email,
                    "accessLevel": "view",
                    "version": 1
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let url = value
            .get("inviteUrl")
            .and_then(Value::as_str)
            .ok_or("missing inviteUrl")?;
        Ok(url
            .rsplit("/s/invite/")
            .next()
            .filter(|invite| !invite.is_empty() && *invite != url)
            .ok_or("missing invite token")?
            .to_owned())
    }

    pub(crate) async fn create_chat(&self, token: &str, title: &str) -> TestResult<Uuid> {
        let (status, value, _) = self
            .call(
                Method::POST,
                "/v1/chats",
                Some(token),
                Some(json!({ "title": title })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(
            value.get("id").cloned().ok_or("chat id")?,
        )?)
    }

    pub(crate) async fn post_chat_message(
        &self,
        token: &str,
        chat_id: Uuid,
        body: Value,
    ) -> TestResult<(StatusCode, String)> {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("/v1/chats/{chat_id}/messages"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(serde_json::to_vec(&body)?))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        Ok((status, String::from_utf8(bytes.to_vec())?))
    }

    pub(crate) async fn motion_prism_count(&self, tenant: TenantId) -> TestResult<i64> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prisms WHERE tenant_id = $1 AND kind = 'motion'",
        )
        .bind(tenant.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(count)
    }

    pub(crate) async fn seed_storyboard(
        &self,
        tenant: TenantId,
        owner: UserId,
    ) -> TestResult<(Uuid, Uuid)> {
        let chat_id = Uuid::now_v7();
        let message_id = Uuid::now_v7();
        let storyboard_id = Uuid::now_v7();
        let mut tx = self.pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title) \
             VALUES ($1, $2, $3, 'Controls storyboard')",
        )
        .bind(chat_id)
        .bind(tenant.as_uuid())
        .bind(owner.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
             VALUES ($1, $2, $3, 1, 'assistant', '\"\"'::jsonb)",
        )
        .bind(message_id)
        .bind(tenant.as_uuid())
        .bind(chat_id)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_storyboards \
               (id, tenant_id, chat_id, message_id, ordinal, owner_user_id, title, shots_json, \
                audio_json, assumptions_json, model) \
             VALUES ($1, $2, $3, $4, 0, $5, 'Controls storyboard', $6, $7, $8, 'stub-model')",
        )
        .bind(storyboard_id)
        .bind(tenant.as_uuid())
        .bind(chat_id)
        .bind(message_id)
        .bind(owner.as_uuid())
        .bind(json!([{
            "id": "reveal",
            "copy": "Bright by nature.",
            "durationFrames": 90,
            "assetRefs": [],
            "notes": "opening"
        }]))
        .bind(json!({"choice": "none", "fileId": null, "title": null, "license": null}))
        .bind(json!(["controls"]))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok((chat_id, storyboard_id))
    }

    pub(crate) async fn wait_storyboard(
        &self,
        token: &str,
        chat: Uuid,
        storyboard_id: Uuid,
    ) -> TestResult<Value> {
        let mut last = Value::Null;
        for _ in 0..250 {
            let (status, value, _) = self
                .call(
                    Method::GET,
                    &format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}"),
                    Some(token),
                    None,
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{value}");
            if value.get("state").and_then(Value::as_str) != Some("building") {
                return Ok(value);
            }
            last = value;
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        Err(format!("storyboard never settled: {last}").into())
    }

    pub(crate) async fn fetch_media(
        &self,
        uri: &str,
        token: &str,
    ) -> TestResult<(StatusCode, Vec<u8>)> {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())?,
            )
            .await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok((status, bytes))
    }
}

pub(crate) fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}
