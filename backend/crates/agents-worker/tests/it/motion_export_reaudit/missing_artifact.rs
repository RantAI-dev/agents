//! N09 worker missing-artifact identity regressions.
//!
//! Missing or corrupted artifact rows stop export load and publication with no published output,
//! renderer invocation (when refused at load) or usage debit.

use super::*;

async fn delete_artifact(fx: &Fx, prism_id: Uuid) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn set_artifact_build(fx: &Fx, prism_id: Uuid, build: &str) -> Result<(), BoxError> {
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "UPDATE prism_motion_artifacts SET build_key = $3 \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(build)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

type ExportHandle =
    tokio::task::JoinHandle<Result<Option<ExportOutcome>, agents_worker::WorkerError>>;

async fn spawn_export(fx: &Fx) -> ExportHandle {
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await })
}

async fn release_upload(pause_dir: &Path, marker: &std::path::Path) -> Result<(), BoxError> {
    wait_for_marker(marker).await?;
    tokio::fs::write(pause_dir.join("upload.release"), b"1").await?;
    Ok(())
}

async fn clear_pause(pause_dir: &Path) -> Result<(), BoxError> {
    for name in ["upload.reached", "upload.release"] {
        let path = pause_dir.join(name);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn missing_artifact_stops_worker_load_and_publication() -> Result<(), BoxError> {
    let test_name = "missing_artifact_stops_worker_load_and_publication";
    let Some(stub_dir) = enter_stub_env(
        test_name,
        &[
            ("MOTION_EXPORT", "on"),
            ("MOTION_EXPORT_TEST_PAUSE_STAGE", "upload"),
        ],
    )
    .await?
    else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n09-missing-worker", stub_dir).await? else {
        return Ok(());
    };
    let frames = 90;
    let (prism_id, manifest, build) = fx.create_prism(frames).await?;
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&BTreeMap::new());
    let pause_dir = PathBuf::from(std::env::var("MOTION_EXPORT_TEST_PAUSE_DIR")?);
    let marker = pause_dir.join("upload.reached");

    // Missing row after admission stops load before any renderer invocation.
    delete_artifact(&fx, prism_id).await?;
    let missing = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "missing artifact load"
    );
    let row = fx.export(missing).await?.ok_or("missing load row")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.invocations(), 0, "missing artifact invoked renderer");
    assert_eq!(fx.usage_count(missing).await?, 0);

    // Corrupted row after admission also stops load without rendering.
    seed_worker_artifact(
        &fx,
        prism_id,
        &manifest,
        "ready",
        &font,
        Some(&media),
        Some(&build),
        ENGINE_FINGERPRINT,
    )
    .await?;
    let corrupt_build = "f".repeat(64);
    set_artifact_build(&fx, prism_id, &corrupt_build).await?;
    let corrupt = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "corrupt artifact load"
    );
    let row = fx.export(corrupt).await?.ok_or("corrupt load row")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.invocations(), 0, "corrupt artifact invoked renderer");
    assert_eq!(fx.usage_count(corrupt).await?, 0);
    set_artifact_build(&fx, prism_id, &build).await?;

    // Positive control: verified ready artifact renders and publishes exact verified bytes.
    let positive = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let handle = spawn_export(&fx).await;
    release_upload(&pause_dir, &marker).await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "positive upload timed out")???;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded), "verified control");
    clear_pause(&pause_dir).await?;
    let row = fx.export(positive).await?.ok_or("positive row missing")?;
    assert_eq!(row.status, "succeeded");
    let key = row.output_object_key.as_deref().ok_or("positive key")?;
    let verified_bytes = fx.store.get(key).await.map_err(|_| "read verified")?;
    assert_eq!(verified_bytes, expected_film());
    assert_eq!(fx.usage_count(positive).await?, 1);
    let published_mp4s = count_mp4_files(&fx.storage_root);
    assert_eq!(published_mp4s, 1);

    // Deleting the artifact row during render before publication refuses the debit and output.
    let deleted = fx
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
    let handle = spawn_export(&fx).await;
    wait_for_marker(&marker).await?;
    delete_artifact(&fx, prism_id).await?;
    tokio::fs::write(pause_dir.join("upload.release"), b"1").await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "deleted artifact upload timed out")???;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "deleted artifact published"
    );
    clear_pause(&pause_dir).await?;
    let row = fx.export(deleted).await?.ok_or("deleted row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.usage_count(deleted).await?, 0);
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(
        count_mp4_files(&fx.storage_root),
        published_mp4s,
        "deleted artifact left published bytes"
    );

    // Restore the ready row, then corrupt it during render before publication.
    seed_worker_artifact(
        &fx,
        prism_id,
        &manifest,
        "ready",
        &font,
        Some(&media),
        Some(&build),
        ENGINE_FINGERPRINT,
    )
    .await?;
    let corrupted = fx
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
    let handle = spawn_export(&fx).await;
    wait_for_marker(&marker).await?;
    set_artifact_build(&fx, prism_id, &corrupt_build).await?;
    tokio::fs::write(pause_dir.join("upload.release"), b"1").await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "corrupt artifact upload timed out")???;
    assert_eq!(
        outcome,
        Some(ExportOutcome::Failed),
        "corrupt artifact published"
    );
    clear_pause(&pause_dir).await?;
    let row = fx.export(corrupted).await?.ok_or("corrupted row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("motion_invalid"));
    assert!(row.output_object_key.is_none());
    assert_eq!(fx.usage_count(corrupted).await?, 0);
    let _ = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(
        count_mp4_files(&fx.storage_root),
        published_mp4s,
        "corrupted artifact left published bytes"
    );

    // Positive control after repair publishes identical verified bytes and one debit.
    set_artifact_build(&fx, prism_id, &build).await?;
    let repaired = fx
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
    let handle = spawn_export(&fx).await;
    release_upload(&pause_dir, &marker).await?;
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "repaired upload timed out")???;
    clear_pause(&pause_dir).await?;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded), "repaired control");
    let row = fx.export(repaired).await?.ok_or("repaired row missing")?;
    assert_eq!(row.status, "succeeded");
    let key = row.output_object_key.as_deref().ok_or("repaired key")?;
    let repaired_bytes = fx.store.get(key).await.map_err(|_| "read repaired")?;
    assert_eq!(repaired_bytes, verified_bytes);
    assert_eq!(fx.usage_count(repaired).await?, 1);
    Ok(())
}
