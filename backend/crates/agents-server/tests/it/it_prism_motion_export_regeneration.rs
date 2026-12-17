//! Motion export cache-generation regeneration under the logical export lock.

use std::error::Error;

use agents_db::DbPool;
use agents_prism::motion_export_object_key;
use agents_worker::motion::{VerifiedReport, claim_motion_export, complete_motion_export_success};
use axum::http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};

use crate::it_prism_motion_exports::{Fx, job_body, sha256_hex};

#[tokio::test]
async fn motion_export_expired_output_regenerates_once_under_logical_lock()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new("regenerate").await? else {
        return Ok(());
    };
    let Ok(maint_url) = std::env::var("MAINTENANCE_DATABASE_URL") else {
        return Ok(());
    };
    let maint = DbPool::connect(&maint_url, 4).await?;
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let old_bytes = b"old-expired-mp4-bytes";
    let job = fx
        .seed_export(
            prism_id,
            1,
            fx.editor,
            "proof720",
            "succeeded",
            Some(old_bytes),
            Some(-60),
        )
        .await?;
    let old_sha = sha256_hex(old_bytes);
    let old_key =
        motion_export_object_key(&fx.tenant.as_uuid().to_string(), &job.to_string(), &old_sha);
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.editor)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_export_usage \
               (tenant_id, export_id, prism_id, version, profile, audio_config, manifest_sha256, \
                build_key, engine_fingerprint, render_ms, render_seconds, output_bytes) \
             SELECT tenant_id, id, prism_id, version, profile, audio_config, manifest_sha256, \
                    build_key, engine_fingerprint, 111, 1, output_bytes \
             FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let request_body = job_body("proof720");
    let first = fx.call(
        Method::POST,
        &path,
        Some(&fx.tok_editor),
        Some(&request_body),
        Some("k-regenerate-a"),
    );
    let second = fx.call(
        Method::POST,
        &path,
        Some(&fx.tok_editor),
        Some(&request_body),
        Some("k-regenerate-b"),
    );
    let joined = tokio::join!(first, second);
    let (status_a, value_a, _) = joined.0?;
    let (status_b, value_b, _) = joined.1?;
    assert_eq!(status_a, StatusCode::ACCEPTED, "{value_a}");
    assert_eq!(status_b, StatusCode::ACCEPTED, "{value_b}");
    assert_eq!(
        value_a.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    assert_eq!(
        value_b.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    assert_eq!(
        value_a.get("status").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(
        value_b.get("status").and_then(Value::as_str),
        Some("queued")
    );
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let (rows, generation): (i64, i32) = sqlx::query_as(
            "SELECT count(*), max(cache_generation) FROM prism_motion_exports \
             WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(rows, 1, "expired row must be requeued, not duplicated");
        assert_eq!(generation, 2, "requeue starts a new cache generation");
    }
    let queued_deletions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM object_deletions WHERE tenant_id = $1 AND object_key = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(&old_key)
    .fetch_one(maint.raw_pool())
    .await?;
    assert_eq!(queued_deletions, 1, "old expired output was not evicted");

    // Complete the one admitted regeneration through the fenced worker transaction.
    let claim = claim_motion_export(&maint, fx.tenant)
        .await?
        .ok_or("regeneration claim missing")?;
    assert_eq!(claim.id, job);
    assert_eq!(claim.attempts, 1, "requeued job resets attempts");
    let new_bytes = b"regenerated-verified-mp4-bytes";
    let new_sha = sha256_hex(new_bytes);
    let new_key = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &job.to_string(),
        &claim.lease_token.to_string(),
        &new_sha,
    );
    fx.storage
        .put(&new_key, new_bytes, "video/mp4")
        .await
        .map_err(|_| "put regenerated output")?;
    {
        let mut tx = maint.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_export_staging \
             SET object_key = $3, state = 'uploading' \
             WHERE tenant_id = $1 AND lease_token = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(claim.lease_token)
        .bind(&new_key)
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
        &maint,
        &claim,
        &new_key,
        &new_sha,
        i64::try_from(new_bytes.len()).unwrap_or(27),
        &report,
    )
    .await?;
    assert!(published, "regeneration did not publish");
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let (usage, render_ms): (i64, Option<i64>) = sqlx::query_as(
            "SELECT count(*), min(render_ms) FROM prism_motion_export_usage \
             WHERE tenant_id = $1 AND export_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(usage, 1, "logical usage identity must stay single");
        assert_eq!(render_ms, Some(111), "usage identity kept original record");
    }
    let download = fx
        .raw(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/exports/{job}/download"),
            Some(&fx.tok_editor),
            None,
            None,
        )
        .await?;
    assert_eq!(download.status(), StatusCode::OK);
    let body = download.into_body().collect().await?.to_bytes().to_vec();
    assert_eq!(body, new_bytes);
    let (status, row, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/exports/{job}"),
            Some(&fx.tok_editor),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row.get("status").and_then(Value::as_str), Some("succeeded"));
    assert_eq!(row.get("attempts").and_then(Value::as_i64), Some(1));

    // A verified output whose bytes are missing is also requeued under the logical lock.
    let removed_path = fx.storage_root.join(&new_key);
    std::fs::remove_file(&removed_path)?;
    let (status, missing, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("k-regenerate-missing"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{missing}");
    assert_eq!(
        missing.get("status").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(
        missing.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    Ok(())
}
