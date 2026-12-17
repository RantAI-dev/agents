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
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

fn sha256_hex(bytes: &[u8]) -> String {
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

struct Fx {
    app: Router,
    pool: DbPool,
    storage: agents_server::storage::ObjectStore,
    tenant: TenantId,
    owner: UserId,
    editor: UserId,
    editor2: UserId,
    viewer: UserId,
    downloader: UserId,
    tok_owner: String,
    tok_editor: String,
    tok_editor2: String,
    tok_viewer: String,
    tok_downloader: String,
    tok_outsider: String,
    storage_root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_root);
    }
}

impl Fx {
    async fn new(suffix: &str) -> Result<Option<Self>, Box<dyn Error>> {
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

    async fn raw(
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

    async fn call(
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

    async fn create_prism(&self, versions: i32) -> Result<Uuid, Box<dyn Error>> {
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
                 VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 'motion.json', 'json', true, 'pending', 'person')",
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
        Ok(prism_id)
    }

    async fn grant(&self, prism_id: Uuid, user: UserId, level: &str) -> Result<(), Box<dyn Error>> {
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
    async fn seed_export(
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

fn job_body(profile: &str) -> Value {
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
