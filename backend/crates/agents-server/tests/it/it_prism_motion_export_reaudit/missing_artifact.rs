//! N09 missing-artifact export identity regressions.
//!
//! Every source-only export requires a saved `ready` artifact row; a missing or corrupted row is
//! explicitly unavailable at admission, cached download and after admission.

use super::*;

const CHILD: &str = "MOTION_EXPORT_MISSING_ARTIFACT_CHILD";

async fn prism_usage_count(fx: &Fx, prism_id: Uuid) -> Result<i64, BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_export_usage \
         WHERE tenant_id = $1 AND prism_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn artifact_row_count(fx: &Fx, prism_id: Uuid) -> Result<i64, BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn delete_artifact(fx: &Fx, prism_id: Uuid) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn admission_child() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n09-missing-admission").await? else {
        return Ok(());
    };
    let scene = plain_scene();
    let body_text = scene.to_string();
    let (prism_id, _) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    assert_eq!(
        artifact_row_count(&fx, prism_id).await?,
        0,
        "source-only fixture must start without an artifact row"
    );
    let typed = validate_scene(body_text.as_bytes(), ValidateOptions { max_schema: 2 })?;
    let still_hashes = BTreeMap::new();
    let font = font_manifest_hash();
    let build = computed_build(&body_text, &typed, &still_hashes, &font, ENGINE_FINGERPRINT);
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");

    // Missing artifact row: no running-engine fallback, no job and no usage.
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-missing-source"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(error_code(&denied), "conflict");
    assert!(denied.get("engineFingerprint").is_none());
    assert!(denied.get("buildKey").is_none());
    assert_eq!(count_exports(&fx, prism_id).await?, 0);
    assert_eq!(prism_usage_count(&fx, prism_id).await?, 0);
    assert_eq!(artifact_row_count(&fx, prism_id).await?, 0);

    // Positive control: an explicit verified ready row for the actual derived build succeeds.
    let seeded_build = crate::motion_export_fixture::seed_ready_source_artifact(
        &fx.pool, fx.tenant, fx.owner, prism_id, 1,
    )
    .await?;
    assert_eq!(seeded_build, build);
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-ready-source"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(
        created.get("engineFingerprint").and_then(Value::as_str),
        Some(ENGINE_FINGERPRINT)
    );
    assert_eq!(
        created.get("buildKey").and_then(Value::as_str),
        Some(build.as_str())
    );
    assert_eq!(count_exports(&fx, prism_id).await?, 1);
    Ok(())
}

async fn download_child() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n09-missing-download").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-download-admit"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let output = b"verified-output-with-artifact";
    finish_export_row(&fx, job, output).await?;
    let download_path = format!("/v1/prisms/{prism_id}/exports/{job}/download");
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    let (state, manifest, font, media, build, engine): (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    ) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        let row = sqlx::query_as(
            "SELECT state, source_sha256, font_manifest_hash, normalized_media_sha256, \
                    build_key, engine_fingerprint \
             FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(state, "ready");
    let build = build.ok_or("seeded artifact build key missing")?;

    // Deleting the artifact row after admission stops cached delivery with zero leaked bytes.
    delete_artifact(&fx, prism_id).await?;
    let (status, leaked) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(leaked.is_empty() || !leaked.windows(output.len()).any(|w| w == output));
    insert_artifact(
        &fx,
        prism_id,
        1,
        &manifest,
        "ready",
        &font,
        media.as_deref(),
        Some(&build),
        &engine,
    )
    .await?;
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    // Corrupting the row after admission also stops cached delivery until repaired.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET build_key = $3 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind("0".repeat(64))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, leaked) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(leaked.is_empty() || !leaked.windows(output.len()).any(|w| w == output));
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET build_key = $3 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(&build)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);
    Ok(())
}

#[tokio::test]
async fn source_only_missing_artifact_refused_at_admission() -> Result<(), BoxError> {
    if std::env::var(CHILD).ok().as_deref() == Some("admission") {
        return admission_child().await;
    }
    run_child(
        "source_only_missing_artifact_refused_at_admission",
        &[
            (CHILD, "admission".to_owned()),
            ("MOTION_EXPORT", "on".to_owned()),
        ],
    )
    .await
}

#[tokio::test]
async fn deleted_or_corrupt_artifact_stops_cached_download() -> Result<(), BoxError> {
    if std::env::var(CHILD).ok().as_deref() == Some("download") {
        return download_child().await;
    }
    run_child(
        "deleted_or_corrupt_artifact_stops_cached_download",
        &[
            (CHILD, "download".to_owned()),
            ("MOTION_EXPORT", "on".to_owned()),
        ],
    )
    .await
}
