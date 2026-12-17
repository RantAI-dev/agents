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

#[tokio::test]
async fn revoked_motion_inputs_stop_export_and_delivery() -> Result<(), BoxError> {
    let Some(stub_dir) = enter_stub_env(
        "revoked_motion_inputs_stop_export_and_delivery",
        &[("MOTION_EXPORT_TEST_PAUSE_STAGE", "upload")],
    )
    .await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n02-worker", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, image_id, manifest, build, audio) =
        seed_asset_export(&fx, ENGINE_FINGERPRINT).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    attach_audio(&fx, job, &audio).await?;

    // Expired image grant stops load before the renderer is invoked.
    set_worker_chat_expiry(&fx, image_id, true).await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed), "expired image load");
    let row = fx.export(job).await?.ok_or("failed image row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert_eq!(row.error_reason.as_deref(), Some("asset_unavailable"));
    assert_eq!(fx.invocations(), 0, "expired image invoked renderer");
    assert_eq!(fx.usage_count(job).await?, 0);
    set_worker_chat_expiry(&fx, image_id, false).await?;

    // Removed project grant stops audio load before rendering.
    let audio_job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    attach_audio(&fx, audio_job, &audio).await?;
    set_project_grant(&fx, audio.project_id, fx.user, false).await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed), "revoked audio load");
    let row = fx
        .export(audio_job)
        .await?
        .ok_or("failed audio row missing")?;
    assert_eq!(row.error_reason.as_deref(), Some("asset_unavailable"));
    assert_eq!(fx.invocations(), 0, "revoked audio invoked renderer");
    assert_eq!(fx.usage_count(audio_job).await?, 0);
    set_project_grant(&fx, audio.project_id, fx.user, true).await?;

    // Revocation during upload/publish: freeze upload; revoke audio and image while paused.
    let pause_dir = PathBuf::from(std::env::var("MOTION_EXPORT_TEST_PAUSE_DIR")?);
    // Audio revoked at publish.
    let upload_job = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    attach_audio(&fx, upload_job, &audio).await?;
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    wait_for_marker(&pause_dir.join("upload.reached")).await?;
    set_project_grant(&fx, audio.project_id, fx.user, false).await?;
    tokio::fs::write(pause_dir.join("upload.release"), b"1").await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "audio upload revocation timed out")???;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "audio revoked at upload"
    );
    let row = fx.export(upload_job).await?.ok_or("upload row missing")?;
    assert_eq!(row.status, "failed");
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.usage_count(upload_job).await?, 0);
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(
        count_mp4_files(&fx.storage_root),
        0,
        "revoked upload left bytes"
    );
    set_project_grant(&fx, audio.project_id, fx.user, true).await?;
    tokio::fs::remove_file(pause_dir.join("upload.reached")).await?;
    tokio::fs::remove_file(pause_dir.join("upload.release")).await?;

    // Image revoked at publish (use a fresh artifact-consistent logical job).
    let image_job = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    wait_for_marker(&pause_dir.join("upload.reached")).await?;
    set_worker_chat_expiry(&fx, image_id, true).await?;
    tokio::fs::write(pause_dir.join("upload.release"), b"1").await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "image upload revocation timed out")???;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "image revoked at upload"
    );
    let row = fx
        .export(image_job)
        .await?
        .ok_or("image upload row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(fx.usage_count(image_job).await?, 0);
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(
        count_mp4_files(&fx.storage_root),
        0,
        "revoked image left bytes"
    );
    set_worker_chat_expiry(&fx, image_id, false).await?;

    // Positive control: authorized owner gets identical verified bytes with audio.
    let positive = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    attach_audio(&fx, positive, &audio).await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Succeeded),
        "positive audio export"
    );
    let row = fx.export(positive).await?.ok_or("positive row missing")?;
    assert_eq!(row.status, "succeeded");
    let key = row
        .output_object_key
        .as_deref()
        .ok_or("positive key missing")?;
    let bytes = fx
        .store
        .get(key)
        .await
        .map_err(|_| "read positive output")?;
    assert_eq!(bytes, expected_film());
    assert_eq!(fx.usage_count(positive).await?, 1);
    Ok(())
}

#[tokio::test]
async fn lease_expires_while_publication_waits() -> Result<(), BoxError> {
    let Some(stub_dir) = enter_stub("lease_expires_while_publication_waits").await? else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n07-publish-stall", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let claim_a = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("claim A missing")?;
    let film = expected_film();
    let sha = sha256_hex(&film);
    let key_a = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &job.to_string(),
        &claim_a.lease_token.to_string(),
        &sha,
    );
    fx.store
        .put(&key_a, &film, "video/mp4")
        .await
        .map_err(|_| "put A")?;
    fx.set_staging(claim_a.lease_token, Some(&key_a), "uploading")
        .await?;
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET lease_expires_at = clock_timestamp() + interval '250 milliseconds' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let mut hold = fx.maint.begin_tenant(fx.tenant, None).await?;
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .fetch_optional(hold.conn())
    .await?;
    assert!(locked.is_some(), "hold lock on export row");
    let report = VerifiedReport {
        sanitized: json!({"verified": true}),
        render_ms: 12,
        duration_ms: 3_000,
        peak_rss_bytes: Some(1024),
    };
    let pool = fx.maint.clone();
    let claim_task = claim_a.clone();
    let key_task = key_a.clone();
    let sha_task = sha.clone();
    let len = i64::try_from(film.len())?;
    let report_task = report.clone();
    let handle = tokio::spawn(async move {
        complete_motion_export_success(&pool, &claim_task, &key_task, &sha_task, len, &report_task)
            .await
    });
    tokio::time::sleep(Duration::from_millis(420)).await;
    hold.commit().await?;
    let wrote = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "stalled publication timed out")???;
    assert!(!wrote, "attempt A published after its lease expired");
    let row = fx.export(job).await?.ok_or("row after A missing")?;
    assert_eq!(row.status, "running");
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);

    // B reclaims, renders identical bytes and publishes; only B survives with one debit.
    let claim_b = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("claim B missing")?;
    assert_eq!(claim_b.attempts, 2);
    let outcome = process_claimed_motion_export(&fx.maint, &fx.store, claim_b).await?;
    assert_eq!(outcome, ExportOutcome::Succeeded);
    let row = fx.export(job).await?.ok_or("published row missing")?;
    let key_b = row.output_object_key.clone().ok_or("B key missing")?;
    assert_ne!(key_a, key_b);
    let bytes = fx.store.get(&key_b).await.map_err(|_| "read B")?;
    assert_eq!(bytes, film);
    assert_eq!(fx.usage_count(job).await?, 1);

    // A finishes late again: fenced write refuses, loser cleanup removes only A's key.
    let late = complete_motion_export_success(
        &fx.maint,
        &claim_a,
        &key_a,
        &sha,
        i64::try_from(film.len())?,
        &report,
    )
    .await?;
    assert!(!late, "late A overwrote B");
    assert_eq!(fx.usage_count(job).await?, 1);
    assert_eq!(
        fx.export(job)
            .await?
            .and_then(|r| r.output_object_key)
            .as_deref(),
        Some(key_b.as_str())
    );
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    let keys = fx.deletion_keys().await?;
    assert!(keys.contains(&key_a), "loser key not queued: {keys:?}");
    assert!(!keys.contains(&key_b), "winner key queued");
    Ok(())
}

#[tokio::test]
async fn stalled_lease_fences_heartbeat_progress_and_failure() -> Result<(), BoxError> {
    let Some(stub_dir) = enter_stub("stalled_lease_fences_heartbeat_progress_and_failure").await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n07-fences", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let claim = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("claim missing")?;
    assert_eq!(claim.id, job);

    // Heartbeat stall: row lock crosses lease expiry; renewal must fail on wall clock.
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET lease_expires_at = clock_timestamp() + interval '200 milliseconds' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(claim.id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let mut hold = fx.maint.begin_tenant(fx.tenant, None).await?;
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(fx.tenant.as_uuid())
    .bind(claim.id)
    .fetch_optional(hold.conn())
    .await?;
    assert!(locked.is_some());
    let pool = fx.maint.clone();
    let claim_hb = claim.clone();
    let heartbeat =
        tokio::spawn(
            async move { agents_worker::motion::heartbeat_export(&pool, &claim_hb).await },
        );
    tokio::time::sleep(Duration::from_millis(340)).await;
    hold.commit().await?;
    let renewed = tokio::time::timeout(Duration::from_secs(5), heartbeat)
        .await
        .map_err(|_| "heartbeat wait timed out")???;
    assert!(!renewed, "stalled heartbeat renewed an expired lease");
    let row = fx.export(job).await?.ok_or("row missing")?;
    assert_eq!(row.status, "running");
    assert_eq!(row.attempts, 1);

    // Positive heartbeat control renews a live lease.
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET lease_expires_at = clock_timestamp() + interval '2 minutes' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(claim.id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    assert!(
        heartbeat_export(&fx.maint, &claim).await?,
        "live heartbeat renewal failed"
    );

    // Progress stall: row lock crosses expiry; stage/completed must not advance.
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET lease_expires_at = clock_timestamp() + interval '200 milliseconds' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(claim.id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let mut hold = fx.maint.begin_tenant(fx.tenant, None).await?;
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(fx.tenant.as_uuid())
    .bind(claim.id)
    .fetch_optional(hold.conn())
    .await?;
    assert!(locked.is_some());
    let pool = fx.maint.clone();
    let claim_progress = claim.clone();
    let progress = tokio::spawn(async move {
        update_progress(&pool, &claim_progress, "rendering", 42).await;
    });
    tokio::time::sleep(Duration::from_millis(340)).await;
    hold.commit().await?;
    tokio::time::timeout(Duration::from_secs(5), progress)
        .await
        .map_err(|_| "progress wait timed out")??;
    let row = fx.export(job).await?.ok_or("row missing")?;
    assert_eq!(row.stage.as_deref(), Some("preparing"));
    let completed: i32 = {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        let value: i32 = sqlx::query_scalar(
            "SELECT completed_frames FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        value
    };
    assert_eq!(completed, 0, "stalled progress advanced");

    // Positive progress control applies on a live lease.
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET lease_expires_at = clock_timestamp() + interval '2 minutes' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    update_progress(&fx.maint, &claim, "rendering", 42).await;
    let row = fx.export(job).await?.ok_or("row missing")?;
    assert_eq!(row.stage.as_deref(), Some("rendering"));
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, lease_token = NULL, \
                 lease_expires_at = NULL, completed_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Failure fence: child fails while a held row lock crosses lease expiry.
    let failing = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    fx.touch("fail_next")?;
    fx.touch("pause")?;
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    let pid_path = fx.stub_dir.join("child.pid");
    for _ in 0..300 {
        if pid_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(pid_path.exists(), "stub child did not start");
    let mut hold = fx.maint.begin_tenant(fx.tenant, None).await?;
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(fx.tenant.as_uuid())
    .bind(failing)
    .fetch_optional(hold.conn())
    .await?;
    assert!(locked.is_some());
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET lease_expires_at = clock_timestamp() + interval '250 milliseconds' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(failing)
    .execute(hold.conn())
    .await?;
    tokio::fs::write(fx.stub_dir.join("release"), b"1").await?;
    tokio::time::sleep(Duration::from_millis(450)).await;
    hold.commit().await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "stalled failure timed out")???;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Superseded),
        "stalled failure outcome"
    );
    let row = fx.export(failing).await?.ok_or("failing row missing")?;
    assert_eq!(row.status, "running", "stalled failure wrote past expiry");
    assert_eq!(fx.usage_count(failing).await?, 0);
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, lease_token = NULL, \
                 lease_expires_at = NULL, completed_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(failing)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    tokio::fs::remove_file(fx.stub_dir.join("release")).await?;
    tokio::fs::remove_file(fx.stub_dir.join("pause")).await?;

    // Positive failure control: a live retryable failure requeues.
    let positive = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    fx.touch("fail_next")?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Retried));
    let row = fx.export(positive).await?.ok_or("positive row missing")?;
    assert_eq!(row.status, "queued");
    Ok(())
}

#[tokio::test]
async fn unavailable_cut_never_uses_running_build() -> Result<(), BoxError> {
    let Some(stub_dir) = enter_stub("unavailable_cut_never_uses_running_build").await? else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n09-worker", stub_dir).await? else {
        return Ok(());
    };
    let frames = 90;
    let (prism_id, manifest, build) = fx.create_prism(frames).await?;
    for state in ["unavailable", "failed", "pending", "rendering"] {
        {
            let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
            sqlx::query(
                "DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2",
            )
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        seed_worker_artifact(
            &fx,
            prism_id,
            &manifest,
            state,
            &font_manifest_hash(),
            Some(&motion_media_manifest_sha256(&BTreeMap::new())),
            Some(&build),
            ENGINE_FINGERPRINT,
        )
        .await?;
        let job = fx
            .seed_export(
                prism_id,
                &manifest,
                &build,
                "proof720",
                i32::try_from(frames)?,
                "queued",
                0,
                None,
            )
            .await?;
        let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
        assert_eq!(outcome, Some(ExportOutcome::Failed), "{state} fallback");
        let row = fx.export(job).await?.ok_or("failed row missing")?;
        assert_eq!(row.status, "failed", "{state}");
        assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
        assert_eq!(fx.invocations(), 0, "{state} invoked renderer");
        assert_eq!(fx.usage_count(job).await?, 0);
    }

    // Legacy ready metadata recovers only when its build key verifies; otherwise refused.
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let empty_media = motion_media_manifest_sha256(&BTreeMap::new());
    seed_worker_artifact(
        &fx,
        prism_id,
        &manifest,
        "ready",
        "",
        None,
        Some(&build),
        ENGINE_FINGERPRINT,
    )
    .await?;
    let legacy_job = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "proof720",
            i32::try_from(frames)?,
            "queued",
            0,
            None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded), "legacy recovery");
    assert_eq!(fx.usage_count(legacy_job).await?, 1);
    let _ = empty_media;
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query("UPDATE prism_motion_artifacts SET build_key = $3 WHERE tenant_id = $1 AND prism_id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .bind("f".repeat(64))
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let bad_job = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            i32::try_from(frames)?,
            "queued",
            0,
            None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed), "unverified legacy");
    assert_eq!(fx.usage_count(bad_job).await?, 0);

    // A missing image artifact still fails closed, then succeeds once restored.
    let (asset_prism, manifest2, build2, _still_sha) = {
        let image_raw = b"missing-image-source";
        let (image_id, image_sha, _) = seed_chat_image(&fx, image_raw, 3600).await?;
        let scene = asset_scene(image_id, &image_sha, image_raw.len());
        let (prism, manifest) = create_scene_prism(&fx, &scene).await?;
        seed_worker_version_file(
            &fx,
            prism,
            "pack",
            image_id,
            "chat_attachment",
            &image_sha,
            "image/png",
            image_raw,
        )
        .await?;
        let still_bytes = b"missing-image-still";
        let still_sha = seed_worker_still(&fx, prism, "pack", &image_sha, still_bytes).await?;
        let mut still_hashes = BTreeMap::new();
        still_hashes.insert("pack".to_owned(), still_sha.clone());
        let body = scene.to_string();
        let build = worker_build(&body, &scene, &still_hashes, ENGINE_FINGERPRINT)?;
        let media = motion_media_manifest_sha256(&still_hashes);
        seed_worker_artifact(
            &fx,
            prism,
            &manifest,
            "ready",
            &font_manifest_hash(),
            Some(&media),
            Some(&build),
            ENGINE_FINGERPRINT,
        )
        .await?;
        // Remove stored still to simulate an unavailable image.
        let still_key = motion_still_object_key(&fx.tenant.as_uuid().to_string(), &still_sha);
        std::fs::remove_file(fx.storage_root.join(&still_key))?;
        let missing = fx
            .seed_export(
                prism,
                &manifest,
                &build,
                "proof720",
                i32::try_from(frames)?,
                "queued",
                0,
                None,
            )
            .await?;
        let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
        assert_eq!(outcome, Some(ExportOutcome::Failed), "missing image");
        assert_eq!(fx.usage_count(missing).await?, 0);
        fx.store
            .put(&still_key, still_bytes, "image/png")
            .await
            .map_err(|_| "restore still")?;
        (prism, manifest, build, still_sha)
    };
    let restored = fx
        .seed_export(
            asset_prism,
            &manifest2,
            &build2,
            "proof720",
            i32::try_from(frames)?,
            "queued",
            0,
            None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded), "restored image");
    assert_eq!(fx.usage_count(restored).await?, 1);
    Ok(())
}

#[tokio::test]
async fn historical_saved_engine_exports_with_saved_identity() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n09-historical", PathBuf::new()).await? else {
        return Ok(());
    };
    let scene = scene(90);
    let (prism_id, manifest) = {
        let body = scene.to_string();
        let manifest = sha256_hex(body.as_bytes());
        let prism_id = Uuid::now_v7();
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'motion', 'Historical', 1, now(), now())",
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
        (prism_id, manifest)
    };
    let body_text = scene.to_string();
    let typed = validate_scene(body_text.as_bytes(), ValidateOptions { max_schema: 2 })?;
    let still_hashes = BTreeMap::new();
    let retained_engine = "motion-engine/retained-n";
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&still_hashes);
    let retained_build = motion_build_key(
        body_text.as_bytes(),
        &typed.assets,
        &still_hashes,
        &font,
        &motion_design_revision(None),
        retained_engine,
    );
    seed_worker_artifact(
        &fx,
        prism_id,
        &manifest,
        "ready",
        &font,
        Some(&media),
        Some(&retained_build),
        retained_engine,
    )
    .await?;
    // A claim naming the running engine cannot use a retained historical artifact at load.
    let wrong_load = fx
        .seed_export(
            prism_id,
            &manifest,
            &retained_build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed));
    let row = fx
        .export(wrong_load)
        .await?
        .ok_or("wrong load row missing")?;
    assert_eq!(row.error_reason.as_deref(), Some("motion_invalid"));
    assert_eq!(fx.usage_count(wrong_load).await?, 0);

    // Publication rechecks the saved engine and version eligibility under the live claim.
    let wrong_commit = fx
        .seed_export(
            prism_id,
            &manifest,
            &retained_build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let bad_claim = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("wrong claim missing")?;
    assert_eq!(bad_claim.id, wrong_commit);
    let film = expected_film();
    let sha = sha256_hex(&film);
    let bad_key = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &wrong_commit.to_string(),
        &bad_claim.lease_token.to_string(),
        &sha,
    );
    fx.store
        .put(&bad_key, &film, "video/mp4")
        .await
        .map_err(|_| "put wrong output")?;
    fx.set_staging(bad_claim.lease_token, Some(&bad_key), "uploading")
        .await?;
    let report = VerifiedReport {
        sanitized: json!({"verified": true}),
        render_ms: 10,
        duration_ms: 3_000,
        peak_rss_bytes: Some(1024),
    };
    let wrote = complete_motion_export_success(
        &fx.maint,
        &bad_claim,
        &bad_key,
        &sha,
        i64::try_from(film.len())?,
        &report,
    )
    .await?;
    assert!(!wrote, "commit accepted a mismatched engine");
    assert_eq!(fx.usage_count(wrong_commit).await?, 0);
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, lease_token = NULL, \
                 lease_expires_at = NULL, completed_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(wrong_commit)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let pending_commit = fx
        .seed_export(
            prism_id,
            &manifest,
            &retained_build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET engine_fingerprint = $3 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(pending_commit)
        .bind(retained_engine)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let pending_claim = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("pending claim missing")?;
    assert_eq!(pending_claim.id, pending_commit);
    let pending_key = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &pending_commit.to_string(),
        &pending_claim.lease_token.to_string(),
        &sha,
    );
    fx.store
        .put(&pending_key, &film, "video/mp4")
        .await
        .map_err(|_| "put pending output")?;
    fx.set_staging(pending_claim.lease_token, Some(&pending_key), "uploading")
        .await?;
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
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
    let wrote = complete_motion_export_success(
        &fx.maint,
        &pending_claim,
        &pending_key,
        &sha,
        i64::try_from(film.len())?,
        &report,
    )
    .await?;
    assert!(!wrote, "commit accepted an ineligible version");
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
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
    let wrote = complete_motion_export_success(
        &fx.maint,
        &pending_claim,
        &pending_key,
        &sha,
        i64::try_from(film.len())?,
        &report,
    )
    .await?;
    assert!(wrote, "eligible historical commit refused");
    assert_eq!(fx.usage_count(pending_commit).await?, 1);

    let job = fx
        .seed_export(
            prism_id,
            &manifest,
            &retained_build,
            "proof720",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET engine_fingerprint = $3 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .bind(retained_engine)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let claim = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("historical claim missing")?;
    assert_eq!(claim.engine_fingerprint, retained_engine);
    let key = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &job.to_string(),
        &claim.lease_token.to_string(),
        &sha,
    );
    fx.store
        .put(&key, &film, "video/mp4")
        .await
        .map_err(|_| "put historical output")?;
    fx.set_staging(claim.lease_token, Some(&key), "uploading")
        .await?;
    let published = complete_motion_export_success(
        &fx.maint,
        &claim,
        &key,
        &sha,
        i64::try_from(film.len())?,
        &report,
    )
    .await?;
    assert!(published, "saved historical build did not publish");
    let row = fx.export(job).await?.ok_or("historical row missing")?;
    assert_eq!(row.status, "succeeded");
    let stored_engine: String = {
        let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
        let value: String = sqlx::query_scalar(
            "SELECT engine_fingerprint FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        value
    };
    assert_eq!(stored_engine, retained_engine);
    assert_eq!(fx.usage_count(job).await?, 1);
    Ok(())
}
