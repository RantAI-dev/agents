//! N09 worker export identity tests: historical saved builds and unavailable cuts.

use super::*;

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
