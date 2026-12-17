//! N02 worker export entitlement tests: live requester edit and request checks.

use super::*;

async fn set_prism_access_level(fx: &Fx, prism_id: Uuid, level: &str) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "UPDATE resource_grants SET access_level = $4 \
         WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
           AND principal_kind = 'user' AND principal_id = $3",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(fx.user.as_uuid())
    .bind(level)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn cancel_export_request(fx: &Fx, job: Uuid) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "UPDATE prism_motion_export_requests SET cancelled_at = now() \
         WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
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
async fn requester_revocation_and_cancelled_request_stop_load_before_read() -> Result<(), BoxError>
{
    let Some(stub_dir) =
        enter_stub("requester_revocation_and_cancelled_request_stop_load_before_read").await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n02-load-access", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, image_id, manifest, build, audio) =
        seed_asset_export(&fx, ENGINE_FINGERPRINT).await?;

    // Revoked edit access after request creation fails before loading inputs or rendering.
    let revoked = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    attach_audio(&fx, revoked, &audio).await?;
    set_prism_access_level(&fx, prism_id, "view").await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed), "revoked edit load");
    let row = fx.export(revoked).await?.ok_or("revoked row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert_eq!(row.error_reason.as_deref(), Some("motion_invalid"));
    assert_eq!(fx.invocations(), 0, "revoked edit invoked renderer");
    assert_eq!(fx.usage_count(revoked).await?, 0);
    set_prism_access_level(&fx, prism_id, "edit").await?;

    // Even with a revoked image file, the requester check must fail before unauthorized file
    // loads would surface asset_unavailable.
    set_worker_chat_expiry(&fx, image_id, true).await?;
    set_prism_access_level(&fx, prism_id, "view").await?;
    let no_load = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    attach_audio(&fx, no_load, &audio).await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed), "revoked image load");
    let row = fx.export(no_load).await?.ok_or("no-load row missing")?;
    assert_eq!(row.error_reason.as_deref(), Some("motion_invalid"));
    assert_eq!(fx.invocations(), 0, "revoked image invoked renderer");
    assert_eq!(fx.usage_count(no_load).await?, 0);
    set_prism_access_level(&fx, prism_id, "edit").await?;
    set_worker_chat_expiry(&fx, image_id, false).await?;

    // A cancelled requester row also stops load and render before any input read.
    let cancelled = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    attach_audio(&fx, cancelled, &audio).await?;
    cancel_export_request(&fx, cancelled).await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "cancelled request load"
    );
    let row = fx.export(cancelled).await?.ok_or("cancelled row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert_eq!(row.error_reason.as_deref(), Some("motion_invalid"));
    assert_eq!(fx.invocations(), 0, "cancelled request invoked renderer");
    assert_eq!(fx.usage_count(cancelled).await?, 0);

    // Positive control: live request and edit access load, render and publish verified bytes.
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
        "authorized export load"
    );
    let row = fx.export(positive).await?.ok_or("positive row missing")?;
    assert_eq!(row.status, "succeeded");
    let key = row
        .output_object_key
        .as_deref()
        .ok_or("positive output key missing")?;
    let bytes = fx.store.get(key).await.map_err(|_| "read output")?;
    assert_eq!(bytes, expected_film());
    assert_eq!(fx.usage_count(positive).await?, 1);
    assert!(fx.invocations() >= 1, "positive control did not render");
    Ok(())
}
