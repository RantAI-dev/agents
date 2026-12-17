//! N09 non-export API proofs: trustworthy version-specific Motion identity for members and invites.
use crate::common::*;

use std::collections::BTreeMap;
use std::error::Error;
use std::path::PathBuf;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_motion::{ENGINE_FINGERPRINT, font_manifest_hash};
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256,
    motion_poster_object_key,
};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Fx {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    owner: UserId,
    tok: String,
    storage_root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_root);
    }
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

fn build_for(
    body: &str,
    stills: &BTreeMap<String, String>,
    font: &str,
    design: &str,
    engine: &str,
) -> Result<String, Box<dyn Error>> {
    let typed = agents_motion::validate_scene(
        body.as_bytes(),
        agents_motion::ValidateOptions { max_schema: 2 },
    )?;
    Ok(motion_build_key(
        body.as_bytes(),
        &typed.assets,
        stills,
        font,
        design,
        engine,
    ))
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
        let pool = DbPool::connect(&app_url, 16).await?;
        let tenant = TenantId::new();
        let owner = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Identity Tenant')")
            .bind(tenant.as_uuid())
            .bind(format!("identity-{suffix}-{}", tenant.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
            .bind(owner.as_uuid())
            .bind(format!("owner-{}@identity.local", owner.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        let mut tx = migrator.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'admin', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(owner.as_uuid())
        .execute(tx.conn())
        .await?;
        let role_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, 'admin', 'Admin', ARRAY['*'])",
        )
        .bind(role_id)
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(owner.as_uuid())
        .bind(role_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let tok =
            SessionService::issue_bearer_session(&pool, tenant, owner, ClientKind::Mobile, "owner")
                .await?
                .access_token;
        let storage_root =
            std::env::temp_dir().join(format!("motion-identity-api-{}-{}", Uuid::now_v7(), suffix));
        std::fs::create_dir_all(&storage_root)?;
        let storage = agents_server::storage::ObjectStore::local(&storage_root);
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            storage,
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            tenant,
            owner,
            tok,
            storage_root,
        }))
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.tok))
            .header(header::CONTENT_TYPE, "application/json");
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
        let bytes = response.into_body().collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    async fn get_public(&self, uri: &str) -> Result<(StatusCode, Vec<u8>), Box<dyn Error>> {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .body(Body::empty())?,
            )
            .await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok((status, bytes))
    }

    async fn get_member(&self, uri: &str) -> Result<(StatusCode, Vec<u8>), Box<dyn Error>> {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {}", self.tok))
                    .body(Body::empty())?,
            )
            .await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok((status, bytes))
    }

    async fn create_motion(&self) -> Result<Uuid, Box<dyn Error>> {
        let body = scene();
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(json!({
                    "kind": "motion", "title": "Identity Film", "entryFile": "motion.json",
                    "bodyContent": body.to_string(), "files": []
                })),
                Some(&format!("identity-create-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(Uuid::parse_str(
            value.get("id").and_then(Value::as_str).ok_or("prism id")?,
        )?)
    }

    async fn add_version(&self, prism_id: Uuid, body: &Value) -> Result<(), Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                Some(json!({"expectedBaseVersion": 1, "bodyContent": body.to_string()})),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    async fn version_data(
        &self,
        prism_id: Uuid,
        version: i32,
    ) -> Result<(String, String, Option<Value>), Box<dyn Error>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        let row: Option<(String, String, Option<Value>)> = sqlx::query_as(
            "SELECT body_content, content_sha256, design_snapshot_json FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        row.ok_or_else(|| "version row missing".into())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "test fixture writes one artifact identity row"
    )]
    async fn set_artifact(
        &self,
        prism_id: Uuid,
        version: i32,
        state: &str,
        engine: &str,
        font: &str,
        media: Option<&str>,
        design: &str,
        build_key: Option<&str>,
        poster: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let (_, source_sha, _) = self.version_data(prism_id, version).await?;
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO prism_motion_artifacts \
               (tenant_id, prism_id, version, state, source_sha256, engine_fingerprint, \
                font_manifest_hash, normalized_media_sha256, design_revision, build_key, \
                poster_sha256, poster_width, poster_height, error_code, attempts, approved_at, \
                created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, \
                     CASE WHEN $11 IS NULL THEN NULL ELSE 1280 END, \
                     CASE WHEN $11 IS NULL THEN NULL ELSE 720 END, NULL, 1, now(), now(), now()) \
             ON CONFLICT (tenant_id, prism_id, version) DO UPDATE SET \
               state = EXCLUDED.state, source_sha256 = EXCLUDED.source_sha256, \
               engine_fingerprint = EXCLUDED.engine_fingerprint, \
               font_manifest_hash = EXCLUDED.font_manifest_hash, \
               normalized_media_sha256 = EXCLUDED.normalized_media_sha256, \
               design_revision = EXCLUDED.design_revision, build_key = EXCLUDED.build_key, \
               poster_sha256 = EXCLUDED.poster_sha256, poster_width = EXCLUDED.poster_width, \
               poster_height = EXCLUDED.poster_height, error_code = NULL, updated_at = now()",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(state)
        .bind(&source_sha)
        .bind(engine)
        .bind(font)
        .bind(media)
        .bind(design)
        .bind(build_key)
        .bind(poster)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn artifact_fields(
        &self,
        prism_id: Uuid,
        version: i32,
    ) -> Result<(String, String, Option<String>, String), Box<dyn Error>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        let row: Option<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT state, engine_fingerprint, build_key, design_revision \
             FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        row.ok_or_else(|| "artifact row missing".into())
    }

    async fn invite(
        &self,
        prism_id: Uuid,
        email: &str,
        version: i32,
    ) -> Result<String, Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(json!({
                    "principalKind": "user", "email": email,
                    "accessLevel": "view", "version": version
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let url = value
            .get("inviteUrl")
            .and_then(Value::as_str)
            .ok_or("inviteUrl")?;
        Ok(url
            .rsplit("/s/invite/")
            .next()
            .filter(|token| !token.is_empty())
            .ok_or("token")?
            .to_owned())
    }
}

/// Runs this server integration test in a child process that explicitly opts into the Motion
/// pilot switches, so the same test stays covered when production defaults are off.
async fn enter_motion_pilot_test() -> Result<bool, Box<dyn Error>> {
    if std::env::var("MOTION_IDENTITY_PILOTS").ok().as_deref() == Some("1") {
        return Ok(true);
    }
    if pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(false);
    }
    let test_name = std::thread::current()
        .name()
        .ok_or("test thread is unnamed")?
        .to_owned();
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name.as_str(), "--exact", "--nocapture"])
        .env("MOTION_IDENTITY_PILOTS", "1")
        .env("MOTION_TEST_PILOTS", "1")
        .env("MOTION_AUTHORING", "on")
        .env("MOTION_REVIEW", "on")
        .env("MOTION_PROPOSALS", "on")
        .env("MOTION_EXPORT", "on");
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "motion identity test child {test_name} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(false)
}

fn version_identity(detail: &Value, version: i32) -> Result<&Value, Box<dyn Error>> {
    let versions = detail
        .get("versions")
        .and_then(Value::as_array)
        .ok_or("versions")?;
    let found = versions
        .iter()
        .find(|item| item.get("version").and_then(Value::as_i64) == Some(i64::from(version)))
        .ok_or("version missing")?;
    found
        .get("motionIdentity")
        .ok_or_else(|| "motionIdentity missing".into())
}

#[tokio::test]
async fn saved_identity_persists_before_async_and_is_shared_with_invited_cut()
-> Result<(), Box<dyn Error>> {
    if !enter_motion_pilot_test().await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("persist").await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion().await?;
    let version_body = json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#aabbcc", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    });
    fx.add_version(prism_id, &version_body).await?;
    let font = font_manifest_hash();
    let design = motion_design_revision(None);
    for version in [1_i32, 2_i32] {
        let (_, source_sha, _) = fx.version_data(prism_id, version).await?;
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        let row: Option<(String, String, String, String)> = sqlx::query_as(
            "SELECT source_sha256, engine_fingerprint, font_manifest_hash, design_revision \
             FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        let row = row.ok_or("artifact identity row not persisted")?;
        assert_eq!(row.0, source_sha);
        assert_eq!(row.1, ENGINE_FINGERPRINT);
        assert_eq!(row.2, font);
        assert_eq!(row.3, design);
    }

    // Both retained engines stay bound to their own saved build, never the running engine.
    let (body1, _, _) = fx.version_data(prism_id, 1).await?;
    let (body2, _, _) = fx.version_data(prism_id, 2).await?;
    let media = motion_media_manifest_sha256(&BTreeMap::new());
    let poster = "e".repeat(64);
    let build_n = build_for(&body1, &BTreeMap::new(), &font, &design, "motion-engine/10")?;
    let build_next = build_for(&body2, &BTreeMap::new(), &font, &design, "motion-engine/11")?;
    fx.set_artifact(
        prism_id,
        1,
        "ready",
        "motion-engine/10",
        &font,
        Some(&media),
        &design,
        Some(&build_n),
        Some(&poster),
    )
    .await?;
    fx.set_artifact(
        prism_id,
        2,
        "ready",
        "motion-engine/11",
        &font,
        Some(&media),
        &design,
        Some(&build_next),
        Some(&poster),
    )
    .await?;
    let proof_bytes = b"last-saved-proof-png".to_vec();
    let proof_path = fx.storage_root.join(motion_poster_object_key(
        &fx.tenant.as_uuid().to_string(),
        &poster,
    ));
    if let Some(parent) = proof_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&proof_path, &proof_bytes)?;

    let (status, bytes) = fx.get_member(&format!("/v1/prisms/{prism_id}")).await?;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&bytes)?;
    for (version, engine, build) in [
        (1_i32, "motion-engine/10", build_n.as_str()),
        (2_i32, "motion-engine/11", build_next.as_str()),
    ] {
        let identity = version_identity(&detail, version)?;
        assert_eq!(identity.get("version"), Some(&json!(version)));
        assert_eq!(identity.get("state"), Some(&json!("ready")));
        assert_eq!(identity.get("engineFingerprint"), Some(&json!(engine)));
        assert_eq!(identity.get("buildKey"), Some(&json!(build)));
        assert_eq!(identity.get("fontManifestHash"), Some(&json!(font)));
        assert_eq!(identity.get("designRevision"), Some(&json!(design)));
        assert_eq!(identity.get("mediaManifestSha256"), Some(&json!(media)));
        assert_eq!(identity.get("proofAvailable"), Some(&json!(true)));
        assert_ne!(
            identity.get("engineFingerprint"),
            Some(&json!(ENGINE_FINGERPRINT))
        );
    }

    for (version, email, engine, build) in [
        (
            1_i32,
            "guest-v1@identity.local",
            "motion-engine/10",
            build_n.as_str(),
        ),
        (
            2_i32,
            "guest-v2@identity.local",
            "motion-engine/11",
            build_next.as_str(),
        ),
    ] {
        let token = fx.invite(prism_id, email, version).await?;
        let (status, bytes) = fx.get_public(&format!("/s/invite/{token}/motion")).await?;
        assert_eq!(status, StatusCode::OK);
        let invite: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(invite.get("version"), Some(&json!(version)));
        let identity = invite
            .get("motionIdentity")
            .ok_or("invite motionIdentity")?;
        assert_eq!(identity.get("version"), Some(&json!(version)));
        assert_eq!(identity.get("state"), Some(&json!("ready")));
        assert_eq!(identity.get("engineFingerprint"), Some(&json!(engine)));
        assert_eq!(identity.get("buildKey"), Some(&json!(build)));
    }

    // N absent while N+1 is active stays explicitly unavailable and still keeps its last proof.
    fx.set_artifact(
        prism_id,
        1,
        "unavailable",
        "motion-engine/10",
        &font,
        None,
        &design,
        None,
        Some(&poster),
    )
    .await?;
    let (status, bytes) = fx.get_member(&format!("/v1/prisms/{prism_id}")).await?;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&bytes)?;
    let unavailable = version_identity(&detail, 1)?;
    assert_eq!(unavailable.get("state"), Some(&json!("unavailable")));
    assert_eq!(
        unavailable.get("engineFingerprint"),
        Some(&json!("motion-engine/10"))
    );
    assert_eq!(unavailable.get("buildKey"), Some(&Value::Null));
    assert_eq!(unavailable.get("proofAvailable"), Some(&json!(true)));
    let still_n1 = version_identity(&detail, 2)?;
    assert_eq!(still_n1.get("state"), Some(&json!("ready")));
    assert_eq!(still_n1.get("buildKey"), Some(&json!(build_next)));
    let (status, bytes) = fx
        .get_member(&format!("/v1/prisms/{prism_id}/versions/1/motion/poster"))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, proof_bytes, "the last saved proof stays readable");

    // Rollback: restoring N's mapping recovers N while N+1's saved build stays untouched.
    fx.set_artifact(
        prism_id,
        1,
        "ready",
        "motion-engine/10",
        &font,
        Some(&media),
        &design,
        Some(&build_n),
        Some(&poster),
    )
    .await?;
    let (status, bytes) = fx.get_member(&format!("/v1/prisms/{prism_id}")).await?;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&bytes)?;
    let restored = version_identity(&detail, 1)?;
    assert_eq!(restored.get("state"), Some(&json!("ready")));
    assert_eq!(
        restored.get("engineFingerprint"),
        Some(&json!("motion-engine/10"))
    );
    assert_eq!(restored.get("buildKey"), Some(&json!(build_n)));
    let kept_next = version_identity(&detail, 2)?;
    assert_eq!(
        kept_next.get("engineFingerprint"),
        Some(&json!("motion-engine/11"))
    );
    assert_eq!(kept_next.get("buildKey"), Some(&json!(build_next)));
    let token = fx
        .invite(prism_id, "guest-v1-rollback@identity.local", 1)
        .await?;
    let (status, bytes) = fx.get_public(&format!("/s/invite/{token}/motion")).await?;
    assert_eq!(status, StatusCode::OK);
    let invite: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        invite
            .get("motionIdentity")
            .and_then(|value| value.get("engineFingerprint")),
        Some(&json!("motion-engine/10"))
    );
    Ok(())
}

#[tokio::test]
async fn legacy_identity_recovers_verified_or_is_explicitly_unavailable()
-> Result<(), Box<dyn Error>> {
    if !enter_motion_pilot_test().await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("legacy").await? else {
        return Ok(());
    };
    let font = font_manifest_hash();
    let design = motion_design_revision(None);
    let media = motion_media_manifest_sha256(&BTreeMap::new());
    let poster = "f".repeat(64);
    let proof_bytes = b"legacy-last-proof".to_vec();
    let proof_path = fx.storage_root.join(motion_poster_object_key(
        &fx.tenant.as_uuid().to_string(),
        &poster,
    ));
    if let Some(parent) = proof_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&proof_path, &proof_bytes)?;

    // Verified legacy recovery persists the recovered metadata and reports it once.
    let good = fx.create_motion().await?;
    let (body, _, _) = fx.version_data(good, 1).await?;
    let build = build_for(&body, &BTreeMap::new(), &font, &design, ENGINE_FINGERPRINT)?;
    fx.set_artifact(
        good,
        1,
        "ready",
        ENGINE_FINGERPRINT,
        "",
        None,
        "",
        Some(&build),
        Some(&poster),
    )
    .await?;
    let (status, bytes) = fx.get_member(&format!("/v1/prisms/{good}")).await?;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&bytes)?;
    let identity = version_identity(&detail, 1)?;
    assert_eq!(identity.get("state"), Some(&json!("ready")));
    assert_eq!(identity.get("legacyRecovered"), Some(&json!(true)));
    assert_eq!(identity.get("fontManifestHash"), Some(&json!(font)));
    assert_eq!(identity.get("mediaManifestSha256"), Some(&json!(media)));
    assert_eq!(identity.get("designRevision"), Some(&json!(design)));
    let (state, engine, build_key, stored_design) = fx.artifact_fields(good, 1).await?;
    assert_eq!(state, "ready");
    assert_eq!(engine, ENGINE_FINGERPRINT);
    assert_eq!(build_key.as_deref(), Some(build.as_str()));
    assert_eq!(stored_design, design);

    // Unverifiable legacy ready metadata is explicitly unavailable and preserves its proof.
    let bad = fx.create_motion().await?;
    fx.set_artifact(
        bad,
        1,
        "ready",
        ENGINE_FINGERPRINT,
        "",
        None,
        "",
        Some(&"0".repeat(64)),
        Some(&poster),
    )
    .await?;
    let (status, bytes) = fx.get_member(&format!("/v1/prisms/{bad}")).await?;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&bytes)?;
    let identity = version_identity(&detail, 1)?;
    assert_eq!(identity.get("state"), Some(&json!("unavailable")));
    assert_eq!(
        identity.get("errorCode"),
        Some(&json!("identity_unavailable"))
    );
    assert_eq!(identity.get("buildKey"), Some(&Value::Null));
    assert_eq!(identity.get("proofAvailable"), Some(&json!(true)));
    assert_eq!(
        identity.get("engineFingerprint"),
        Some(&json!(ENGINE_FINGERPRINT))
    );
    let (status, bytes) = fx
        .get_member(&format!("/v1/prisms/{bad}/versions/1/motion/poster"))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, proof_bytes);

    // Missing metadata row is explicitly unavailable, never patched with the running build.
    let missing = fx.create_motion().await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(missing)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let (status, bytes) = fx.get_member(&format!("/v1/prisms/{missing}")).await?;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&bytes)?;
    let identity = version_identity(&detail, 1)?;
    assert_eq!(identity.get("state"), Some(&json!("unavailable")));
    assert_eq!(
        identity.get("errorCode"),
        Some(&json!("identity_unavailable"))
    );
    assert_eq!(identity.get("engineFingerprint"), Some(&Value::Null));
    assert_eq!(identity.get("buildKey"), Some(&Value::Null));
    assert_eq!(identity.get("proofAvailable"), Some(&json!(false)));
    let token = fx
        .invite(missing, "guest-missing@identity.local", 1)
        .await?;
    let (status, bytes) = fx.get_public(&format!("/s/invite/{token}/motion")).await?;
    assert_eq!(status, StatusCode::OK);
    let invite: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        invite
            .get("motionIdentity")
            .and_then(|value| value.get("state")),
        Some(&json!("unavailable"))
    );
    assert_eq!(
        invite
            .get("motionIdentity")
            .and_then(|value| value.get("buildKey")),
        Some(&Value::Null)
    );
    Ok(())
}
