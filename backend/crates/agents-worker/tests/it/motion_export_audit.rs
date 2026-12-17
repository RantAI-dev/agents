//! F11/F12/F13/F18 export hardening regressions in their own module.
use super::*;

// ---------------------------------------------------------------------------
// F11/F12/F13/F18 export hardening regressions
// ---------------------------------------------------------------------------

pub(super) fn expected_film() -> Vec<u8> {
    b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom".to_vec()
}

pub(super) async fn wait_for_marker(path: &Path) -> Result<(), BoxError> {
    for _ in 0..600 {
        if path.exists() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("stage marker {} never appeared", path.display()).into())
}

pub(super) fn count_mp4_files(root: &Path) -> usize {
    let mut count = 0;
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            count += count_mp4_files(&path);
        } else if path.extension().and_then(std::ffi::OsStr::to_str) == Some("mp4") {
            count += 1;
        }
    }
    count
}

impl Fx {
    async fn staging_rows(
        &self,
        export_id: Uuid,
    ) -> Result<Vec<(Uuid, Option<String>, String)>, BoxError> {
        let mut tx = self.maint.begin_tenant(self.tenant, None).await?;
        let rows = sqlx::query_as(
            "SELECT lease_token, object_key, state FROM prism_motion_export_staging \
             WHERE tenant_id = $1 AND export_id = $2 ORDER BY created_at, lease_token",
        )
        .bind(self.tenant.as_uuid())
        .bind(export_id)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub(super) async fn set_staging(
        &self,
        lease_token: Uuid,
        key: Option<&str>,
        state: &str,
    ) -> Result<(), BoxError> {
        let mut tx = self.maint.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_export_staging \
             SET object_key = $3, state = $4, updated_at = now() \
             WHERE tenant_id = $1 AND lease_token = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(lease_token)
        .bind(key)
        .bind(state)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn expire_lease(&self, export_id: Uuid) -> Result<(), BoxError> {
        let mut tx = self.maint.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET lease_expires_at = now() - INTERVAL '1 minute' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(export_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_access_level(&self, prism_id: Uuid, level: &str) -> Result<(), BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "UPDATE resource_grants SET access_level = $4 \
             WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
               AND principal_kind = 'user' AND principal_id = $3",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.user.as_uuid())
        .bind(level)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn cancel_export(&self, export_id: Uuid) -> Result<(), BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, \
                 lease_token = NULL, lease_expires_at = NULL, completed_at = now(), updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(export_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn assign_store_id(&self, key: &str) -> Result<Uuid, BoxError> {
        let existing: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT store_id FROM object_deletions \
             WHERE tenant_id = $1 AND object_key = $2 LIMIT 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(key)
        .fetch_optional(self.maint.raw_pool())
        .await?;
        if let Some(Some(id)) = existing {
            return Ok(id);
        }
        let id = Uuid::now_v7();
        sqlx::query(
            "UPDATE object_deletions SET store_id = $2 \
             WHERE tenant_id = $1 AND object_key = $3 AND store_id IS NULL",
        )
        .bind(self.tenant.as_uuid())
        .bind(id)
        .bind(key)
        .execute(self.migrator.raw_pool())
        .await?;
        Ok(id)
    }
}

async fn authorized_success(
    fx: &Fx,
    prism_id: Uuid,
    manifest: &str,
    build: &str,
) -> Result<Uuid, BoxError> {
    let job = fx
        .seed_export(
            prism_id,
            manifest,
            build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded));
    let row = fx.export(job).await?.ok_or("success row missing")?;
    assert_eq!(row.status, "succeeded");
    let key = row
        .output_object_key
        .as_deref()
        .ok_or("success output key missing")?;
    let bytes = fx
        .store
        .get(key)
        .await
        .map_err(|_| "download stored bytes")?;
    let expected = expected_film();
    assert_eq!(bytes, expected, "authorized download bytes differ");
    assert_eq!(
        row.output_sha256.as_deref(),
        Some(sha256_hex(&expected).as_str())
    );
    assert_eq!(fx.usage_count(job).await?, 1);
    Ok(job)
}

#[tokio::test]
async fn motion_export_two_attempts_same_hash_publish_and_clean_only_loser() -> Result<(), BoxError>
{
    let Some(stub_dir) =
        enter_stub("motion_export_two_attempts_same_hash_publish_and_clean_only_loser").await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new("two-attempts", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let expected = expected_film();
    let sha = sha256_hex(&expected);

    // Attempt A uploads the same bytes at the barrier and then stalls past its lease.
    let claim_a = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("claim A missing")?;
    let key_a = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &job.to_string(),
        &claim_a.lease_token.to_string(),
        &sha,
    );
    fx.store
        .put(&key_a, &expected, "video/mp4")
        .await
        .map_err(|_| "put attempt A")?;
    fx.set_staging(claim_a.lease_token, Some(&key_a), "uploading")
        .await?;
    fx.expire_lease(job).await?;

    // Attempt B reclaims the expired lease, renders identical bytes and publishes its own key.
    let claim_b = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("claim B missing")?;
    assert_eq!(claim_b.attempts, 2);
    let outcome = process_claimed_motion_export(&fx.maint, &fx.store, claim_b).await?;
    assert_eq!(outcome, ExportOutcome::Succeeded);
    let row = fx.export(job).await?.ok_or("published row missing")?;
    let key_b = row
        .output_object_key
        .clone()
        .ok_or("published key missing")?;
    assert_ne!(key_a, key_b, "attempts must stage under distinct keys");
    let published = fx
        .store
        .get(&key_b)
        .await
        .map_err(|_| "download published")?;
    assert_eq!(published, expected, "published download bytes differ");
    assert_eq!(row.output_sha256.as_deref(), Some(sha.as_str()));
    assert_eq!(fx.usage_count(job).await?, 1);

    // Attempt A wakes after B published: the live fence refuses it without touching B's bytes.
    let report = VerifiedReport {
        sanitized: json!({"verified": true}),
        render_ms: 10,
        duration_ms: 3_000,
        peak_rss_bytes: Some(1024),
    };
    let wrote = complete_motion_export_success(
        &fx.maint,
        &claim_a,
        &key_a,
        &sha,
        i64::try_from(expected.len()).unwrap_or(20),
        &report,
    )
    .await?;
    assert!(!wrote, "stale attempt A must not publish");
    let after_a = fx.export(job).await?.ok_or("row after A missing")?;
    assert_eq!(after_a.output_object_key.as_deref(), Some(key_b.as_str()));
    assert_eq!(fx.usage_count(job).await?, 1);

    // Cleanup removes only the unreferenced loser staging object.
    let cleanup = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert!(cleanup.orphaned_staging >= 1, "loser staging was not swept");
    let remaining_staging = fx.staging_rows(job).await?;
    assert!(
        remaining_staging.len() == 1
            && remaining_staging
                .first()
                .is_some_and(|(_, _, state)| state == "published"),
        "only the winner staging row may remain: {remaining_staging:?}"
    );
    let keys = fx.deletion_keys().await?;
    assert!(
        keys.contains(&key_a),
        "loser key was not queued for deletion: {keys:?}"
    );
    assert!(!keys.contains(&key_b), "winner key was queued for deletion");
    let store_id = fx.assign_store_id(&key_a).await?;
    let deleted = delete_tenant_objects(&fx.maint, &fx.store, store_id, fx.tenant).await?;
    assert!(deleted.deleted >= 1);
    assert!(!fx.storage_root.join(&key_a).is_file());
    assert!(fx.storage_root.join(&key_b).is_file());
    let still_published = fx
        .store
        .get(&key_b)
        .await
        .map_err(|_| "re-download winner")?;
    assert_eq!(still_published, expected);
    assert_eq!(fx.usage_count(job).await?, 1);

    // One authorized success control in the same tenant.
    authorized_success(&fx, prism_id, &manifest, &build).await?;
    Ok(())
}

async fn cancel_at_stage(test_name: &str, stage: &str) -> Result<(), BoxError> {
    let Some(stub_dir) =
        enter_stub_env(test_name, &[("MOTION_EXPORT_TEST_PAUSE_STAGE", stage)]).await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new(&format!("cancel-{stage}"), stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    if stage == "normalize" {
        let raw = b"raw-audio-bytes";
        let project_id = Uuid::now_v7();
        let file_id = Uuid::now_v7();
        let audio_key = format!(
            "tenants/{}/projects/{project_id}/files/{file_id}/bed.wav",
            fx.tenant.as_uuid()
        );
        fx.store
            .put(&audio_key, raw, "audio/wav")
            .await
            .map_err(|_| "put raw audio")?;
        let size = i64::try_from(raw.len()).unwrap_or(0);
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "INSERT INTO projects (id, tenant_id, owner_user_id, name, created_at, updated_at) \
             VALUES ($1, $2, $3, 'Audio', now(), now())",
        )
        .bind(project_id)
        .bind(fx.tenant.as_uuid())
        .bind(fx.user.as_uuid())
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
        .bind(&audio_key)
        .bind(fx.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET audio_config = $3, audio_object_key = $4, audio_mime = 'audio/wav', \
                 audio_byte_size = $5, audio_sha256 = NULL, audio_file_id = $6, \
                 audio_source_kind = 'project_file', audio_authorized_user_id = $7 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .bind(format!("object:{audio_key}:{size}"))
        .bind(&audio_key)
        .bind(size)
        .bind(file_id)
        .bind(fx.user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    let pause_dir = PathBuf::from(std::env::var("MOTION_EXPORT_TEST_PAUSE_DIR")?);
    wait_for_marker(&pause_dir.join(format!("{stage}.reached"))).await?;
    fx.cancel_export(job).await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| format!("cancel at {stage} timed out"))???;
    assert_eq!(outcome, Some(ExportOutcome::Cancelled), "stage {stage}");
    let row = fx.export(job).await?.ok_or("cancelled row missing")?;
    assert_eq!(row.status, "cancelled");
    assert!(row.output_sha256.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert!(
        fx.staging_rows(job).await?.is_empty(),
        "cancelled stage {stage} left staging rows"
    );

    authorized_success(&fx, prism_id, &manifest, &build).await?;
    Ok(())
}

#[tokio::test]
async fn motion_export_cancels_at_normalization() -> Result<(), BoxError> {
    cancel_at_stage("motion_export_cancels_at_normalization", "normalize").await
}

#[tokio::test]
async fn motion_export_cancels_at_render() -> Result<(), BoxError> {
    cancel_at_stage("motion_export_cancels_at_render", "render").await
}

#[tokio::test]
async fn motion_export_cancels_at_verify() -> Result<(), BoxError> {
    cancel_at_stage("motion_export_cancels_at_verify", "verify").await
}

#[tokio::test]
async fn motion_export_cancels_at_upload() -> Result<(), BoxError> {
    cancel_at_stage("motion_export_cancels_at_upload", "upload").await
}

#[tokio::test]
async fn motion_export_revocation_before_commit_publishes_nothing() -> Result<(), BoxError> {
    let Some(stub_dir) = enter_stub_env(
        "motion_export_revocation_before_commit_publishes_nothing",
        &[("MOTION_EXPORT_TEST_PAUSE_STAGE", "upload")],
    )
    .await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new("revoked", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    let pause_dir = PathBuf::from(std::env::var("MOTION_EXPORT_TEST_PAUSE_DIR")?);
    wait_for_marker(&pause_dir.join("upload.reached")).await?;
    fx.set_access_level(prism_id, "view").await?;
    tokio::fs::write(pause_dir.join("upload.release"), b"1").await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "revocation export timed out")???;
    assert_eq!(outcome, Some(ExportOutcome::Failed));
    let row = fx.export(job).await?.ok_or("revoked row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert_eq!(row.error_reason.as_deref(), Some("motion_invalid"));
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert!(fx.staging_rows(job).await?.is_empty());
    assert_eq!(
        fx.deletion_keys().await?.len(),
        0,
        "revoked staged object was never queued"
    );
    assert_eq!(
        count_mp4_files(&fx.storage_root),
        0,
        "revoked output bytes remain"
    );
    fx.set_access_level(prism_id, "edit").await?;
    authorized_success(&fx, prism_id, &manifest, &build).await?;
    Ok(())
}

#[tokio::test]
async fn motion_export_process_death_after_put_cleans_orphan() -> Result<(), BoxError> {
    let death_child = std::env::var("MOTION_EXPORT_DEATH_CHILD").ok().as_deref() == Some("1");
    let recover_child = std::env::var("MOTION_EXPORT_RECOVER_CHILD").ok().as_deref() == Some("1");
    if death_child || recover_child {
        let tenant = TenantId::from_uuid(Uuid::parse_str(&std::env::var("MOTION_DEATH_TENANT")?)?);
        let store = ObjectStore::local(std::env::var("MOTION_DEATH_STORAGE")?);
        let maint_url = std::env::var("MAINTENANCE_DATABASE_URL")?;
        let pool = DbPool::connect(&maint_url, 2).await?;
        match process_next_motion_export(&pool, &store, tenant).await {
            Ok(Some(ExportOutcome::Succeeded)) if recover_child => std::process::exit(0),
            Ok(outcome) => eprintln!("worker child outcome {outcome:?}"),
            Err(error) => eprintln!("worker child error {error}"),
        }
        std::process::exit(2);
    }
    if test_urls()?.is_none() {
        return Ok(());
    }
    let stub_dir = std::env::temp_dir().join(format!(
        "motion-export-death-{}-{}",
        Uuid::now_v7().simple(),
        std::process::id()
    ));
    std::fs::create_dir_all(&stub_dir)?;
    let stub = build_stub(&stub_dir)?;
    let tmp = stub_dir.join("tmp");
    std::fs::create_dir_all(&tmp)?;
    let Some(fx) = Fx::new("death-after-put", stub_dir.clone()).await? else {
        let _ = std::fs::remove_dir_all(&stub_dir);
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let exe = std::env::current_exe()?;
    let output = std::process::Command::new(&exe)
        .args([
            "motion_export_process_death_after_put_cleans_orphan",
            "--nocapture",
        ])
        .env("MOTION_EXPORT_DEATH_CHILD", "1")
        .env("MOTION_EXPORT_TEST_EXIT_AFTER_PUT", "1")
        .env(STUB_DIR, &stub_dir)
        .env("MOTION_DEATH_TENANT", fx.tenant.as_uuid().to_string())
        .env(
            "MOTION_DEATH_STORAGE",
            fx.storage_root.to_string_lossy().as_ref(),
        )
        .env("MOTION_RENDER_BIN", &stub)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000")
        .env("MOTION_ENCODER_FAKE", ENGINE_FINGERPRINT)
        .env("TMPDIR", &tmp)
        .output()?;
    let status_code = output.status.code();
    assert_eq!(
        status_code,
        Some(17),
        "death worker must exit right after PUT: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let row = fx.export(job).await?.ok_or("abandoned row missing")?;
    assert_eq!(row.status, "running");
    assert_eq!(row.attempts, 1);
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);
    let staged = fx.staging_rows(job).await?;
    let (_, Some(key), state) = staged.first().ok_or("staging row missing after death")? else {
        return Err("staged object key missing after PUT death".into());
    };
    assert_eq!(state, "uploading");
    assert!(
        fx.storage_root.join(key).is_file(),
        "uploaded bytes missing"
    );

    fx.expire_lease(job).await?;
    let cleanup = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert!(cleanup.orphaned_staging >= 1, "orphan staging not swept");
    assert!(fx.staging_rows(job).await?.is_empty());
    let keys = fx.deletion_keys().await?;
    assert!(keys.contains(key), "orphan object not queued: {keys:?}");
    let store_id = fx.assign_store_id(key).await?;
    let deleted = delete_tenant_objects(&fx.maint, &fx.store, store_id, fx.tenant).await?;
    assert!(deleted.deleted >= 1);
    assert!(!fx.storage_root.join(key).is_file());

    // A replacement attempt recovers the same logical job and publishes verified bytes once.
    let recovery = std::process::Command::new(&exe)
        .args([
            "motion_export_process_death_after_put_cleans_orphan",
            "--nocapture",
        ])
        .env("MOTION_EXPORT_RECOVER_CHILD", "1")
        .env(STUB_DIR, &stub_dir)
        .env("MOTION_DEATH_TENANT", fx.tenant.as_uuid().to_string())
        .env(
            "MOTION_DEATH_STORAGE",
            fx.storage_root.to_string_lossy().as_ref(),
        )
        .env("MOTION_RENDER_BIN", &stub)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000")
        .env("MOTION_ENCODER_FAKE", ENGINE_FINGERPRINT)
        .env("TMPDIR", &tmp)
        .output()?;
    assert!(
        recovery.status.success(),
        "recovery worker failed: {}",
        String::from_utf8_lossy(&recovery.stderr)
    );
    let recovered = fx.export(job).await?.ok_or("recovered row missing")?;
    assert_eq!(recovered.status, "succeeded", "{recovered:?}");
    assert_eq!(recovered.attempts, 2);
    let published_key = recovered
        .output_object_key
        .as_deref()
        .ok_or("recovered output key missing")?;
    assert_ne!(published_key, key);
    let downloaded = fx
        .store
        .get(published_key)
        .await
        .map_err(|_| "download recovered")?;
    assert_eq!(downloaded, expected_film());
    assert_eq!(fx.usage_count(job).await?, 1);
    let _ = std::fs::remove_dir_all(&stub_dir);
    Ok(())
}

#[tokio::test]
async fn motion_export_sweep_rotates_fairly_across_tenants_with_refilling_queue()
-> Result<(), BoxError> {
    let Some(stub_dir) =
        enter_stub("motion_export_sweep_rotates_fairly_across_tenants_with_refilling_queue")
            .await?
    else {
        return Ok(());
    };
    let Some(first) = Fx::new("fair-first", stub_dir.clone()).await? else {
        return Ok(());
    };
    let Some(second) = Fx::new("fair-second", stub_dir).await? else {
        return Ok(());
    };
    // Give both tenants durable service timestamps; first is older so it leads selection.
    for (fx, at) in [
        (&first, "2000-01-01 00:00:00+00"),
        (&second, "2000-01-02 00:00:00+00"),
    ] {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "INSERT INTO motion_export_tenant_service (tenant_id, last_served_at, updated_at) \
             VALUES ($1, $2::timestamptz, now())",
        )
        .bind(fx.tenant.as_uuid())
        .bind(at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (a1, a1_manifest, a1_build) = first.create_prism(90).await?;
    let (a2, a2_manifest, a2_build) = first.create_prism(90).await?;
    let (b1, b1_manifest, b1_build) = second.create_prism(90).await?;
    let job_a1 = first
        .seed_export(
            a1,
            &a1_manifest,
            &a1_build,
            "proof720",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let job_a2 = first
        .seed_export(
            a2,
            &a2_manifest,
            &a2_build,
            "proof720",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let job_b1 = second
        .seed_export(
            b1,
            &b1_manifest,
            &b1_build,
            "proof720",
            90,
            "queued",
            0,
            None,
        )
        .await?;

    {
        let mut tx = first.maint.begin_tenant(first.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET created_at = CASE id \
               WHEN $2 THEN now() - INTERVAL '2 minutes' \
               WHEN $3 THEN now() - INTERVAL '1 minute' \
               ELSE created_at END \
             WHERE tenant_id = $1 AND id IN ($2, $3)",
        )
        .bind(first.tenant.as_uuid())
        .bind(job_a1)
        .bind(job_a2)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let relative_order = |tenants: &[agents_kernel::TenantId]| {
        let a = tenants.iter().position(|t| *t == first.tenant);
        let b = tenants.iter().position(|t| *t == second.tenant);
        (a, b)
    };
    let before = relative_order(&export_tenants(&first.maint).await?);
    match before {
        (Some(a), Some(b)) => assert!(a < b, "older tenant was not selected first: {before:?}"),
        other => return Err(format!("fairness tenants not due: {other:?}").into()),
    }

    // First tenant's queue refills with a2 while a1 is served; its service time advances.
    let first_outcome =
        process_next_motion_export(&first.maint, &first.store, first.tenant).await?;
    assert_eq!(first_outcome, Some(ExportOutcome::Succeeded));
    assert_eq!(
        first.export(job_a1).await?.map(|r| r.status),
        Some("succeeded".to_owned())
    );
    assert_eq!(
        first.export(job_a2).await?.map(|r| r.status),
        Some("queued".to_owned())
    );
    assert_eq!(
        second.export(job_b1).await?.map(|r| r.status),
        Some("queued".to_owned())
    );
    let after = relative_order(&export_tenants(&first.maint).await?);
    match after {
        (Some(a), Some(b)) => assert!(
            b < a,
            "refilled first tenant was not rotated behind: {after:?}"
        ),
        other => return Err(format!("fairness tenants vanished: {other:?}").into()),
    }

    // Next tick must serve the other tenant; the refilled first queue waits one turn.
    let second_outcome =
        process_next_motion_export(&first.maint, &first.store, second.tenant).await?;
    assert_eq!(second_outcome, Some(ExportOutcome::Succeeded));
    assert_eq!(
        second.export(job_b1).await?.map(|r| r.status),
        Some("succeeded".to_owned())
    );
    assert_eq!(
        first.export(job_a2).await?.map(|r| r.status),
        Some("queued".to_owned())
    );
    let b_row = second
        .export(job_b1)
        .await?
        .ok_or("second tenant row missing")?;
    let b_bytes = first
        .store
        .get(b_row.output_object_key.as_deref().ok_or("b key missing")?)
        .await
        .map_err(|_| "download second tenant output")?;
    assert_eq!(b_bytes, expected_film());
    assert_eq!(second.usage_count(job_b1).await?, 1);

    let third_outcome =
        process_next_motion_export(&first.maint, &first.store, first.tenant).await?;
    assert_eq!(third_outcome, Some(ExportOutcome::Succeeded));
    assert_eq!(
        first.export(job_a2).await?.map(|r| r.status),
        Some("succeeded".to_owned())
    );
    assert_eq!(first.usage_count(job_a2).await?, 1);
    Ok(())
}
