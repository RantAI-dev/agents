//! Re-audit export suite split by responsibility.

use super::*;

#[tokio::test]
async fn cache_regeneration_obeys_quota_and_integrity() -> Result<(), BoxError> {
    let Some(maint) = connect_maint().await? else {
        return Ok(());
    };
    // A corrupt same-size cache is detected from actual bytes and regenerated once.
    {
        let Some(fx) = Fx::new("n07-corrupt").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(1).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        let valid_bytes = b"valid-output-123";
        let job = fx
            .seed_export(
                prism_id,
                1,
                fx.editor,
                "proof720",
                "succeeded",
                Some(valid_bytes),
                Some(3600),
            )
            .await?;
        insert_existing_usage(&fx, job).await?;
        let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let body = job_body("proof720");
        let (status, hit, _) = fx
            .call(
                Method::POST,
                &path,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-cache-hit"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{hit}");
        assert_eq!(hit.get("status").and_then(Value::as_str), Some("succeeded"));
        assert_eq!(
            hit.get("id").and_then(Value::as_str),
            Some(job.to_string().as_str())
        );
        let (state, generation, key, _) = export_state(&fx, job).await?;
        assert_eq!(state, "succeeded");
        assert_eq!(generation, 1);
        assert!(key.is_some());
        let old_sha = sha256_hex(valid_bytes);
        let old_key =
            motion_export_object_key(&fx.tenant.as_uuid().to_string(), &job.to_string(), &old_sha);
        std::fs::write(fx.storage_root.join(&old_key), b"corrupt-output!!")?;
        let (status, regen, _) = fx
            .call(
                Method::POST,
                &path,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-corrupt-regen"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
        assert_eq!(regen.get("status").and_then(Value::as_str), Some("queued"));
        assert_eq!(
            regen.get("id").and_then(Value::as_str),
            Some(job.to_string().as_str())
        );
        let (state, generation, key, expired) = export_state(&fx, job).await?;
        assert_eq!(state, "queued");
        assert_eq!(generation, 2);
        assert!(key.is_none());
        assert!(expired);
        assert_eq!(deletion_count(&maint, &fx, &old_key).await?, 1);
        let new_bytes = b"regenerated-verified-output-bytes";
        publish_regeneration(&fx, &maint, job, new_bytes).await?;
        assert_eq!(usage_count(&fx, job).await?, 1);
        let (state, generation, key, _) = export_state(&fx, job).await?;
        assert_eq!(state, "succeeded");
        assert_eq!(generation, 2);
        assert!(key.is_some());
        let (status, bytes) = download_bytes(
            &fx,
            &fx.tok_editor,
            &format!("/v1/prisms/{prism_id}/exports/{job}/download"),
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, new_bytes);
    }

    // Regeneration obeys the tenant and per-editor active caps with Retry-After.
    {
        let Some(fx) = Fx::new("n07-quota").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(2).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        fx.grant(prism_id, fx.editor2, "edit").await?;
        let path1 = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let (status, job1, _) = fx
            .call(
                Method::POST,
                &path1,
                Some(&fx.tok_editor),
                Some(&job_body("proof720")),
                Some("k-active-1"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{job1}");
        let (status, job2, _) = fx
            .call(
                Method::POST,
                &path1,
                Some(&fx.tok_editor2),
                Some(&job_body("delivery1080")),
                Some("k-active-2"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{job2}");
        let job2_id: Uuid = serde_json::from_value(job2.get("id").cloned().ok_or("job2")?)?;
        let job1_id: Uuid = serde_json::from_value(job1.get("id").cloned().ok_or("job1")?)?;
        let expired = fx
            .seed_export(
                prism_id,
                2,
                fx.owner,
                "proof720",
                "succeeded",
                Some(b"old-owner-output"),
                Some(-60),
            )
            .await?;
        let path2 = format!("/v1/prisms/{prism_id}/versions/2/exports");
        let (status, limited, headers) = fx
            .call(
                Method::POST,
                &path2,
                Some(&fx.tok_owner),
                Some(&job_body("proof720")),
                Some("k-regen-tenant-cap"),
            )
            .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
        assert_eq!(error_code(&limited), "rate_limited");
        assert!(headers.get(header::RETRY_AFTER).is_some());
        let (state, generation, key, _) = export_state(&fx, expired).await?;
        assert_eq!(state, "succeeded");
        assert_eq!(generation, 1);
        assert!(key.is_some());
        assert_eq!(active_exports(&fx).await?, 2);
        let (status, _, _) = fx
            .call(
                Method::DELETE,
                &format!("/v1/prisms/{prism_id}/exports/{job1_id}"),
                Some(&fx.tok_editor),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, regen, _) = fx
            .call(
                Method::POST,
                &path2,
                Some(&fx.tok_owner),
                Some(&job_body("proof720")),
                Some("k-regen-tenant-positive"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
        assert_eq!(
            regen.get("id").and_then(Value::as_str),
            Some(expired.to_string().as_str())
        );
        assert_eq!(export_state(&fx, expired).await?.1, 2);
        let _ = job2_id;
    }

    // Per-editor cap rejects regeneration even when the tenant has a free slot.
    {
        let Some(fx) = Fx::new("n07-editor").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(2).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        let path1 = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let (status, active, _) = fx
            .call(
                Method::POST,
                &path1,
                Some(&fx.tok_editor),
                Some(&job_body("proof720")),
                Some("k-editor-active"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{active}");
        let active_id: Uuid = serde_json::from_value(active.get("id").cloned().ok_or("active")?)?;
        let expired = fx
            .seed_export(
                prism_id,
                2,
                fx.editor,
                "proof720",
                "succeeded",
                Some(b"old-editor-output"),
                Some(-60),
            )
            .await?;
        let path2 = format!("/v1/prisms/{prism_id}/versions/2/exports");
        let (status, limited, headers) = fx
            .call(
                Method::POST,
                &path2,
                Some(&fx.tok_editor),
                Some(&job_body("proof720")),
                Some("k-regen-editor-cap"),
            )
            .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
        assert_eq!(error_code(&limited), "rate_limited");
        assert!(headers.get(header::RETRY_AFTER).is_some());
        assert_eq!(export_state(&fx, expired).await?.1, 1);
        let (status, _, _) = fx
            .call(
                Method::DELETE,
                &format!("/v1/prisms/{prism_id}/exports/{active_id}"),
                Some(&fx.tok_editor),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, regen, _) = fx
            .call(
                Method::POST,
                &path2,
                Some(&fx.tok_editor),
                Some(&job_body("proof720")),
                Some("k-regen-editor-positive"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
        assert_eq!(export_state(&fx, expired).await?.1, 2);
    }

    // Concurrent regeneration and fresh create serialize on the quota lock.
    {
        let Some(fx) = Fx::new("n07-race").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(2).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        fx.grant(prism_id, fx.editor2, "edit").await?;
        let path1 = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let (status, active, _) = fx
            .call(
                Method::POST,
                &path1,
                Some(&fx.tok_owner),
                Some(&job_body("proof720")),
                Some("k-race-active"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{active}");
        let regen_job = fx
            .seed_export(
                prism_id,
                2,
                fx.editor,
                "proof720",
                "succeeded",
                Some(b"old-race-output"),
                Some(-60),
            )
            .await?;
        let path2 = format!("/v1/prisms/{prism_id}/versions/2/exports");
        let mut hold = maint.begin_tenant(fx.tenant, None).await?;
        let quota_key = format!("motion-export-quota:{}", fx.tenant.as_uuid());
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(&quota_key)
            .execute(hold.conn())
            .await?;
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let regen_fut = async {
            barrier.wait().await;
            fx.call(
                Method::POST,
                &path2,
                Some(&fx.tok_editor),
                Some(&job_body("proof720")),
                Some("k-race-regen"),
            )
            .await
        };
        let fresh_fut = async {
            barrier.wait().await;
            fx.call(
                Method::POST,
                &path1,
                Some(&fx.tok_editor2),
                Some(&job_body("delivery1080")),
                Some("k-race-fresh"),
            )
            .await
        };
        tokio::pin!(regen_fut);
        tokio::pin!(fresh_fut);
        let early = tokio::time::timeout(std::time::Duration::from_millis(120), async {
            tokio::select! {
                result = &mut regen_fut => Some(result),
                result = &mut fresh_fut => Some(result),
            }
        })
        .await;
        assert!(
            early.is_err(),
            "quota lock did not serialize concurrent regeneration and create"
        );
        hold.commit().await?;
        let (r, f) = tokio::join!(&mut regen_fut, &mut fresh_fut);
        let (status_r, value_r, headers_r) = r?;
        let (status_f, value_f, headers_f) = f?;
        assert_eq!(active_exports(&fx).await?, 2);
        match (status_r, status_f) {
            (StatusCode::ACCEPTED, StatusCode::TOO_MANY_REQUESTS)
            | (StatusCode::TOO_MANY_REQUESTS, StatusCode::ACCEPTED) => {}
            other => return Err(format!("race outcomes {other:?}: {value_r} {value_f}").into()),
        }
        if status_r == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(error_code(&value_r), "rate_limited");
            assert!(headers_r.get(header::RETRY_AFTER).is_some());
            assert_eq!(export_state(&fx, regen_job).await?.1, 1);
        } else {
            assert_eq!(export_state(&fx, regen_job).await?.1, 2);
        }
        if status_f == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(error_code(&value_f), "rate_limited");
            assert!(headers_f.get(header::RETRY_AFTER).is_some());
        }
    }

    // Simultaneous requests for one corrupt output produce one replacement generation and join.
    {
        let Some(fx) = Fx::new("n07-join").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(1).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        let valid_bytes = b"join-valid-output";
        let job = fx
            .seed_export(
                prism_id,
                1,
                fx.editor,
                "proof720",
                "succeeded",
                Some(valid_bytes),
                Some(3600),
            )
            .await?;
        let old_sha = sha256_hex(valid_bytes);
        let old_key =
            motion_export_object_key(&fx.tenant.as_uuid().to_string(), &job.to_string(), &old_sha);
        let corrupt = vec![b'x'; valid_bytes.len()];
        std::fs::write(fx.storage_root.join(&old_key), &corrupt)?;
        let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let first = {
            let barrier = std::sync::Arc::clone(&barrier);
            let fx_ref = &fx;
            let path = &path;
            async move {
                barrier.wait().await;
                fx_ref
                    .call(
                        Method::POST,
                        path,
                        Some(&fx_ref.tok_editor),
                        Some(&job_body("proof720")),
                        Some("k-join-a"),
                    )
                    .await
            }
        };
        let second = {
            let barrier = std::sync::Arc::clone(&barrier);
            let fx_ref = &fx;
            let path = &path;
            async move {
                barrier.wait().await;
                fx_ref
                    .call(
                        Method::POST,
                        path,
                        Some(&fx_ref.tok_editor),
                        Some(&job_body("proof720")),
                        Some("k-join-b"),
                    )
                    .await
            }
        };
        let (a, b) = tokio::join!(first, second);
        let (status_a, value_a, _) = a?;
        let (status_b, value_b, _) = b?;
        assert_eq!(status_a, StatusCode::ACCEPTED, "{value_a}");
        assert_eq!(status_b, StatusCode::ACCEPTED, "{value_b}");
        assert_eq!(value_a.get("id"), value_b.get("id"));
        assert_eq!(
            value_a.get("id").and_then(Value::as_str),
            Some(job.to_string().as_str())
        );
        assert_eq!(
            value_a.get("status").and_then(Value::as_str),
            Some("queued")
        );
        assert_eq!(count_exports(&fx, prism_id).await?, 1);
        assert_eq!(request_count(&fx, job).await?, 1);
        assert_eq!(export_state(&fx, job).await?.1, 2);
        assert_eq!(deletion_count(&maint, &fx, &old_key).await?, 1);
    }
    Ok(())
}

#[tokio::test]
async fn regeneration_reserves_requesters_quota_before_fresh_create() -> Result<(), BoxError> {
    // Regeneration first: the requeued job consumes B's single active-editor slot.
    {
        let Some(fx) = Fx::new("n07-order-regen-first").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(2).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        let expired = fx
            .seed_export(
                prism_id,
                1,
                fx.owner,
                "proof720",
                "succeeded",
                Some(b"old-forward-output"),
                Some(-60),
            )
            .await?;
        let v1 = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let v2 = format!("/v1/prisms/{prism_id}/versions/2/exports");
        let body = job_body("proof720");
        let (status, regen, _) = fx
            .call(
                Method::POST,
                &v1,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-order-regen-first"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
        assert_eq!(
            regen.get("id").and_then(Value::as_str),
            Some(expired.to_string().as_str())
        );
        let (state, generation, _, _) = export_state(&fx, expired).await?;
        assert_eq!(state, "queued");
        assert_eq!(generation, 2);
        assert_eq!(active_exports(&fx).await?, 1);
        let (requester, request_id): (Uuid, String) = {
            let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
            let row = sqlx::query_as(
                "SELECT requester_user_id, request_id FROM prism_motion_exports \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant.as_uuid())
            .bind(expired)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            row
        };
        assert_eq!(requester, fx.editor.as_uuid());
        assert_ne!(request_id, "req-seed");
        let (status, limited, headers) = fx
            .call(
                Method::POST,
                &v2,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-order-fresh-after-regen"),
            )
            .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
        assert_eq!(error_code(&limited), "rate_limited");
        assert!(headers.get(header::RETRY_AFTER).is_some());
        assert_eq!(active_exports(&fx).await?, 1);
        assert_eq!(count_exports(&fx, prism_id).await?, 1);
    }

    // Fresh create first: the fresh job consumes B's slot and regeneration is refused without
    // mutating the expired row.
    {
        let Some(fx) = Fx::new("n07-order-fresh-first").await? else {
            return Ok(());
        };
        let prism_id = fx.create_prism(2).await?;
        fx.grant(prism_id, fx.editor, "edit").await?;
        let expired = fx
            .seed_export(
                prism_id,
                1,
                fx.owner,
                "proof720",
                "succeeded",
                Some(b"old-reverse-output"),
                Some(-60),
            )
            .await?;
        let v1 = format!("/v1/prisms/{prism_id}/versions/1/exports");
        let v2 = format!("/v1/prisms/{prism_id}/versions/2/exports");
        let body = job_body("proof720");
        let (status, fresh, _) = fx
            .call(
                Method::POST,
                &v2,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-order-fresh-first"),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{fresh}");
        assert_eq!(active_exports(&fx).await?, 1);
        assert_eq!(count_exports(&fx, prism_id).await?, 2);
        let (status, limited, headers) = fx
            .call(
                Method::POST,
                &v1,
                Some(&fx.tok_editor),
                Some(&body),
                Some("k-order-regen-after-fresh"),
            )
            .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
        assert_eq!(error_code(&limited), "rate_limited");
        assert!(headers.get(header::RETRY_AFTER).is_some());
        assert_eq!(active_exports(&fx).await?, 1);
        assert_eq!(count_exports(&fx, prism_id).await?, 2);
        let (state, generation, key, _) = export_state(&fx, expired).await?;
        assert_eq!(state, "succeeded");
        assert_eq!(generation, 1);
        assert!(key.is_some());
    }
    Ok(())
}

#[tokio::test]
async fn regeneration_ignores_old_requesters_unrelated_active_job() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n07-old-owner-slot").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(2).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let unrelated = fx
        .seed_export(prism_id, 2, fx.owner, "delivery1080", "queued", None, None)
        .await?;
    let expired = fx
        .seed_export(
            prism_id,
            1,
            fx.owner,
            "proof720",
            "succeeded",
            Some(b"old-owner-output"),
            Some(-60),
        )
        .await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body = job_body("proof720");
    let (status, regen, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-regen-independent-slot"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
    assert_eq!(
        regen.get("id").and_then(Value::as_str),
        Some(expired.to_string().as_str())
    );
    let (state, generation, _, _) = export_state(&fx, expired).await?;
    assert_eq!(state, "queued");
    assert_eq!(generation, 2);
    assert_eq!(active_exports(&fx).await?, 2);
    let (old_requester, old_status): (Uuid, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT requester_user_id, status FROM prism_motion_exports \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(unrelated)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(old_requester, fx.owner.as_uuid());
    assert_eq!(old_status, "queued");

    // B's regenerated job now occupies B's only editor slot, so a fresh key is refused.
    let fresh_path = format!("/v1/prisms/{prism_id}/versions/2/exports");
    let (status, limited, headers) = fx
        .call(
            Method::POST,
            &fresh_path,
            Some(&fx.tok_editor),
            Some(&body),
            Some("k-fresh-after-independent-slot"),
        )
        .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
    assert_eq!(error_code(&limited), "rate_limited");
    assert!(headers.get(header::RETRY_AFTER).is_some());
    assert_eq!(active_exports(&fx).await?, 2);
    Ok(())
}

#[tokio::test]
async fn regeneration_race_with_fresh_key_accepts_one_requester_slot() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n07-regen-fresh-race").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(2).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    let expired = fx
        .seed_export(
            prism_id,
            1,
            fx.owner,
            "proof720",
            "succeeded",
            Some(b"old-race-output"),
            Some(-60),
        )
        .await?;
    let v1 = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let v2 = format!("/v1/prisms/{prism_id}/versions/2/exports");
    let body = job_body("proof720");
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let regen_fut = {
        let barrier = std::sync::Arc::clone(&barrier);
        let fx_ref = &fx;
        let v1 = &v1;
        let body = &body;
        async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    v1,
                    Some(&fx_ref.tok_editor),
                    Some(body),
                    Some("k-race-regen-same-b"),
                )
                .await
        }
    };
    let fresh_fut = {
        let barrier = std::sync::Arc::clone(&barrier);
        let fx_ref = &fx;
        let v2 = &v2;
        let body = &body;
        async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    v2,
                    Some(&fx_ref.tok_editor),
                    Some(body),
                    Some("k-race-fresh-same-b"),
                )
                .await
        }
    };
    let (regen_result, fresh_result) = tokio::join!(regen_fut, fresh_fut);
    let (regen_status, regen_value, regen_headers) = regen_result?;
    let (fresh_status, fresh_value, fresh_headers) = fresh_result?;
    match (regen_status, fresh_status) {
        (StatusCode::ACCEPTED, StatusCode::TOO_MANY_REQUESTS) => {
            assert_eq!(error_code(&fresh_value), "rate_limited");
            assert!(fresh_headers.get(header::RETRY_AFTER).is_some());
            let (state, generation, _, _) = export_state(&fx, expired).await?;
            assert_eq!(state, "queued");
            assert_eq!(generation, 2);
            assert_eq!(count_exports(&fx, prism_id).await?, 1);
        }
        (StatusCode::TOO_MANY_REQUESTS, StatusCode::ACCEPTED) => {
            assert_eq!(error_code(&regen_value), "rate_limited");
            assert!(regen_headers.get(header::RETRY_AFTER).is_some());
            let (state, generation, key, _) = export_state(&fx, expired).await?;
            assert_eq!(state, "succeeded");
            assert_eq!(generation, 1);
            assert!(key.is_some());
            assert_eq!(count_exports(&fx, prism_id).await?, 2);
        }
        other => return Err(format!("unexpected race outcomes {other:?}").into()),
    }
    assert_eq!(active_exports(&fx).await?, 1);
    Ok(())
}

#[tokio::test]
async fn regenerated_job_cancel_follows_new_requester() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n07-regen-cancel").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(2).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.editor2, "edit").await?;
    let expired = fx
        .seed_export(
            prism_id,
            1,
            fx.editor,
            "proof720",
            "succeeded",
            Some(b"old-cancel-output"),
            Some(-60),
        )
        .await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body = job_body("proof720");
    let (status, regen, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor2),
            Some(&body),
            Some("k-regen-cancel"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
    assert_eq!(
        regen.get("id").and_then(Value::as_str),
        Some(expired.to_string().as_str())
    );
    let job_path = format!("/v1/prisms/{prism_id}/exports/{expired}");

    // Old requester A can only cancel its own old request row, never B's regenerated job.
    let (status, _, _) = fx
        .call(Method::DELETE, &job_path, Some(&fx.tok_editor), None, None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (state, generation, _, _) = export_state(&fx, expired).await?;
    assert_eq!(state, "queued");
    assert_eq!(generation, 2);
    let (cancel_requested, requester): (bool, Uuid) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT cancel_requested, requester_user_id FROM prism_motion_exports \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(expired)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert!(!cancel_requested);
    assert_eq!(requester, fx.editor2.as_uuid());
    let (a_cancelled, b_cancelled): (bool, bool) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let rows: Vec<(Uuid, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT requester_user_id, cancelled_at FROM prism_motion_export_requests \
             WHERE tenant_id = $1 AND export_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(expired)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        let a = rows
            .iter()
            .find(|row| row.0 == fx.editor.as_uuid())
            .and_then(|row| row.1)
            .is_some();
        let b = rows
            .iter()
            .find(|row| row.0 == fx.editor2.as_uuid())
            .and_then(|row| row.1)
            .is_some();
        (a, b)
    };
    assert!(a_cancelled);
    assert!(!b_cancelled);

    // Positive control: the new requester B can cancel its own regenerated job.
    let (status, _, _) = fx
        .call(Method::DELETE, &job_path, Some(&fx.tok_editor2), None, None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(export_state(&fx, expired).await?.0, "cancelled");
    Ok(())
}

#[tokio::test]
async fn regenerated_job_publishes_with_new_requesters_rights() -> Result<(), BoxError> {
    let Some(maint) = connect_maint().await? else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n07-regen-publish").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.editor2, "edit").await?;
    let project_id = insert_project(&fx, fx.owner, None).await?;
    set_project_grant(&fx, project_id, fx.editor, true).await?;
    set_project_grant(&fx, project_id, fx.editor2, true).await?;
    let audio_bytes = b"shared-regeneration-audio";
    let audio_file = Uuid::now_v7();
    let audio_key = format!(
        "tenants/{}/projects/{project_id}/files/{audio_file}/bed.wav",
        fx.tenant.as_uuid()
    );
    insert_project_file(
        &fx,
        project_id,
        fx.owner,
        audio_file,
        "bed.wav",
        "audio/wav",
        audio_bytes,
        &audio_key,
    )
    .await?;
    let audio_config = format!("object:{audio_key}:{}", audio_bytes.len());
    let expired = fx
        .seed_export(
            prism_id,
            1,
            fx.editor,
            "proof720",
            "succeeded",
            Some(b"old-audio-output"),
            Some(-60),
        )
        .await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET audio_config = $3, audio_object_key = $4, audio_mime = 'audio/wav', \
                 audio_byte_size = $5, audio_sha256 = NULL, audio_file_id = $6, \
                 audio_source_kind = 'project_file', audio_authorized_user_id = $7 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(expired)
        .bind(&audio_config)
        .bind(&audio_key)
        .bind(i64::try_from(audio_bytes.len())?)
        .bind(audio_file)
        .bind(fx.editor.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    insert_existing_usage(&fx, expired).await?;

    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body = json!({"format": "mp4", "profile": "proof720", "audioFileId": audio_file});
    let (status, regen, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor2),
            Some(&body),
            Some("k-regen-publish"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
    assert_eq!(
        regen.get("id").and_then(Value::as_str),
        Some(expired.to_string().as_str())
    );
    let (state, generation, _, _) = export_state(&fx, expired).await?;
    assert_eq!(state, "queued");
    assert_eq!(generation, 2);
    let (requester, request_id, audio_actor, source_kind, file_id): (
        Uuid,
        String,
        Uuid,
        String,
        Uuid,
    ) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT requester_user_id, request_id, audio_authorized_user_id, \
                    audio_source_kind, audio_file_id \
             FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(expired)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(requester, fx.editor2.as_uuid());
    assert_ne!(request_id, "req-seed");
    assert_eq!(audio_actor, fx.editor2.as_uuid());
    assert_eq!(source_kind, "project_file");
    assert_eq!(file_id, audio_file);

    // Old requester A loses both Prism edit and project audio access; publication must be governed
    // by B's live edit, request and audio rights, while one prior debit remains one debit.
    fx.grant(prism_id, fx.editor, "view").await?;
    set_project_grant(&fx, project_id, fx.editor, false).await?;
    let new_bytes = b"regenerated-with-b-audio";
    publish_regeneration(&fx, &maint, expired, new_bytes).await?;
    assert_eq!(usage_count(&fx, expired).await?, 1);
    let (state, generation, key, _) = export_state(&fx, expired).await?;
    assert_eq!(state, "succeeded");
    assert_eq!(generation, 2);
    assert!(key.is_some());
    let (status, bytes) = download_bytes(
        &fx,
        &fx.tok_editor2,
        &format!("/v1/prisms/{prism_id}/exports/{expired}/download"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, new_bytes);
    let (status, denied) = download_bytes(
        &fx,
        &fx.tok_editor,
        &format!("/v1/prisms/{prism_id}/exports/{expired}/download"),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied:?}");
    assert!(
        denied.is_empty()
            || !denied
                .windows(new_bytes.len())
                .any(|window| window == new_bytes)
    );
    Ok(())
}
