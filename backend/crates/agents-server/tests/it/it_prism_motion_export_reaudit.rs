//! Re-audit acceptance: export entitlements, regeneration and integrity, authorized replay and
//! persisted historical build identity (N02, N03 export, N07, N09 server identity).

use std::collections::BTreeMap;
use std::error::Error;

use agents_db::DbPool;
use agents_kernel::UserId;
use agents_motion::{ENGINE_FINGERPRINT, ValidateOptions, font_manifest_hash, validate_scene};
use agents_prism::{
    motion_build_key, motion_design_revision, motion_export_object_key,
    motion_media_manifest_sha256, motion_still_object_key,
};
use agents_worker::motion::{
    MotionExportClaim, VerifiedReport, claim_motion_export, complete_motion_export_success,
};
use axum::http::{Method, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::it_prism_motion_exports::{Fx, job_body, sha256_hex};

type BoxError = Box<dyn Error>;

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn plain_scene() -> Value {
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

fn image_scene(file_id: Uuid, source_hash: &str, bytes: usize) -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack", "fileId": file_id.to_string(),
            "hash": format!("sha256:{source_hash}"), "mime": "image/png",
            "bytes": bytes, "width": 8, "height": 8
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "photo", "type": "image", "name": "Photo", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [100, 100, 200, 200],
                "asset": "pack"
            }, {
                "id": "dot", "type": "shape", "name": "Dot", "z": 2,
                "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    })
}

async fn connect_maint() -> Result<Option<DbPool>, BoxError> {
    let Ok(url) = std::env::var("MAINTENANCE_DATABASE_URL") else {
        return Ok(None);
    };
    Ok(Some(DbPool::connect(&url, 4).await?))
}

async fn create_prism_with_scene(
    fx: &Fx,
    scene: &Value,
    versions: i32,
) -> Result<(Uuid, String), BoxError> {
    let prism_id = Uuid::now_v7();
    let body = scene.to_string();
    let manifest = sha256_hex(body.as_bytes());
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, 'motion', 'Reaudit Film', $4, now(), now())",
    )
    .bind(prism_id)
    .bind(fx.tenant.as_uuid())
    .bind(fx.owner.as_uuid())
    .bind(versions)
    .execute(tx.conn())
    .await?;
    for version in 1..=versions {
        let manifest_key = format!(
            "tenants/{}/prisms/{prism_id}/versions/{version}/manifest.json",
            fx.tenant
        );
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, design_snapshot_json, entry_file, language, saved_by_person, \
                validation_status, origin) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 'motion.json', 'json', true, 'ok', 'person')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(manifest_key)
        .bind(&manifest)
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
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(fx.owner.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((prism_id, manifest))
}

async fn add_version(fx: &Fx, prism_id: Uuid, version: i32, scene: &Value) -> Result<(), BoxError> {
    let body = scene.to_string();
    let manifest = sha256_hex(body.as_bytes());
    let manifest_key = format!(
        "tenants/{}/prisms/{prism_id}/versions/{version}/manifest.json",
        fx.tenant
    );
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
            body_content, design_snapshot_json, entry_file, language, saved_by_person, \
            validation_status, origin) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 'motion.json', 'json', true, 'ok', 'person')",
    )
    .bind(Uuid::now_v7())
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(manifest_key)
    .bind(&manifest)
    .bind(&body)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE prisms SET latest_version = $3, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_project(
    fx: &Fx,
    owner: UserId,
    shared_to: Option<UserId>,
) -> Result<Uuid, BoxError> {
    let project_id = Uuid::now_v7();
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(owner)).await?;
    sqlx::query(
        "INSERT INTO projects (id, tenant_id, owner_user_id, name, created_at, updated_at) \
         VALUES ($1, $2, $3, 'Reaudit project', now(), now())",
    )
    .bind(project_id)
    .bind(fx.tenant.as_uuid())
    .bind(owner.as_uuid())
    .execute(tx.conn())
    .await?;
    if let Some(shared) = shared_to {
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'project', $3, 'user', $4, 'view')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant.as_uuid())
        .bind(project_id)
        .bind(shared.as_uuid())
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(project_id)
}

#[allow(
    clippy::too_many_arguments,
    reason = "fixture helper mirrors stored columns"
)]
async fn insert_project_file(
    fx: &Fx,
    project_id: Uuid,
    uploader: UserId,
    file_id: Uuid,
    filename: &str,
    mime: &str,
    bytes: &[u8],
    object_key: &str,
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(uploader)).await?;
    sqlx::query(
        "INSERT INTO project_files \
           (id, tenant_id, project_id, filename, content_type, size_bytes, object_key, \
            uploaded_by_user_id, source_kind) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'file')",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(project_id)
    .bind(filename)
    .bind(mime)
    .bind(i64::try_from(bytes.len())?)
    .bind(object_key)
    .bind(uploader.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_chat_image(
    fx: &Fx,
    uploader: UserId,
    file_id: Uuid,
    bytes: &[u8],
    sha256: &str,
    object_key: &str,
    expires_in_secs: i64,
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(uploader)).await?;
    sqlx::query(
        "INSERT INTO chat_attachments \
           (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, object_key, \
            expires_at) \
         VALUES ($1, $2, $3, 'pack.png', 'image/png', 'image', $4, $5, $6, \
                 now() + make_interval(secs => $7))",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(uploader.as_uuid())
    .bind(i64::try_from(bytes.len())?)
    .bind(sha256)
    .bind(object_key)
    .bind(expires_in_secs)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_chat_audio(
    fx: &Fx,
    uploader: UserId,
    file_id: Uuid,
    bytes: &[u8],
    sha256: &str,
    object_key: &str,
    expires_in_secs: i64,
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(uploader)).await?;
    sqlx::query(
        "INSERT INTO chat_attachments \
           (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, object_key, \
            expires_at) \
         VALUES ($1, $2, $3, 'bed.wav', 'audio/wav', 'audio', $4, $5, $6, \
                 now() + make_interval(secs => $7))",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(uploader.as_uuid())
    .bind(i64::try_from(bytes.len())?)
    .bind(sha256)
    .bind(object_key)
    .bind(expires_in_secs)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn set_project_grant(
    fx: &Fx,
    project_id: Uuid,
    user: UserId,
    present: bool,
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    if present {
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'project', $3, 'user', $4, 'view') \
             ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
             DO UPDATE SET access_level = 'view'",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant.as_uuid())
        .bind(project_id)
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
    } else {
        sqlx::query(
            "DELETE FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'project' AND resource_id = $2 \
               AND principal_kind = 'user' AND principal_id = $3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(project_id)
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn set_chat_expiry(fx: &Fx, file_id: Uuid, expired: bool) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    if expired {
        sqlx::query(
            "UPDATE chat_attachments SET expires_at = now() - interval '1 hour' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(file_id)
        .execute(tx.conn())
        .await?;
    } else {
        sqlx::query(
            "UPDATE chat_attachments SET expires_at = now() + interval '1 hour' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(file_id)
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "fixture helper mirrors stored columns"
)]
async fn seed_version_file(
    fx: &Fx,
    prism_id: Uuid,
    version: i32,
    asset_id: &str,
    file_id: Uuid,
    source_kind: &str,
    authorized: UserId,
    sha256: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_version_files \
           (tenant_id, prism_id, version, asset_id, file_id, source_kind, authorized_user_id, \
            sha256, mime, byte_size) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(asset_id)
    .bind(file_id)
    .bind(source_kind)
    .bind(authorized.as_uuid())
    .bind(sha256)
    .bind(mime)
    .bind(i64::try_from(bytes.len())?)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn seed_still(
    fx: &Fx,
    prism_id: Uuid,
    version: i32,
    asset_id: &str,
    source_sha: &str,
    still_bytes: &[u8],
) -> Result<String, BoxError> {
    let still_sha = sha256_hex(still_bytes);
    fx.storage
        .put(
            &motion_still_object_key(&fx.tenant.as_uuid().to_string(), &still_sha),
            still_bytes,
            "image/png",
        )
        .await
        .map_err(|_| "store normalized still")?;
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_stills \
           (tenant_id, prism_id, version, asset_id, source_sha256, sha256, width, height, \
            byte_size, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 8, 8, $7, now())",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(asset_id)
    .bind(source_sha)
    .bind(&still_sha)
    .bind(i64::try_from(still_bytes.len())?)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(still_sha)
}

#[allow(
    clippy::too_many_arguments,
    reason = "fixture helper mirrors stored columns"
)]
async fn insert_artifact(
    fx: &Fx,
    prism_id: Uuid,
    version: i32,
    manifest: &str,
    state: &str,
    font_hash: &str,
    media_hash: Option<&str>,
    build_key: Option<&str>,
    engine: &str,
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, font_manifest_hash, \
            normalized_media_sha256, build_key, poster_sha256, poster_width, poster_height, \
            engine_fingerprint, attempts, approved_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
                 CASE WHEN $4 = 'ready' THEN 'poster-sha' ELSE NULL END, \
                 CASE WHEN $4 = 'ready' THEN 720 ELSE NULL END, \
                 CASE WHEN $4 = 'ready' THEN 405 ELSE NULL END, \
                 $9, 1, CASE WHEN $4 = 'ready' THEN now() ELSE NULL END, now())",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(state)
    .bind(manifest)
    .bind(font_hash)
    .bind(media_hash)
    .bind(build_key)
    .bind(engine)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

fn computed_build(
    body: &str,
    scene: &agents_motion::schema::Scene,
    still_hashes: &BTreeMap<String, String>,
    font_hash: &str,
    engine: &str,
) -> String {
    motion_build_key(
        body.as_bytes(),
        &scene.assets,
        still_hashes,
        font_hash,
        &motion_design_revision(None),
        engine,
    )
}

async fn count_exports(fx: &Fx, prism_id: Uuid) -> Result<i64, BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_exports WHERE tenant_id = $1 AND prism_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn active_exports(fx: &Fx) -> Result<i64, BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_exports \
         WHERE tenant_id = $1 AND status IN ('queued', 'running')",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn export_state(fx: &Fx, job: Uuid) -> Result<(String, i32, Option<String>, bool), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let row: (String, i32, Option<String>, bool) = sqlx::query_as(
        "SELECT status, cache_generation, output_object_key, output_expired_at IS NOT NULL \
         FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(row)
}

async fn request_count(fx: &Fx, job: Uuid) -> Result<i64, BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_export_requests \
         WHERE tenant_id = $1 AND export_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn usage_count(fx: &Fx, job: Uuid) -> Result<i64, BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_export_usage \
         WHERE tenant_id = $1 AND export_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn deletion_count(maint: &DbPool, fx: &Fx, key: &str) -> Result<i64, BoxError> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM object_deletions WHERE tenant_id = $1 AND object_key = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(key)
    .fetch_one(maint.raw_pool())
    .await?;
    Ok(count)
}

async fn download_bytes(
    fx: &Fx,
    token: &str,
    uri: &str,
) -> Result<(StatusCode, Vec<u8>), BoxError> {
    let response = fx.raw(Method::GET, uri, Some(token), None, None).await?;
    let status = response.status();
    let bytes = response.into_body().collect().await?.to_bytes().to_vec();
    Ok((status, bytes))
}

async fn finish_export_row(fx: &Fx, job: Uuid, output: &[u8]) -> Result<String, BoxError> {
    let sha = sha256_hex(output);
    let key = motion_export_object_key(&fx.tenant.as_uuid().to_string(), &job.to_string(), &sha);
    fx.storage
        .put(&key, output, "video/mp4")
        .await
        .map_err(|_| "put export output")?;
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET status = 'succeeded', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
             completed_frames = total_frames, output_object_key = $3, output_sha256 = $4, \
             output_bytes = $5, output_duration_ms = 3000, verification_json = '{\"verified\":true}'::jsonb, \
             expires_at = now() + interval '1 hour', completed_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status IN ('queued', 'running')",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .bind(&key)
    .bind(&sha)
    .bind(i64::try_from(output.len())?)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(key)
}

async fn insert_existing_usage(fx: &Fx, job: Uuid) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.editor)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_export_usage \
           (tenant_id, export_id, prism_id, version, profile, audio_config, manifest_sha256, \
            build_key, engine_fingerprint, render_ms, render_seconds, output_bytes) \
         SELECT tenant_id, id, prism_id, version, profile, audio_config, manifest_sha256, \
                build_key, engine_fingerprint, 111, 1, output_bytes \
         FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2 \
         ON CONFLICT DO NOTHING",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn publish_regeneration(
    fx: &Fx,
    maint: &DbPool,
    job: Uuid,
    output: &[u8],
) -> Result<(), BoxError> {
    let claim: MotionExportClaim = claim_motion_export(maint, fx.tenant)
        .await?
        .ok_or("regeneration claim missing")?;
    assert_eq!(claim.id, job);
    let sha = sha256_hex(output);
    let key = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &job.to_string(),
        &claim.lease_token.to_string(),
        &sha,
    );
    fx.storage
        .put(&key, output, "video/mp4")
        .await
        .map_err(|_| "put staging output")?;
    {
        let mut tx = maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_export_staging SET object_key = $3, state = 'uploading' \
             WHERE tenant_id = $1 AND lease_token = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(claim.lease_token)
        .bind(&key)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let report = VerifiedReport {
        sanitized: json!({"verified": true}),
        render_ms: 222,
        duration_ms: 3_000,
        peak_rss_bytes: Some(2048),
    };
    let published = complete_motion_export_success(
        maint,
        &claim,
        &key,
        &sha,
        i64::try_from(output.len())?,
        &report,
    )
    .await?;
    assert!(published, "regeneration did not publish");
    Ok(())
}

async fn run_child(test_name: &str, env: &[(&str, String)]) -> Result<(), BoxError> {
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command.args([test_name, "--nocapture"]);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "child {test_name} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn authorized_replay_survives_pause_but_not_revocation() -> Result<(), BoxError> {
    if std::env::var("MOTION_EXPORT_REPLAY_CHILD").ok().as_deref() == Some("1") {
        let Some(fx) = Fx::from_env_state().await? else {
            return Ok(());
        };
        let prism_id = Uuid::parse_str(&std::env::var("MOTION_EXPORT_CHILD_PRISM")?)?;
        let job_id = Uuid::parse_str(&std::env::var("MOTION_EXPORT_CHILD_JOB")?)?;
        let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let body = job_body("proof720");
        let (status, replay, _) = fx
            .call(
                Method::POST,
                &path,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-replay"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
        assert_eq!(
            replay.get("id").and_then(Value::as_str),
            Some(job_id.to_string().as_str())
        );
        assert_eq!(count_exports(&fx, prism_id).await?, 1);
        let (status, denied, _) = fx
            .call(
                Method::POST,
                &path,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-fresh-paused"),
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert_eq!(error_code(&denied), "motion_disabled");
        assert_eq!(count_exports(&fx, prism_id).await?, 1);
        let (status, conflict, _) = fx
            .call(
                Method::POST,
                &path,
                Some(&fx.tok_editor),
                Some(&job_body("delivery1080")),
                Some("k-replay"),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        assert_eq!(error_code(&conflict), "idempotency_conflict");
        return Ok(());
    }
    let Some(fx) = Fx::new("n03-replay").await? else {
        return Ok(());
    };
    let scene = plain_scene();
    let (prism_id, _) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body = job_body("proof720");
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-replay"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;

    let env = vec![
        ("MOTION_EXPORT_REPLAY_CHILD", "1".to_owned()),
        ("MOTION_EXPORT", "off".to_owned()),
        (
            "MOTION_EXPORT_CHILD_TENANT",
            fx.tenant.as_uuid().to_string(),
        ),
        ("MOTION_EXPORT_CHILD_OWNER", fx.owner.as_uuid().to_string()),
        (
            "MOTION_EXPORT_CHILD_EDITOR",
            fx.editor.as_uuid().to_string(),
        ),
        (
            "MOTION_EXPORT_CHILD_EDITOR2",
            fx.editor2.as_uuid().to_string(),
        ),
        (
            "MOTION_EXPORT_CHILD_VIEWER",
            fx.viewer.as_uuid().to_string(),
        ),
        (
            "MOTION_EXPORT_CHILD_DOWNLOADER",
            fx.downloader.as_uuid().to_string(),
        ),
        ("MOTION_EXPORT_CHILD_TOK_OWNER", fx.tok_owner.clone()),
        ("MOTION_EXPORT_CHILD_TOK_EDITOR", fx.tok_editor.clone()),
        ("MOTION_EXPORT_CHILD_TOK_EDITOR2", fx.tok_editor2.clone()),
        ("MOTION_EXPORT_CHILD_TOK_VIEWER", fx.tok_viewer.clone()),
        (
            "MOTION_EXPORT_CHILD_TOK_DOWNLOADER",
            fx.tok_downloader.clone(),
        ),
        (
            "MOTION_EXPORT_CHILD_STORAGE",
            fx.storage_root.to_string_lossy().into_owned(),
        ),
        ("MOTION_EXPORT_CHILD_PRISM", prism_id.to_string()),
        ("MOTION_EXPORT_CHILD_JOB", job_id.to_string()),
    ];
    run_child("authorized_replay_survives_pause_but_not_revocation", &env).await?;

    // A head that advanced after commit still replays the original authorized job.
    add_version(&fx, prism_id, 2, &scene).await?;
    let (status, replay, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-replay"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(
        replay.get("id").and_then(Value::as_str),
        Some(job_id.to_string().as_str())
    );

    // Revoking edit access or deleting the target returns no cached content.
    fx.grant(prism_id, fx.editor, "view").await?;
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-replay"),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(error_code(&denied), "permission_denied");
    assert!(!denied.to_string().contains(&job_id.to_string()));
    fx.grant(prism_id, fx.editor, "edit").await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let (status, deleted, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-replay"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{deleted}");
    assert!(!deleted.to_string().contains(&job_id.to_string()));
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("UPDATE prisms SET deleted_at = NULL WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        sqlx::query(
            "DELETE FROM prism_versions WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, erased, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-replay"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{erased}");
    assert!(!erased.to_string().contains(&job_id.to_string()));

    // Concurrent identical requests produce one row and one request.
    let (prism2, _) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism2, fx.editor, "edit").await?;
    let path2 = format!("/v1/prisms/{prism2}/versions/1/exports");
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let first = {
        let barrier = std::sync::Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = &path2;
        let body = &body;
        async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some("k-concurrent"),
                )
                .await
        }
    };
    let second = {
        let barrier = std::sync::Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = &path2;
        let body = &body;
        async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some("k-concurrent"),
                )
                .await
        }
    };
    let (a, b) = tokio::join!(first, second);
    let (status_a, value_a, _) = a?;
    let (status_b, value_b, _) = b?;
    assert_eq!(status_a, StatusCode::ACCEPTED, "{value_a}");
    assert_eq!(status_b, StatusCode::ACCEPTED, "{value_b}");
    assert_eq!(value_a.get("id"), value_b.get("id"));
    let concurrent_id: Uuid = serde_json::from_value(value_a.get("id").cloned().ok_or("id")?)?;
    assert_eq!(count_exports(&fx, prism2).await?, 1);
    assert_eq!(request_count(&fx, concurrent_id).await?, 1);
    Ok(())
}

mod access;
mod identity;
mod regeneration;
