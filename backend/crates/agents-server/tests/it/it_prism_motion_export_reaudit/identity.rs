//! Re-audit export suite split by responsibility.

use super::*;

#[tokio::test]
async fn unavailable_cut_never_uses_running_build() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n09-unavailable").await? else {
        return Ok(());
    };
    let scene = plain_scene();
    let body_text = scene.to_string();
    let (prism_id, manifest) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let typed = validate_scene(body_text.as_bytes(), ValidateOptions { max_schema: 2 })?;
    let still_hashes = BTreeMap::new();
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&still_hashes);
    let current_build =
        computed_build(&body_text, &typed, &still_hashes, &font, ENGINE_FINGERPRINT);
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    for state in ["unavailable", "failed", "pending", "rendering"] {
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
            sqlx::query(
                "DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2",
            )
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        insert_artifact(
            &fx,
            prism_id,
            1,
            &manifest,
            state,
            &font,
            Some(&media),
            Some(&current_build),
            ENGINE_FINGERPRINT,
        )
        .await?;
        let (status, denied, _) = fx
            .call(
                Method::POST,
                &path,
                Some(&fx.tok_editor),
                Some(&job_body("proof720")),
                Some(&format!("k-unavailable-{state}")),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{state}: {denied}");
        assert_eq!(count_exports(&fx, prism_id).await?, 0, "{state}");
    }

    // A legacy ready row with empty font/media metadata recovers only when build key verifies.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    insert_artifact(
        &fx,
        prism_id,
        1,
        &manifest,
        "ready",
        "",
        None,
        Some(&current_build),
        ENGINE_FINGERPRINT,
    )
    .await?;
    let (status, legacy_ok, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-legacy-ok"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{legacy_ok}");
    assert_eq!(
        legacy_ok.get("buildKey").and_then(Value::as_str),
        Some(current_build.as_str())
    );

    // A different legacy ready row whose build key cannot be verified is explicitly unavailable.
    let (prism_bad, manifest_bad) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism_bad, fx.editor, "edit").await?;
    insert_artifact(
        &fx,
        prism_bad,
        1,
        &manifest_bad,
        "ready",
        "",
        None,
        Some(&"0".repeat(64)),
        ENGINE_FINGERPRINT,
    )
    .await?;
    let bad_path = format!("/v1/prisms/{prism_bad}/versions/1/exports");
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &bad_path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-legacy-bad"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(count_exports(&fx, prism_bad).await?, 0);

    // A source-only version with no artifact row is explicitly unavailable, never current engine.
    let (fresh, fresh_manifest) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(fresh, fx.editor, "edit").await?;
    let fresh_path = format!("/v1/prisms/{fresh}/versions/1/exports");
    let (status, missing, _) = fx
        .call(
            Method::POST,
            &fresh_path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-fresh-source-missing"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{missing}");
    assert_eq!(count_exports(&fx, fresh).await?, 0);

    // Positive control: a verified ready artifact matching the derived build uses saved identity.
    insert_artifact(
        &fx,
        fresh,
        1,
        &fresh_manifest,
        "ready",
        &font,
        Some(&media),
        Some(&current_build),
        ENGINE_FINGERPRINT,
    )
    .await?;
    let (status, fresh_job, _) = fx
        .call(
            Method::POST,
            &fresh_path,
            Some(&fx.tok_owner),
            Some(&job_body("proof720")),
            Some("k-fresh-source-ready"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{fresh_job}");
    assert_eq!(
        fresh_job.get("engineFingerprint").and_then(Value::as_str),
        Some(ENGINE_FINGERPRINT)
    );
    assert_eq!(
        fresh_job.get("buildKey").and_then(Value::as_str),
        Some(current_build.as_str())
    );
    assert_eq!(count_exports(&fx, fresh).await?, 1);
    Ok(())
}

#[tokio::test]
async fn retained_pair_drives_playback() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n09-retained").await? else {
        return Ok(());
    };
    let scene = plain_scene();
    let body_text = scene.to_string();
    let (prism_id, manifest) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let typed = validate_scene(body_text.as_bytes(), ValidateOptions { max_schema: 2 })?;
    let still_hashes = BTreeMap::new();
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&still_hashes);
    let retained_engine = "motion-engine/retained-n";
    let retained_build = computed_build(&body_text, &typed, &still_hashes, &font, retained_engine);
    insert_artifact(
        &fx,
        prism_id,
        1,
        &manifest,
        "ready",
        &font,
        Some(&media),
        Some(&retained_build),
        retained_engine,
    )
    .await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-retained"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(
        created.get("engineFingerprint").and_then(Value::as_str),
        Some(retained_engine)
    );
    assert_eq!(
        created.get("buildKey").and_then(Value::as_str),
        Some(retained_build.as_str())
    );
    assert_ne!(retained_engine, ENGINE_FINGERPRINT);
    let job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let (row_engine, row_build): (String, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT engine_fingerprint, build_key FROM prism_motion_exports \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(row_engine, retained_engine);
    assert_eq!(row_build, retained_build);
    let output = b"retained-verified-bytes";
    finish_export_row(&fx, job, output).await?;
    let download_path = format!("/v1/prisms/{prism_id}/exports/{job}/download");
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    // Cached delivery refuses a saved build that no longer matches its recorded identity.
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
        .bind(&retained_build)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);
    Ok(())
}

async fn set_export_identity(
    fx: &Fx,
    job: Uuid,
    build: &str,
    manifest: &str,
    engine: &str,
) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET build_key = $3, manifest_sha256 = $4, engine_fingerprint = $5 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .bind(build)
    .bind(manifest)
    .bind(engine)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn expect_download_denied(fx: &Fx, path: &str, output: &[u8]) -> Result<(), BoxError> {
    let (status, leaked) = download_bytes(fx, &fx.tok_owner, path).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        leaked.is_empty() || !leaked.windows(output.len()).any(|window| window == output),
        "denied download leaked verified bytes"
    );
    Ok(())
}

async fn expect_download_ok(fx: &Fx, path: &str, output: &[u8]) -> Result<(), BoxError> {
    let (status, bytes) = download_bytes(fx, &fx.tok_owner, path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);
    Ok(())
}

async fn set_version_content_sha(fx: &Fx, prism_id: Uuid, digest: &str) -> Result<(), BoxError> {
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_versions SET content_sha256 = $3 \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .bind(digest)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn cached_download_requires_verified_identity_for_every_source() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n09-download-identity").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let output = b"identity-verified-output";
    let job = fx
        .seed_export(
            prism_id,
            1,
            fx.owner,
            "proof720",
            "succeeded",
            Some(output),
            Some(3600),
        )
        .await?;
    let path = format!("/v1/prisms/{prism_id}/exports/{job}/download");
    let (original_build, original_manifest, original_engine): (String, String, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT build_key, manifest_sha256, engine_fingerprint \
             FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    let original_content_sha: String = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let value = sqlx::query_scalar(
            "SELECT content_sha256 FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        value
    };
    expect_download_ok(&fx, &path, output).await?;

    // Both build key and manifest tampered together (the review probe) fail closed.
    set_export_identity(&fx, job, &"a".repeat(64), &"b".repeat(64), &original_engine).await?;
    expect_download_denied(&fx, &path, output).await?;
    set_export_identity(
        &fx,
        job,
        &original_build,
        &original_manifest,
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;

    // Shorthand, wrong-length, non-hex and uppercase keys are all rejected without exceptions.
    for malformed in [
        "build".to_owned(),
        "a".repeat(63),
        "g".repeat(64),
        "A".repeat(64),
    ] {
        set_export_identity(&fx, job, &malformed, &original_manifest, &original_engine).await?;
        expect_download_denied(&fx, &path, output).await?;
    }
    set_export_identity(
        &fx,
        job,
        &original_build,
        &original_manifest,
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;

    // Independent manifest drift, source drift and engine drift each fail closed.
    set_export_identity(&fx, job, &original_build, &"b".repeat(64), &original_engine).await?;
    expect_download_denied(&fx, &path, output).await?;
    set_export_identity(
        &fx,
        job,
        &original_build,
        &original_manifest,
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;
    set_version_content_sha(&fx, prism_id, &"c".repeat(64)).await?;
    expect_download_denied(&fx, &path, output).await?;
    set_version_content_sha(&fx, prism_id, &original_content_sha).await?;
    expect_download_ok(&fx, &path, output).await?;

    // A malformed manifest fails even when the export row and version agree on the value.
    set_export_identity(&fx, job, &original_build, "manifest", &original_engine).await?;
    expect_download_denied(&fx, &path, output).await?;
    set_version_content_sha(&fx, prism_id, "manifest").await?;
    expect_download_denied(&fx, &path, output).await?;
    set_version_content_sha(&fx, prism_id, &original_content_sha).await?;
    set_export_identity(
        &fx,
        job,
        &original_build,
        &original_manifest,
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;
    set_export_identity(
        &fx,
        job,
        &original_build,
        &original_manifest,
        "motion-engine/other",
    )
    .await?;
    expect_download_denied(&fx, &path, output).await?;
    set_export_identity(
        &fx,
        job,
        &original_build,
        &original_manifest,
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;

    // Unknown or inconsistent saved artifacts fail closed; a matching ready artifact succeeds.
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&BTreeMap::new());
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    insert_artifact(
        &fx,
        prism_id,
        1,
        &original_manifest,
        "ready",
        &font,
        Some(&media),
        Some(&original_build),
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;
    for (column, value, restore) in [
        ("source_sha256", "d".repeat(64), original_manifest.clone()),
        ("normalized_media_sha256", "0".repeat(64), media.clone()),
    ] {
        let sql = format!(
            "UPDATE prism_motion_artifacts SET {column} = $3 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1"
        );
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
            sqlx::query(&sql)
                .bind(fx.tenant.as_uuid())
                .bind(prism_id)
                .bind(&value)
                .execute(tx.conn())
                .await?;
            tx.commit().await?;
        }
        expect_download_denied(&fx, &path, output).await?;
        let restore_sql = format!(
            "UPDATE prism_motion_artifacts SET {column} = $3 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1"
        );
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
            sqlx::query(&restore_sql)
                .bind(fx.tenant.as_uuid())
                .bind(prism_id)
                .bind(&restore)
                .execute(tx.conn())
                .await?;
            tx.commit().await?;
        }
        expect_download_ok(&fx, &path, output).await?;
    }
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts \
             SET state = 'unavailable', poster_sha256 = NULL, poster_width = NULL, \
                 poster_height = NULL, approved_at = NULL \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    expect_download_denied(&fx, &path, output).await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts \
             SET state = 'ready', poster_sha256 = 'poster-sha', poster_width = 720, \
                 poster_height = 405, approved_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    expect_download_ok(&fx, &path, output).await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    expect_download_denied(&fx, &path, output).await?;
    insert_artifact(
        &fx,
        prism_id,
        1,
        &original_manifest,
        "ready",
        &font,
        Some(&media),
        Some(&original_build),
        &original_engine,
    )
    .await?;
    expect_download_ok(&fx, &path, output).await?;
    Ok(())
}
