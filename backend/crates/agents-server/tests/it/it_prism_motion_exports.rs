//! M10/M12: Motion MP4 export routes: idempotent logical jobs, quotas, cancellation, private
//! delivery, tenancy, invite boundaries and explicit download permission.

use crate::common::*;

use std::error::Error;
use std::path::PathBuf;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_motion::ENGINE_FINGERPRINT;
use agents_prism::{ValidateOptions, motion_export_object_key, validate_scene};
use agents_server::{AppState, build_router_and_openapi};
use agents_worker::motion::sweep_motion_export_cleanup_tenant;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn scene() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    })
}

pub(crate) struct Fx {
    app: Router,
    pub(crate) pool: DbPool,
    pub(crate) storage: agents_server::storage::ObjectStore,
    pub(crate) tenant: TenantId,
    pub(crate) owner: UserId,
    pub(crate) editor: UserId,
    pub(crate) editor2: UserId,
    pub(crate) viewer: UserId,
    pub(crate) downloader: UserId,
    pub(crate) tok_owner: String,
    pub(crate) tok_editor: String,
    pub(crate) tok_editor2: String,
    pub(crate) tok_viewer: String,
    pub(crate) tok_downloader: String,
    pub(crate) tok_outsider: String,
    pub(crate) storage_root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_root);
    }
}

impl Fx {
    pub(crate) async fn new(suffix: &str) -> Result<Option<Self>, Box<dyn Error>> {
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
        let pool = DbPool::connect(&app_url, 24).await?;
        let tenant = TenantId::new();
        let other_tenant = TenantId::new();
        let owner = UserId::new();
        let editor = UserId::new();
        let editor2 = UserId::new();
        let viewer = UserId::new();
        let downloader = UserId::new();
        let outsider = UserId::new();
        sqlx::query(
            "INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Export A'), ($3, $4, 'Export B')",
        )
        .bind(tenant.as_uuid())
        .bind(format!("export-a-{}-{suffix}", tenant.as_uuid().simple()))
        .bind(other_tenant.as_uuid())
        .bind(format!("export-b-{}-{suffix}", other_tenant.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;
        for (user, label) in [
            (owner, "Owner A"),
            (editor, "Editor A"),
            (editor2, "Editor2 A"),
            (viewer, "Viewer A"),
            (downloader, "Downloader A"),
            (outsider, "Outsider B"),
        ] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!(
                    "{}-{}@motion-export.local",
                    label.replace(' ', "-"),
                    user.as_uuid().simple()
                ))
                .bind(label)
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tid, uid, role, perms) in [
            (tenant, owner, "admin", "ARRAY['*']"),
            (
                tenant,
                editor,
                "editor",
                "ARRAY['prism.view', 'prism.edit']",
            ),
            (
                tenant,
                editor2,
                "editor2",
                "ARRAY['prism.view', 'prism.edit']",
            ),
            (tenant, viewer, "viewer", "ARRAY['prism.view']"),
            (
                tenant,
                downloader,
                "downloader",
                "ARRAY['prism.view', 'prism.download']",
            ),
            (other_tenant, outsider, "outsider", "ARRAY['*']"),
        ] {
            let mut tx = migrator.begin_tenant(tid, Some(uid)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, $4, 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tid.as_uuid())
            .bind(uid.as_uuid())
            .bind(role)
            .execute(tx.conn())
            .await?;
            let role_id = Uuid::now_v7();
            let sql = format!(
                "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
                 VALUES ($1, $2, $3, $4, {perms})"
            );
            sqlx::query(&sql)
                .bind(role_id)
                .bind(tid.as_uuid())
                .bind(role)
                .bind(role)
                .execute(tx.conn())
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
        let tok_owner =
            SessionService::issue_bearer_session(&pool, tenant, owner, ClientKind::Mobile, "o")
                .await?
                .access_token;
        let tok_editor =
            SessionService::issue_bearer_session(&pool, tenant, editor, ClientKind::Mobile, "e")
                .await?
                .access_token;
        let tok_editor2 =
            SessionService::issue_bearer_session(&pool, tenant, editor2, ClientKind::Mobile, "e2")
                .await?
                .access_token;
        let tok_viewer =
            SessionService::issue_bearer_session(&pool, tenant, viewer, ClientKind::Mobile, "v")
                .await?
                .access_token;
        let tok_downloader = SessionService::issue_bearer_session(
            &pool,
            tenant,
            downloader,
            ClientKind::Mobile,
            "d",
        )
        .await?
        .access_token;
        let tok_outsider = SessionService::issue_bearer_session(
            &pool,
            other_tenant,
            outsider,
            ClientKind::Mobile,
            "x",
        )
        .await?
        .access_token;
        let storage_root =
            std::env::temp_dir().join(format!("motion-export-route-{}-{suffix}", Uuid::now_v7()));
        std::fs::create_dir_all(&storage_root)?;
        let storage = agents_server::storage::ObjectStore::local(&storage_root);
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            storage: storage.clone(),
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            storage,
            tenant,
            owner,
            editor,
            editor2,
            viewer,
            downloader,
            tok_owner,
            tok_editor,
            tok_editor2,
            tok_viewer,
            tok_downloader,
            tok_outsider,
            storage_root,
        }))
    }

    pub(crate) async fn from_env_state() -> Result<Option<Self>, Box<dyn Error>> {
        let Some((_migrator, app_url)) = pg_urls() else {
            return Ok(None);
        };
        let pool = DbPool::connect(&app_url, 12).await?;
        let id = |name: &str| -> Result<Uuid, Box<dyn Error>> {
            Ok(Uuid::parse_str(&std::env::var(name)?)?)
        };
        let tenant = TenantId::from_uuid(id("MOTION_EXPORT_CHILD_TENANT")?);
        let storage_root = PathBuf::from(std::env::var("MOTION_EXPORT_CHILD_STORAGE")?);
        let storage = agents_server::storage::ObjectStore::local(&storage_root);
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            storage: storage.clone(),
            ..AppState::default()
        });
        // A dummy drop root keeps the child from deleting the parent's shared storage directory.
        let drop_root =
            std::env::temp_dir().join(format!("motion-export-child-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&drop_root)?;
        Ok(Some(Self {
            app,
            pool,
            storage,
            tenant,
            owner: UserId::from_uuid(id("MOTION_EXPORT_CHILD_OWNER")?),
            editor: UserId::from_uuid(id("MOTION_EXPORT_CHILD_EDITOR")?),
            editor2: UserId::from_uuid(id("MOTION_EXPORT_CHILD_EDITOR2")?),
            viewer: UserId::from_uuid(id("MOTION_EXPORT_CHILD_VIEWER")?),
            downloader: UserId::from_uuid(id("MOTION_EXPORT_CHILD_DOWNLOADER")?),
            tok_owner: std::env::var("MOTION_EXPORT_CHILD_TOK_OWNER")?,
            tok_editor: std::env::var("MOTION_EXPORT_CHILD_TOK_EDITOR")?,
            tok_editor2: std::env::var("MOTION_EXPORT_CHILD_TOK_EDITOR2")?,
            tok_viewer: std::env::var("MOTION_EXPORT_CHILD_TOK_VIEWER")?,
            tok_downloader: std::env::var("MOTION_EXPORT_CHILD_TOK_DOWNLOADER")?,
            tok_outsider: String::new(),
            storage_root: drop_root,
        }))
    }

    pub(crate) async fn raw(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<&Value>,
        idem: Option<&str>,
    ) -> Result<axum::response::Response, Box<dyn Error>> {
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
            .map(serde_json::to_vec)
            .transpose()?
            .unwrap_or_default();
        Ok(self
            .app
            .clone()
            .oneshot(builder.body(Body::from(bytes))?)
            .await?)
    }

    pub(crate) async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<&Value>,
        idem: Option<&str>,
    ) -> Result<(StatusCode, Value, HeaderMap), Box<dyn Error>> {
        let response = self.raw(method.clone(), uri, token, body, idem).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|error| {
                format!(
                    "{method} {uri}: {error}; body={}",
                    String::from_utf8_lossy(&bytes)
                )
            })?
        };
        Ok((status, value, headers))
    }

    pub(crate) async fn create_prism(&self, versions: i32) -> Result<Uuid, Box<dyn Error>> {
        let prism_id = Uuid::now_v7();
        let body = scene().to_string();
        let content_sha = sha256_hex(body.as_bytes());
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'motion', 'Export Film', $4, now(), now())",
        )
        .bind(prism_id)
        .bind(self.tenant.as_uuid())
        .bind(self.owner.as_uuid())
        .bind(versions)
        .execute(tx.conn())
        .await?;
        for version in 1..=versions {
            let manifest_key = format!(
                "tenants/{}/prisms/{prism_id}/versions/{version}/manifest.json",
                self.tenant
            );
            sqlx::query(
                "INSERT INTO prism_versions \
                   (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                    body_content, design_snapshot_json, entry_file, language, saved_by_person, \
                    validation_status, origin) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 'motion.json', 'json', true, 'ok', 'person')",
            )
            .bind(Uuid::now_v7())
            .bind(self.tenant.as_uuid())
            .bind(prism_id)
            .bind(version)
            .bind(manifest_key)
            .bind(&content_sha)
            .bind(&body)
            .execute(tx.conn())
            .await?;
        }
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'prism', $3, 'user', $4, 'admin') \
             ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
             DO UPDATE SET access_level = 'admin'",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        crate::motion_export_fixture::seed_ready_source_artifacts(
            &self.pool,
            self.tenant,
            self.owner,
            prism_id,
            versions,
        )
        .await?;
        Ok(prism_id)
    }

    pub(crate) async fn grant(
        &self,
        prism_id: Uuid,
        user: UserId,
        level: &str,
    ) -> Result<(), Box<dyn Error>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'prism', $3, 'user', $4, $5) \
             ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
             DO UPDATE SET access_level = EXCLUDED.access_level",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(user.as_uuid())
        .bind(level)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one parameter per seeded export column under test"
    )]
    pub(crate) async fn seed_export(
        &self,
        prism_id: Uuid,
        version: i32,
        requester: UserId,
        profile: &str,
        status: &str,
        output: Option<&[u8]>,
        expires_in_secs: Option<i64>,
    ) -> Result<Uuid, Box<dyn Error>> {
        let body = scene().to_string();
        let manifest = sha256_hex(body.as_bytes());
        let parsed = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 1 })?;
        let build =
            agents_prism::scene_build_key(&parsed, body.as_bytes(), &Default::default(), None);
        let id = Uuid::now_v7();
        let sha = output.map(sha256_hex);
        let key = sha.as_deref().map(|sha| {
            motion_export_object_key(&self.tenant.as_uuid().to_string(), &id.to_string(), sha)
        });
        if let (Some(bytes), Some(key)) = (output, key.as_deref()) {
            self.storage
                .put(key, bytes, "video/mp4")
                .await
                .map_err(|_| "store output")?;
        }
        let succeeded = status == "succeeded";
        let (stage, lease_token) = if status == "running" {
            (Some("rendering"), Some(Uuid::now_v7()))
        } else {
            (None, None)
        };
        let mut tx = self.pool.begin_tenant(self.tenant, Some(requester)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_exports \
               (id, tenant_id, prism_id, version, requester_user_id, request_id, format, profile, \
                audio_config, manifest_sha256, build_key, engine_fingerprint, status, stage, \
                attempts, total_frames, completed_frames, lease_token, \
                lease_expires_at, run_after, output_object_key, output_sha256, output_bytes, \
                output_duration_ms, verification_json, expires_at, created_at, updated_at, \
                completed_at) \
             VALUES ($1, $2, $3, $4, $5, 'req-seed', 'mp4', $6, 'none', $7, $8, $9, $10, $11, \
                     1, 90, $12, $13, $14, now(), $15, $16, $17, $18, \
                     CASE WHEN $10 = 'succeeded' THEN '{\"verified\":true}'::jsonb ELSE NULL END, \
                     CASE WHEN $19::bigint IS NULL THEN NULL \
                          ELSE now() + make_interval(secs => $19::bigint) END, \
                     now(), now(), CASE WHEN $10 IN ('succeeded','failed','cancelled') THEN now() ELSE NULL END)",
        )
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(requester.as_uuid())
        .bind(profile)
        .bind(&manifest)
        .bind(&build)
        .bind(ENGINE_FINGERPRINT)
        .bind(status)
        .bind(stage)
        .bind(if succeeded { 90_i32 } else { 0_i32 })
        .bind(lease_token)
        .bind(if status == "running" {
            Some(chrono::Utc::now() + chrono::Duration::minutes(5))
        } else {
            None
        })
        .bind(key.as_deref())
        .bind(sha.as_deref())
        .bind(output.map(|bytes| i64::try_from(bytes.len()).unwrap_or(0)))
        .bind(if succeeded { Some(3_000_i64) } else { None })
        .bind(expires_in_secs)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_export_requests \
               (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(id)
        .bind(requester.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn job_count(&self, id: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(count)
    }

    async fn request_count(&self, export_id: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_export_requests \
             WHERE tenant_id = $1 AND export_id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(export_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(count)
    }
}

pub(crate) fn job_body(profile: &str) -> Value {
    json!({ "format": "mp4", "profile": profile })
}

#[tokio::test]
async fn motion_export_create_dedupes_enforces_quota_and_cancels() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("create").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(2).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.editor2, "edit").await?;
    fx.grant(prism_id, fx.viewer, "view").await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");

    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            None,
            Some(&job_body("proof720")),
            Some("k-unauth"),
        )
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{value}");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_viewer),
            Some(&job_body("proof720")),
            Some("k-viewer"),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "permission_denied");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_outsider),
            Some(&job_body("proof720")),
            Some("k-outsider"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "idempotency_key_required");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&json!({ "format": "webm", "profile": "proof720" })),
            Some("k-format"),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_request");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&json!({ "format": "mp4", "profile": "proof720", "extra": 1 })),
            Some("k-extra"),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_request");

    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-owner-1"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(
        created.get("status").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(
        created.get("profile").and_then(Value::as_str),
        Some("proof720")
    );
    assert_eq!(created.get("format").and_then(Value::as_str), Some("mp4"));
    assert_eq!(
        created.get("hasAudio").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(created.get("attempts").and_then(Value::as_i64), Some(0));
    assert_eq!(created.get("frameCount").and_then(Value::as_i64), Some(90));
    assert_eq!(
        created.get("engineFingerprint").and_then(Value::as_str),
        Some(ENGINE_FINGERPRINT)
    );
    assert_eq!(
        created
            .get("buildKey")
            .and_then(Value::as_str)
            .map(str::len),
        Some(64)
    );
    assert!(created.get("error").is_some_and(Value::is_null));
    let job1: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("missing export id")?)?;
    assert_eq!(fx.job_count(job1).await?, 1);

    // Same key and body replays; same key with another body conflicts.
    let (status, replay, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-owner-1"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(
        replay.get("id").and_then(Value::as_str),
        Some(job1.to_string().as_str())
    );
    let (status, conflict, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("delivery1080")),
            Some("k-owner-1"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict");

    // A new key with the same logical input returns the one existing job.
    let (status, deduped, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-owner-2"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{deduped}");
    assert_eq!(
        deduped.get("id").and_then(Value::as_str),
        Some(job1.to_string().as_str())
    );
    assert_eq!(fx.job_count(job1).await?, 1);
    assert_eq!(fx.request_count(job1).await?, 1);

    // The per-editor active limit rejects a second distinct job from the same creator.
    let (status, value, headers) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("delivery1080")),
            Some("k-owner-second"),
        )
        .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{value}");
    assert_eq!(error_code(&value), "rate_limited");
    assert!(headers.get(header::RETRY_AFTER).is_some());

    // Another editor is tracked separately and cannot cancel the creator's job.
    let (status, editor_job, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-editor-1"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{editor_job}");
    assert_eq!(
        editor_job.get("id").and_then(Value::as_str),
        Some(job1.to_string().as_str())
    );
    assert_eq!(fx.job_count(job1).await?, 1);
    assert_eq!(fx.request_count(job1).await?, 2);
    let job_path = format!("/v1/prisms/{prism_id}/exports/{job1}");
    let (status, viewed, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_editor), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{viewed}");
    let (status, value, _) = fx
        .call(Method::DELETE, &job_path, Some(&fx.tok_editor), None, None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");
    let (status, still_queued, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{still_queued}");
    assert_eq!(
        still_queued.get("status").and_then(Value::as_str),
        Some("queued")
    );
    let (status, _, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_editor), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_outsider), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_viewer), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Second distinct logical job fills the tenant's two active slots.
    let (status, created2, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("delivery1080")),
            Some("k-editor-2"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created2}");
    let job2: Uuid = serde_json::from_value(created2.get("id").cloned().ok_or("job2 id")?)?;
    assert_ne!(job1, job2);
    assert_eq!(fx.job_count(job2).await?, 1);

    // A third editor with no active job still hits the per-tenant concurrency cap.
    let v2_path = format!("/v1/prisms/{prism_id}/versions/2/exports");
    let (status, value, headers) = fx
        .call(
            Method::POST,
            &v2_path,
            Some(&fx.tok_editor2),
            Some(&job_body("proof720")),
            Some("k-editor2-1"),
        )
        .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{value}");
    assert_eq!(error_code(&value), "rate_limited");
    assert!(headers.get(header::RETRY_AFTER).is_some());

    // A matching existing job still returns even when the caller has an active job.
    let (status, owner_reuse, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&job_body("delivery1080")),
            Some("k-owner-reuse"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{owner_reuse}");
    assert_eq!(
        owner_reuse.get("id").and_then(Value::as_str),
        Some(job2.to_string().as_str())
    );

    // Cancel is idempotent, and cancelling releases quota for a new logical job.
    let (status, _, _) = fx
        .call(Method::DELETE, &job_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = fx
        .call(Method::DELETE, &job_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, cancelled, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(
        cancelled.get("status").and_then(Value::as_str),
        Some("cancelled")
    );
    assert!(cancelled.get("outputSha256").is_some_and(Value::is_null));
    let (status, created3, _) = fx
        .call(
            Method::POST,
            &v2_path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-owner-v2"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created3}");
    let job3: Uuid = serde_json::from_value(created3.get("id").cloned().ok_or("job3 id")?)?;
    assert_ne!(job1, job3);
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions/9/exports"),
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-missing-version"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    Ok(())
}

#[tokio::test]
async fn motion_export_accepts_authorized_audio_bed_and_dedupes_it() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("audio").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let project_id = Uuid::now_v7();
    let file_id = Uuid::now_v7();
    let object_key = format!(
        "tenants/{}/projects/{project_id}/files/{file_id}/bed.wav",
        fx.tenant.as_uuid()
    );
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO projects (id, tenant_id, owner_user_id, name, created_at, updated_at) \
         VALUES ($1, $2, $3, 'Export Audio', now(), now())",
    )
    .bind(project_id)
    .bind(fx.tenant.as_uuid())
    .bind(fx.owner.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO project_files \
           (id, tenant_id, project_id, filename, content_type, size_bytes, object_key, \
            uploaded_by_user_id, source_kind) \
         VALUES ($1, $2, $3, 'bed.wav', 'audio/wav', 2048, $4, $5, 'file')",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(project_id)
    .bind(&object_key)
    .bind(fx.owner.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body = json!({ "format": "mp4", "profile": "proof720", "audioFileId": file_id });
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&body),
            Some("k-audio-1"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("hasAudio").and_then(Value::as_bool), Some(true));
    let job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("audio job id")?)?;
    let (status, replay, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&body),
            Some("k-audio-2"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(
        replay.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    assert_eq!(fx.job_count(job).await?, 1);
    let missing = Uuid::now_v7();
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(&json!({ "format": "mp4", "profile": "delivery1080", "audioFileId": missing })),
            Some("k-audio-missing"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&json!({ "format": "mp4", "profile": "delivery1080", "audioFileId": file_id })),
            Some("k-audio-editor"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    Ok(())
}

#[tokio::test]
async fn motion_export_download_is_private_and_permission_checked() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("download").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(2).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.viewer, "view").await?;
    fx.grant(prism_id, fx.downloader, "view").await?;
    let bytes = b"verified-mp4-bytes".to_vec();
    let job = fx
        .seed_export(
            prism_id,
            1,
            fx.owner,
            "proof720",
            "succeeded",
            Some(&bytes),
            Some(3600),
        )
        .await?;
    let job_path = format!("/v1/prisms/{prism_id}/exports/{job}");
    let download_path = format!("{job_path}/download");

    let (status, viewed, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{viewed}");
    assert_eq!(
        viewed.get("status").and_then(Value::as_str),
        Some("succeeded")
    );
    assert_eq!(
        viewed.get("outputSha256").and_then(Value::as_str),
        Some(sha256_hex(&bytes).as_str())
    );
    assert_eq!(
        viewed.get("outputBytes").and_then(Value::as_i64),
        Some(i64::try_from(bytes.len())?)
    );
    assert_eq!(
        viewed.get("outputDurationMs").and_then(Value::as_i64),
        Some(3_000)
    );
    assert!(viewed.get("expiresAt").and_then(Value::as_str).is_some());

    let response = fx
        .raw(Method::GET, &download_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("video/mp4")
    );
    let disposition = response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    assert!(disposition.contains("motion-proof720.mp4"), "{disposition}");
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("private, no-store")
    );
    let body = response.into_body().collect().await?.to_bytes().to_vec();
    assert_eq!(body, bytes);

    let (status, value, _) = fx
        .call(Method::GET, &download_path, None, None, None)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{value}");
    let (status, value, _) = fx
        .call(
            Method::GET,
            &download_path,
            Some(&fx.tok_outsider),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let (status, value, _) = fx
        .call(
            Method::GET,
            &download_path,
            Some(&fx.tok_viewer),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "permission_denied");
    let response = fx
        .raw(
            Method::GET,
            &download_path,
            Some(&fx.tok_downloader),
            None,
            None,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await?.to_bytes().to_vec();
    assert_eq!(body, bytes);
    let (status, value, _) = fx
        .call(
            Method::GET,
            &download_path,
            Some(&fx.tok_editor),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    let (status, _, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_viewer), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let queued = fx
        .seed_export(prism_id, 1, fx.owner, "delivery1080", "queued", None, None)
        .await?;
    let (status, value, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/exports/{queued}/download"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    let expired = fx
        .seed_export(
            prism_id,
            2,
            fx.owner,
            "proof720",
            "succeeded",
            Some(&bytes),
            Some(-60),
        )
        .await?;
    let cleanup = sweep_motion_export_cleanup_tenant(&fx.pool, fx.tenant, 50).await?;
    assert!(cleanup.expired >= 1, "expired export output was not marked");
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        let marked: bool = sqlx::query_scalar(
            "SELECT output_expired_at IS NOT NULL FROM prism_motion_exports \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(expired)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert!(marked, "expired export output must be marked expired");
    }
    let (status, value, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/exports/{expired}/download"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "not_found");
    let (status, value, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/exports/{expired}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("status").and_then(Value::as_str),
        Some("succeeded")
    );

    // Personal invite review never gains export IDs or a download/export path.
    let (status, invite, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            Some(&fx.tok_owner),
            Some(&json!({
                "principalKind": "user",
                "email": "guest-export@external.example",
                "accessLevel": "view",
                "version": 1
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{invite}");
    let url = invite
        .get("inviteUrl")
        .and_then(Value::as_str)
        .ok_or("inviteUrl")?;
    let token = url
        .rsplit("/s/invite/")
        .next()
        .filter(|token| !token.is_empty())
        .ok_or("invite token")?;
    let (status, comments, _) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token}/comments"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{comments}");
    assert!(!comments.to_string().contains(&job.to_string()));
    assert!(!comments.to_string().contains("export"));
    let response = fx
        .raw(
            Method::GET,
            &format!("/s/invite/{token}/exports/{job}/download"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions/1/exports"),
            None,
            Some(&job_body("proof720")),
            Some("k-invite"),
        )
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{value}");

    // Deleted Prism invalidates download and status access.
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let (status, _, _) = fx
        .call(Method::GET, &download_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .call(Method::GET, &job_path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

fn test_wav(seconds: u32) -> Vec<u8> {
    let sample_rate: u32 = 8_000;
    let channels: u16 = 1;
    let bits: u16 = 8;
    let block_align = channels * bits.div_ceil(8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = byte_rate * seconds;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(out.len() + data_len as usize, 0);
    out
}

fn test_mp3() -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..4 {
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0);
        out.extend_from_slice(&frame);
    }
    out
}

fn test_aac() -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..3 {
        let mut frame = vec![0xFF, 0xF1, 0x4C, 0x80, 0x02, 0x3F, 0xFC];
        frame.resize(17, 0);
        out.extend_from_slice(&frame);
    }
    out
}

fn test_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&u32::try_from(body.len() + 8).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn test_m4a() -> Vec<u8> {
    let mut ftyp_body = Vec::new();
    ftyp_body.extend_from_slice(b"M4A ");
    ftyp_body.extend_from_slice(&0_u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"M4A ");
    ftyp_body.extend_from_slice(b"isom");
    let ftyp = test_box(b"ftyp", &ftyp_body);
    let mut mvhd_body = Vec::new();
    mvhd_body.extend_from_slice(&[0; 12]);
    mvhd_body.extend_from_slice(&48_000_u32.to_be_bytes());
    mvhd_body.extend_from_slice(&96_000_u32.to_be_bytes());
    let mvhd = test_box(b"mvhd", &mvhd_body);
    let mut hdlr_body = Vec::new();
    hdlr_body.extend_from_slice(&[0; 8]);
    hdlr_body.extend_from_slice(b"soun");
    hdlr_body.extend_from_slice(&[0; 4]);
    let mdia = test_box(b"mdia", &test_box(b"hdlr", &hdlr_body));
    let trak = test_box(b"trak", &mdia);
    let mut moov_body = Vec::new();
    moov_body.extend_from_slice(&mvhd);
    moov_body.extend_from_slice(&trak);
    let mut out = ftyp;
    out.extend_from_slice(&test_box(b"moov", &moov_body));
    out
}

async fn upload(
    fx: &Fx,
    token: &str,
    name: &str,
    bytes: &[u8],
    mime: Option<&str>,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let mut body = json!({
        "filename": name,
        "dataBase64": STANDARD.encode(bytes)
    });
    if let Some(mime) = mime
        && let Some(map) = body.as_object_mut()
    {
        map.insert("mimeType".to_owned(), json!(mime));
    }
    let (status, value, _) = fx
        .call(Method::POST, "/v1/files", Some(token), Some(&body), None)
        .await?;
    Ok((status, value))
}

#[tokio::test]
async fn motion_audio_upload_admits_sniffed_audio_and_enforces_caps() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = Fx::new("audio-admit").await? else {
        return Ok(());
    };
    let mut admitted: Vec<Uuid> = Vec::new();
    for (name, bytes, mime) in [
        ("bed.wav", test_wav(1), "audio/wav"),
        ("track.bin", test_wav(1), "audio/wav"),
        ("bed.mp3", test_mp3(), "audio/mpeg"),
        ("bed.aac", test_aac(), "audio/aac"),
        ("bed.m4a", test_m4a(), "audio/mp4"),
    ] {
        let (status, file) = upload(&fx, &fx.tok_owner, name, &bytes, None).await?;
        assert_eq!(status, StatusCode::CREATED, "{name}: {file}");
        assert_eq!(file.get("kind"), Some(&json!("audio")), "{name}: {file}");
        assert_eq!(file.get("mimeType"), Some(&json!(mime)), "{name}: {file}");
        admitted.push(serde_json::from_value(
            file.get("id").ok_or("missing id")?.clone(),
        )?);
    }
    // Content decides the type; the declared filename or MIME type cannot turn audio into something else.
    let (status, sniffed) = upload(&fx, &fx.tok_owner, "cover.png", &test_wav(1), None).await?;
    assert_eq!(status, StatusCode::CREATED, "{sniffed}");
    assert_eq!(sniffed.get("kind"), Some(&json!("audio")));
    admitted.push(serde_json::from_value(
        sniffed.get("id").ok_or("missing id")?.clone(),
    )?);
    let (status, boundary) = upload(&fx, &fx.tok_owner, "sixty.wav", &test_wav(60), None).await?;
    assert_eq!(status, StatusCode::CREATED, "{boundary}");
    admitted.push(serde_json::from_value(
        boundary.get("id").ok_or("missing id")?.clone(),
    )?);

    // Renamed non-audio files and audio-claimed non-audio bytes are refused.
    let png = b"\x89PNG\r\n\x1a\nnot-an-image-either";
    let (status, refused) = upload(&fx, &fx.tok_owner, "fake.mp3", png, None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, refused) =
        upload(&fx, &fx.tok_owner, "fake.wav", b"just plain text", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, refused) = upload(&fx, &fx.tok_owner, "fake.bin", png, Some("audio/mpeg")).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // Size and duration caps.
    let (status, refused) = upload(&fx, &fx.tok_owner, "too-long.wav", &test_wav(61), None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let oversized = vec![0_u8; 15 * 1024 * 1024 + 1];
    let (status, refused) = upload(
        &fx,
        &fx.tok_owner,
        "too-big.wav",
        &oversized,
        Some("audio/wav"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // A non-audio attachment still uploads normally but never appears in the audio list.
    let (status, image) = upload(
        &fx,
        &fx.tok_owner,
        "photo.png",
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR",
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{image}");
    assert_eq!(image.get("kind"), Some(&json!("image")));
    let image_id: Uuid = serde_json::from_value(image.get("id").ok_or("id")?.clone())?;

    let (status, audio_page, _) = fx
        .call(
            Method::GET,
            "/v1/files?kind=audio",
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{audio_page}");
    let audio_ids: Vec<Uuid> = audio_page
        .get("data")
        .and_then(Value::as_array)
        .ok_or("missing data")?
        .iter()
        .map(|row| serde_json::from_value::<Uuid>(row.get("id").cloned().unwrap_or(Value::Null)))
        .collect::<Result<_, _>>()?;
    for id in &admitted {
        assert!(audio_ids.contains(id), "missing {id} in {audio_page}");
    }
    assert!(!audio_ids.contains(&image_id));
    let (status, image_page, _) = fx
        .call(
            Method::GET,
            "/v1/files?kind=image",
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{image_page}");
    assert_eq!(
        image_page
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    let (status, refused, _) = fx
        .call(
            Method::GET,
            "/v1/files?kind=bogus",
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // Audio listing pages with a stable cursor.
    let mut seen: Vec<Uuid> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let path = match cursor.as_deref() {
            Some(cursor) => format!("/v1/files?kind=audio&limit=2&cursor={cursor}"),
            None => "/v1/files?kind=audio&limit=2".to_owned(),
        };
        let (status, page, _) = fx
            .call(Method::GET, &path, Some(&fx.tok_owner), None, None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        for row in page
            .get("data")
            .and_then(Value::as_array)
            .ok_or("missing data")?
        {
            seen.push(serde_json::from_value(row.get("id").ok_or("id")?.clone())?);
        }
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), admitted.len(), "{seen:?}");
    for id in &admitted {
        assert_eq!(seen.iter().filter(|seen| *seen == id).count(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn motion_audio_listing_and_export_respect_tenant_and_owner() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("audio-tenant").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    let (status, mine) = upload(&fx, &fx.tok_owner, "mine.wav", &test_wav(1), None).await?;
    assert_eq!(status, StatusCode::CREATED, "{mine}");
    let mine_id: Uuid = serde_json::from_value(mine.get("id").ok_or("id")?.clone())?;
    let (status, theirs) = upload(&fx, &fx.tok_outsider, "theirs.wav", &test_wav(1), None).await?;
    assert_eq!(status, StatusCode::CREATED, "{theirs}");
    let theirs_id: Uuid = serde_json::from_value(theirs.get("id").ok_or("id")?.clone())?;

    let (status, owner_list, _) = fx
        .call(
            Method::GET,
            "/v1/files?kind=audio",
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{owner_list}");
    let text = owner_list.to_string();
    assert!(text.contains(&mine_id.to_string()), "{owner_list}");
    assert!(!text.contains(&theirs_id.to_string()), "{owner_list}");
    let (status, outsider_list, _) = fx
        .call(
            Method::GET,
            "/v1/files?kind=audio",
            Some(&fx.tok_outsider),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{outsider_list}");
    let text = outsider_list.to_string();
    assert!(text.contains(&theirs_id.to_string()), "{outsider_list}");
    assert!(!text.contains(&mine_id.to_string()), "{outsider_list}");

    let (status, _, _) = fx
        .call(
            Method::GET,
            &format!("/v1/files/{theirs_id}/content"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .call(
            Method::GET,
            &format!("/v1/files/{mine_id}/content"),
            Some(&fx.tok_outsider),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let export_path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &export_path,
            Some(&fx.tok_owner),
            Some(&json!({ "format": "mp4", "profile": "proof720", "audioFileId": theirs_id })),
            Some("k-foreign-audio"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let (status, created, _) = fx
        .call(
            Method::POST,
            &export_path,
            Some(&fx.tok_owner),
            Some(&json!({ "format": "mp4", "profile": "proof720", "audioFileId": mine_id })),
            Some("k-own-audio"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("hasAudio").and_then(Value::as_bool), Some(true));
    Ok(())
}

#[tokio::test]
async fn motion_export_list_is_visible_to_requesters_newest_first_and_paged()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("list").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(9).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.viewer, "view").await?;
    let owner_only = fx
        .seed_export(prism_id, 1, fx.owner, "proof720", "queued", None, None)
        .await?;
    let shared_bytes = b"verified-mp4";
    let shared = fx
        .seed_export(
            prism_id,
            2,
            fx.owner,
            "proof720",
            "succeeded",
            Some(shared_bytes),
            Some(3600),
        )
        .await?;
    let editor_only = fx
        .seed_export(prism_id, 3, fx.editor, "proof720", "queued", None, None)
        .await?;
    let editor_cancelled = fx
        .seed_export(prism_id, 4, fx.editor, "proof720", "queued", None, None)
        .await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_export_requests \
           (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(shared)
    .bind(fx.editor.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE prism_motion_export_requests SET cancelled_at = now() \
         WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3",
    )
    .bind(fx.tenant.as_uuid())
    .bind(editor_cancelled)
    .bind(fx.editor.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let mut more: Vec<Uuid> = Vec::new();
    for version in 5..=9 {
        let id = fx
            .seed_export(
                prism_id, version, fx.owner, "proof720", "queued", None, None,
            )
            .await?;
        more.push(id);
    }
    let [m0, m1, m2, m3, m4] = more.as_slice() else {
        return Err("five seeded exports".into());
    };
    // Give every row a distinct creation time so newest-first ordering is unambiguous.
    for (id, seconds_ago) in [
        (owner_only, 60),
        (shared, 30),
        (editor_only, 10),
        (editor_cancelled, 5),
        (*m0, 50),
        (*m1, 40),
        (*m2, 20),
        (*m3, 15),
        (*m4, 1),
    ] {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET created_at = now() - make_interval(secs => $3) \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(id)
        .bind(seconds_ago)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let path = format!("/v1/prisms/{prism_id}/exports");
    let (status, owner_page, _) = fx
        .call(Method::GET, &path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{owner_page}");
    let owner_ids: Vec<Uuid> = owner_page
        .get("data")
        .and_then(Value::as_array)
        .ok_or("data")?
        .iter()
        .map(|row| serde_json::from_value::<Uuid>(row.get("id").cloned().unwrap_or(Value::Null)))
        .collect::<Result<_, _>>()?;
    assert_eq!(
        owner_ids,
        vec![*m4, *m3, *m2, shared, *m1, *m0, owner_only],
        "{owner_page}"
    );
    let shared_row = owner_page
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("id") == Some(&json!(shared)))
        })
        .ok_or("shared export missing")?;
    assert_eq!(shared_row.get("status"), Some(&json!("succeeded")));
    assert_eq!(
        shared_row.get("outputSha256"),
        Some(&json!(sha256_hex(shared_bytes)))
    );
    assert!(!owner_ids.contains(&editor_only));
    assert!(!owner_ids.contains(&editor_cancelled));

    let (status, editor_page, _) = fx
        .call(Method::GET, &path, Some(&fx.tok_editor), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{editor_page}");
    let editor_ids: Vec<Uuid> = editor_page
        .get("data")
        .and_then(Value::as_array)
        .ok_or("data")?
        .iter()
        .map(|row| serde_json::from_value::<Uuid>(row.get("id").cloned().unwrap_or(Value::Null)))
        .collect::<Result<_, _>>()?;
    assert_eq!(editor_ids, vec![editor_only, shared], "{editor_page}");

    let (status, viewer_page, _) = fx
        .call(Method::GET, &path, Some(&fx.tok_viewer), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{viewer_page}");
    assert_eq!(
        viewer_page
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let (status, value, _) = fx
        .call(Method::GET, &path, Some(&fx.tok_outsider), None, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");

    // Version filter and invalid version.
    let (status, version_page, _) = fx
        .call(
            Method::GET,
            &format!("{path}?version=3"),
            Some(&fx.tok_editor),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{version_page}");
    let version_ids: Vec<Uuid> = version_page
        .get("data")
        .and_then(Value::as_array)
        .ok_or("data")?
        .iter()
        .map(|row| serde_json::from_value::<Uuid>(row.get("id").cloned().unwrap_or(Value::Null)))
        .collect::<Result<_, _>>()?;
    assert_eq!(version_ids, vec![editor_only]);
    let (status, value, _) = fx
        .call(
            Method::GET,
            &format!("{path}?version=0"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");

    // Cursor pagination returns each visible job once, in the same order.
    let mut paged: Vec<Uuid> = Vec::new();
    let expected = [*m4, *m3, *m2, shared, *m1, *m0, owner_only];
    let mut cursor: Option<String> = None;
    for page_index in 0..10 {
        let page_path = match cursor.as_deref() {
            Some(cursor) => format!("{path}?limit=2&cursor={cursor}"),
            None => format!("{path}?limit=2"),
        };
        let (status, page, _) = fx
            .call(Method::GET, &page_path, Some(&fx.tok_owner), None, None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let batch: Vec<Uuid> = page
            .get("data")
            .and_then(Value::as_array)
            .ok_or("data")?
            .iter()
            .map(|row| {
                serde_json::from_value::<Uuid>(row.get("id").cloned().unwrap_or(Value::Null))
            })
            .collect::<Result<_, _>>()?;
        let expected_batch = expected
            .get(page_index * 2..(page_index * 2 + 2).min(expected.len()))
            .unwrap_or(&[]);
        assert_eq!(batch, expected_batch, "{page}");
        paged.extend(batch);
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(paged, expected);
    Ok(())
}

#[tokio::test]
async fn motion_export_and_share_require_eligible_version_and_typed_json_413()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("eligible").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions SET validation_status = 'pending' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let export_path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let export_body = json!({"format": "mp4", "profile": "proof720"});
    let (status, value, _) = fx
        .call(
            Method::POST,
            &export_path,
            Some(&fx.tok_owner),
            Some(&export_body),
            Some("eligible-export"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "conflict");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/public-links"),
            Some(&fx.tok_owner),
            Some(&json!({"version": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "conflict");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            Some(&fx.tok_owner),
            Some(&json!({
                "principalKind": "user",
                "email": "eligible-guest@external.example",
                "accessLevel": "view",
                "version": 1
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "conflict");
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions SET validation_status = 'ok' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, created, _) = fx
        .call(
            Method::POST,
            &export_path,
            Some(&fx.tok_owner),
            Some(&export_body),
            Some("eligible-export"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let (status, invite, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            Some(&fx.tok_owner),
            Some(&json!({
                "principalKind": "user",
                "email": "eligible-guest@external.example",
                "accessLevel": "view",
                "version": 1
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{invite}");
    let (status, link, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/public-links"),
            Some(&fx.tok_owner),
            Some(&json!({"version": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{link}");
    assert_eq!(error_code(&link), "conflict");
    assert_eq!(
        link.pointer("/error/message").and_then(Value::as_str),
        Some("Public links aren't available for Motion yet. Invite people instead."),
        "{link}"
    );

    let oversized = json!({
        "format": "mp4", "profile": "proof720", "extra": "x".repeat(1_100_000)
    });
    let (status, value, _) = fx
        .call(
            Method::POST,
            &export_path,
            Some(&fx.tok_owner),
            Some(&oversized),
            Some("oversized-export"),
        )
        .await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(error_code(&value), "payload_too_large");
    Ok(())
}
