//! N07 worker export lease tests: wall-clock fences, stalls and publication races.

use super::*;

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
