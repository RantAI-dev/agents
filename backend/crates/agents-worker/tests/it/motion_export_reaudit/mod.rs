//! Re-audit acceptance for worker exports: entitlements, wall-clock lease fences and historical
//! build identity (N02, N07, N09 worker checks).

use std::collections::BTreeMap;

use agents_motion::font_manifest_hash;
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256, motion_still_object_key,
};
use agents_worker::motion::{heartbeat_export, update_progress};

use super::audit::{count_mp4_files, expected_film, wait_for_marker};
use super::*;

// ---------------------------------------------------------------------------
// Re-audit acceptance: N02 entitlements, N07 wall-clock fences, N09 identity.
// ---------------------------------------------------------------------------

fn asset_scene(file_id: Uuid, source_hash: &str, bytes: usize) -> Value {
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

async fn create_scene_prism(fx: &Fx, scene: &Value) -> Result<(Uuid, String), BoxError> {
    let prism_id = Uuid::now_v7();
    let body = scene.to_string();
    let manifest = sha256_hex(body.as_bytes());
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, 'motion', 'Reaudit Worker', 1, now(), now())",
    )
    .bind(prism_id)
    .bind(fx.tenant.as_uuid())
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         VALUES ($1, $2, 'prism', $3, 'user', $4, 'edit')",
    )
    .bind(Uuid::now_v7())
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    let manifest_key = format!(
        "tenants/{}/prisms/{prism_id}/versions/1/manifest.json",
        fx.tenant
    );
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin) \
         VALUES ($1, $2, $3, 1, $4, $5, $6, NULL, 'motion.json', 'json', true, 'ok', 'person')",
    )
    .bind(Uuid::now_v7())
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(manifest_key)
    .bind(&manifest)
    .bind(&body)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((prism_id, manifest))
}

#[allow(
    clippy::too_many_arguments,
    reason = "fixture helper mirrors frozen grant columns"
)]
async fn seed_worker_version_file(
    fx: &Fx,
    prism_id: Uuid,
    asset_id: &str,
    file_id: Uuid,
    source_kind: &str,
    sha256: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_version_files \
           (tenant_id, prism_id, version, asset_id, file_id, source_kind, authorized_user_id, \
            sha256, mime, byte_size) \
         VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(asset_id)
    .bind(file_id)
    .bind(source_kind)
    .bind(fx.user.as_uuid())
    .bind(sha256)
    .bind(mime)
    .bind(i64::try_from(bytes.len())?)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn seed_worker_still(
    fx: &Fx,
    prism_id: Uuid,
    asset_id: &str,
    source_sha: &str,
    still_bytes: &[u8],
) -> Result<String, BoxError> {
    let still_sha = sha256_hex(still_bytes);
    fx.store
        .put(
            &motion_still_object_key(&fx.tenant.as_uuid().to_string(), &still_sha),
            still_bytes,
            "image/png",
        )
        .await
        .map_err(|_| "put still")?;
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_stills \
           (tenant_id, prism_id, version, asset_id, source_sha256, sha256, width, height, \
            byte_size, updated_at) \
         VALUES ($1, $2, 1, $3, $4, $5, 8, 8, $6, now())",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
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
    reason = "fixture helper mirrors saved artifact columns"
)]
async fn seed_worker_artifact(
    fx: &Fx,
    prism_id: Uuid,
    manifest: &str,
    state: &str,
    font: &str,
    media: Option<&str>,
    build: Option<&str>,
    engine: &str,
) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, font_manifest_hash, \
            normalized_media_sha256, build_key, poster_sha256, poster_width, poster_height, \
            engine_fingerprint, attempts, approved_at, updated_at) \
         VALUES ($1, $2, 1, $3, $4, $5, $6, $7, \
                 CASE WHEN $3 = 'ready' THEN 'poster-sha' ELSE NULL END, \
                 CASE WHEN $3 = 'ready' THEN 720 ELSE NULL END, \
                 CASE WHEN $3 = 'ready' THEN 405 ELSE NULL END, \
                 $8, 1, CASE WHEN $3 = 'ready' THEN now() ELSE NULL END, now())",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(state)
    .bind(manifest)
    .bind(font)
    .bind(media)
    .bind(build)
    .bind(engine)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn seed_chat_image(
    fx: &Fx,
    raw: &[u8],
    expires_in_secs: i64,
) -> Result<(Uuid, String, String), BoxError> {
    let file_id = Uuid::now_v7();
    let sha = sha256_hex(raw);
    let key = format!("tenants/{}/uploads/{file_id}/pack.png", fx.tenant.as_uuid());
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "INSERT INTO chat_attachments \
           (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, object_key, \
            expires_at) \
         VALUES ($1, $2, $3, 'pack.png', 'image/png', 'image', $4, $5, $6, \
                 now() + make_interval(secs => $7))",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(fx.user.as_uuid())
    .bind(i64::try_from(raw.len())?)
    .bind(&sha)
    .bind(&key)
    .bind(expires_in_secs)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((file_id, sha, key))
}

async fn set_worker_chat_expiry(fx: &Fx, file_id: Uuid, expired: bool) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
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

struct AudioSeed {
    project_id: Uuid,
    file_id: Uuid,
    object_key: String,
    size: i64,
    config: String,
}

async fn create_extra_user(fx: &Fx, label: &str) -> Result<UserId, BoxError> {
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user.as_uuid())
        .bind(format!("{label}-{}@reaudit.local", user.as_uuid().simple()))
        .bind(label)
        .execute(fx.migrator.raw_pool())
        .await?;
    Ok(user)
}

async fn seed_project_audio(
    fx: &Fx,
    project_owner: UserId,
    shared_to: UserId,
    raw: &[u8],
) -> Result<AudioSeed, BoxError> {
    let project_id = Uuid::now_v7();
    let file_id = Uuid::now_v7();
    let key = format!(
        "tenants/{}/projects/{project_id}/files/{file_id}/bed.wav",
        fx.tenant.as_uuid()
    );
    fx.store
        .put(&key, raw, "audio/wav")
        .await
        .map_err(|_| "put audio")?;
    let size = i64::try_from(raw.len())?;
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(project_owner)).await?;
    sqlx::query(
        "INSERT INTO projects (id, tenant_id, owner_user_id, name, created_at, updated_at) \
         VALUES ($1, $2, $3, 'Worker audio', now(), now())",
    )
    .bind(project_id)
    .bind(fx.tenant.as_uuid())
    .bind(project_owner.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         VALUES ($1, $2, 'project', $3, 'user', $4, 'view')",
    )
    .bind(Uuid::now_v7())
    .bind(fx.tenant.as_uuid())
    .bind(project_id)
    .bind(shared_to.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO project_files \
           (id, tenant_id, project_id, filename, content_type, size_bytes, object_key, \
            uploaded_by_user_id, source_kind) \
         VALUES ($1, $2, $3, 'bed.wav', 'audio/wav', $4, $5, $6, 'file')",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(project_id)
    .bind(size)
    .bind(&key)
    .bind(project_owner.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(AudioSeed {
        project_id,
        file_id,
        config: format!("object:{key}:{size}"),
        object_key: key,
        size,
    })
}

async fn set_project_grant(
    fx: &Fx,
    project_id: Uuid,
    user: UserId,
    present: bool,
) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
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

async fn attach_audio(fx: &Fx, job: Uuid, audio: &AudioSeed) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET audio_config = $3, audio_object_key = $4, audio_mime = 'audio/wav', \
             audio_byte_size = $5, audio_sha256 = NULL, audio_file_id = $6, \
             audio_source_kind = 'project_file', audio_authorized_user_id = $7 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .bind(&audio.config)
    .bind(&audio.object_key)
    .bind(audio.size)
    .bind(audio.file_id)
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

fn worker_build(
    body: &str,
    _scene: &Value,
    still_hashes: &BTreeMap<String, String>,
    engine: &str,
) -> Result<String, BoxError> {
    let typed = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })?;
    Ok(motion_build_key(
        body.as_bytes(),
        &typed.assets,
        still_hashes,
        &font_manifest_hash(),
        &motion_design_revision(None),
        engine,
    ))
}

async fn seed_asset_export(
    fx: &Fx,
    engine: &str,
) -> Result<(Uuid, Uuid, String, String, AudioSeed), BoxError> {
    let image_raw = b"worker-source-image";
    let (image_id, image_sha, _) = seed_chat_image(fx, image_raw, 3600).await?;
    let scene = asset_scene(image_id, &image_sha, image_raw.len());
    let (prism_id, manifest) = create_scene_prism(fx, &scene).await?;
    seed_worker_version_file(
        fx,
        prism_id,
        "pack",
        image_id,
        "chat_attachment",
        &image_sha,
        "image/png",
        image_raw,
    )
    .await?;
    let still_sha =
        seed_worker_still(fx, prism_id, "pack", &image_sha, b"worker-normalized-still").await?;
    let mut still_hashes = BTreeMap::new();
    still_hashes.insert("pack".to_owned(), still_sha);
    let body = scene.to_string();
    let build = worker_build(&body, &scene, &still_hashes, engine)?;
    let media = motion_media_manifest_sha256(&still_hashes);
    seed_worker_artifact(
        fx,
        prism_id,
        &manifest,
        "ready",
        &font_manifest_hash(),
        Some(&media),
        Some(&build),
        engine,
    )
    .await?;
    let owner = create_extra_user(fx, "audio-owner").await?;
    let audio = seed_project_audio(fx, owner, fx.user, b"worker-raw-audio").await?;
    Ok((prism_id, image_id, manifest, build, audio))
}

pub(super) async fn seed_ready_source_artifact(
    fx: &Fx,
    prism_id: Uuid,
    manifest: &str,
    build: &str,
) -> Result<(), BoxError> {
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&BTreeMap::new());
    seed_worker_artifact(
        fx,
        prism_id,
        manifest,
        "ready",
        &font,
        Some(&media),
        Some(build),
        ENGINE_FINGERPRINT,
    )
    .await
}

mod access;
mod identity;
mod leases;
mod missing_artifact;
