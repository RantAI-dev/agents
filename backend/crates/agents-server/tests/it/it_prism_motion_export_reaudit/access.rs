//! Re-audit export suite split by responsibility.

use super::*;

#[tokio::test]
async fn revoked_motion_inputs_stop_export_and_delivery() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n02-revoked").await? else {
        return Ok(());
    };
    let project_id = insert_project(&fx, fx.owner, Some(fx.editor)).await?;
    let audio_bytes = b"raw-audio-bed-bytes";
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

    let image_bytes = b"source-image-bytes";
    let image_sha = sha256_hex(image_bytes);
    let image_file = Uuid::now_v7();
    let image_key = format!(
        "tenants/{}/uploads/{image_file}/pack.png",
        fx.tenant.as_uuid()
    );
    insert_chat_image(
        &fx,
        fx.editor,
        image_file,
        image_bytes,
        &image_sha,
        &image_key,
        3600,
    )
    .await?;
    let scene = image_scene(image_file, &image_sha, image_bytes.len());
    let body_text = scene.to_string();
    let (prism_id, manifest) = create_prism_with_scene(&fx, &scene, 1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    seed_version_file(
        &fx,
        prism_id,
        1,
        "pack",
        image_file,
        "chat_attachment",
        fx.editor,
        &image_sha,
        "image/png",
        image_bytes,
    )
    .await?;
    let still_bytes = b"normalized-still-bytes";
    let still_sha = seed_still(&fx, prism_id, 1, "pack", &image_sha, still_bytes).await?;
    let mut still_hashes = BTreeMap::new();
    still_hashes.insert("pack".to_owned(), still_sha);
    let typed = validate_scene(body_text.as_bytes(), ValidateOptions { max_schema: 2 })?;
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&still_hashes);
    let build = computed_build(&body_text, &typed, &still_hashes, &font, ENGINE_FINGERPRINT);
    insert_artifact(
        &fx,
        prism_id,
        1,
        &manifest,
        "ready",
        &font,
        Some(&media),
        Some(&build),
        ENGINE_FINGERPRINT,
    )
    .await?;

    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let with_audio = json!({
        "format": "mp4", "profile": "proof720", "audioFileId": audio_file
    });
    // Revoking the shared project grant stops admission before any job or reference exists.
    set_project_grant(&fx, project_id, fx.editor, false).await?;
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&with_audio),
            Some("n02-audio-revoked"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    assert_eq!(count_exports(&fx, prism_id).await?, 0);
    set_project_grant(&fx, project_id, fx.editor, true).await?;

    // Expiring the image grant also refuses admission without creating a job.
    set_chat_expiry(&fx, image_file, true).await?;
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&job_body("proof720")),
            Some("n02-image-expired"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(count_exports(&fx, prism_id).await?, 0);
    set_chat_expiry(&fx, image_file, false).await?;

    // Positive control: authorized owner-free editor creates the job and stores audio identity.
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&with_audio),
            Some("n02-valid"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row: (Option<Uuid>, Option<String>, Option<Uuid>, String) = sqlx::query_as(
            "SELECT audio_file_id, audio_source_kind, audio_authorized_user_id, audio_config \
             FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(row.0, Some(audio_file));
        assert_eq!(row.1.as_deref(), Some("project_file"));
        assert_eq!(row.2, Some(fx.editor.as_uuid()));
        assert_eq!(row.3, format!("object:{audio_key}:{}", audio_bytes.len()));
    }
    let output = b"verified-mp4-bytes";
    finish_export_row(&fx, job, output).await?;
    let download_path = format!("/v1/prisms/{prism_id}/exports/{job}/download");
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    // Revoked image or audio grant after creation stops cached delivery with no bytes.
    set_chat_expiry(&fx, image_file, true).await?;
    let (status, leaked) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(leaked.is_empty() || !leaked.windows(output.len()).any(|w| w == output));
    set_chat_expiry(&fx, image_file, false).await?;
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    set_project_grant(&fx, project_id, fx.editor, false).await?;
    let (status, leaked) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(leaked.is_empty() || !leaked.windows(output.len()).any(|w| w == output));
    set_project_grant(&fx, project_id, fx.editor, true).await?;
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    // Version eligibility is rechecked at cached delivery too.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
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
    let (status, leaked) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(leaked.is_empty() || !leaked.windows(output.len()).any(|w| w == output));
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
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
    let (status, bytes) = download_bytes(&fx, &fx.tok_editor, &download_path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);
    Ok(())
}

#[tokio::test]
async fn cached_audio_reference_requires_live_frozen_rights() -> Result<(), BoxError> {
    let Some(maint) = connect_maint().await? else {
        return Ok(());
    };
    let Some(fx) = Fx::new("n02-cache-audio").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.editor2, "edit").await?;

    let raw = b"duplicate-digest-audio-bed";
    let digest = sha256_hex(raw);
    let file_a = Uuid::now_v7();
    let key_a = format!("tenants/{}/uploads/{file_a}/bed.wav", fx.tenant.as_uuid());
    insert_chat_audio(&fx, fx.editor, file_a, raw, &digest, &key_a, 3600).await?;
    let file_b = Uuid::now_v7();
    let key_b = format!("tenants/{}/uploads/{file_b}/bed.wav", fx.tenant.as_uuid());
    insert_chat_audio(&fx, fx.editor2, file_b, raw, &digest, &key_b, 3600).await?;

    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body_a = json!({"format": "mp4", "profile": "proof720", "audioFileId": file_a});
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body_a),
            Some("k-audio-a"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let old_bytes = b"old-audio-export-bytes";
    let old_key = finish_export_row(&fx, job, old_bytes).await?;
    assert_eq!(export_state(&fx, job).await?.0, "succeeded");

    // Control: while A's frozen chat audio authorization is live, B's duplicate digest can hit
    // the verified cache without creating a regeneration or changing the job identity.
    let body_b = json!({"format": "mp4", "profile": "proof720", "audioFileId": file_b});
    let (status, hit, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor2),
            Some(&body_b),
            Some("k-audio-b-hit"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{hit}");
    assert_eq!(hit.get("status").and_then(Value::as_str), Some("succeeded"));
    assert_eq!(
        hit.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    assert_eq!(export_state(&fx, job).await?.1, 1);
    assert_eq!(count_exports(&fx, prism_id).await?, 1);

    // Expiring A's authorization blocks A from obtaining a new reference to the old job...
    set_chat_expiry(&fx, file_a, true).await?;
    let before_requests = request_count(&fx, job).await?;
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body_a),
            Some("k-audio-a-expired"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    assert_eq!(request_count(&fx, job).await?, before_requests);

    // ...and B's duplicate digest under another authorization must not return the old
    // inaccessible reference: it requeues a generation owned and audio-authorized by B.
    let (status, regen, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor2),
            Some(&body_b),
            Some("k-audio-b-regen"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{regen}");
    assert_eq!(regen.get("status").and_then(Value::as_str), Some("queued"));
    assert_eq!(
        regen.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    let (state, generation, key, _) = export_state(&fx, job).await?;
    assert_eq!(state, "queued");
    assert_eq!(generation, 2);
    assert!(key.is_none());
    assert_eq!(deletion_count(&maint, &fx, &old_key).await?, 1);
    let (requester, audio_actor, source_kind, audio_file, audio_config): (
        Uuid,
        Uuid,
        String,
        Uuid,
        String,
    ) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT requester_user_id, audio_authorized_user_id, audio_source_kind, \
                    audio_file_id, audio_config \
             FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(requester, fx.editor2.as_uuid());
    assert_eq!(audio_actor, fx.editor2.as_uuid());
    assert_eq!(source_kind, "chat_attachment");
    assert_eq!(audio_file, file_b);
    assert_eq!(audio_config, format!("sha256:{digest}"));

    // Publishing the new generation validates B's live edit, request and audio authorization.
    let new_bytes = b"b-regenerated-audio-export-bytes";
    publish_regeneration(&fx, &maint, job, new_bytes).await?;
    assert_eq!(usage_count(&fx, job).await?, 1);
    let (state, generation, key, _) = export_state(&fx, job).await?;
    assert_eq!(state, "succeeded");
    assert_eq!(generation, 2);
    assert!(key.is_some());
    let (status, bytes) = download_bytes(
        &fx,
        &fx.tok_editor2,
        &format!("/v1/prisms/{prism_id}/exports/{job}/download"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, new_bytes);
    assert_ne!(bytes, old_bytes);
    Ok(())
}

#[tokio::test]
async fn active_cached_audio_with_revoked_frozen_rights_is_refused() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("n02-active-cache-audio").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(1).await?;
    fx.grant(prism_id, fx.editor, "edit").await?;
    fx.grant(prism_id, fx.editor2, "edit").await?;
    let raw = b"active-duplicate-digest-audio";
    let digest = sha256_hex(raw);
    let file_a = Uuid::now_v7();
    let key_a = format!("tenants/{}/uploads/{file_a}/bed.wav", fx.tenant.as_uuid());
    insert_chat_audio(&fx, fx.editor, file_a, raw, &digest, &key_a, 3600).await?;
    let file_b = Uuid::now_v7();
    let key_b = format!("tenants/{}/uploads/{file_b}/bed.wav", fx.tenant.as_uuid());
    insert_chat_audio(&fx, fx.editor2, file_b, raw, &digest, &key_b, 3600).await?;
    let path = format!("/v1/prisms/{prism_id}/versions/1/exports");
    let body_a = json!({"format": "mp4", "profile": "proof720", "audioFileId": file_a});
    let (status, created, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor),
            Some(&body_a),
            Some("k-active-audio-a"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    assert_eq!(active_exports(&fx).await?, 1);
    assert_eq!(request_count(&fx, job).await?, 1);

    // B's active cache hit with valid duplicate digest must not return a reference to a job
    // whose frozen audio authorization (A) was revoked.
    set_chat_expiry(&fx, file_a, true).await?;
    let body_b = json!({"format": "mp4", "profile": "proof720", "audioFileId": file_b});
    let (status, denied, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor2),
            Some(&body_b),
            Some("k-active-audio-b-denied"),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    assert_eq!(request_count(&fx, job).await?, 1);

    // Positive control: restoring A's live grant allows B to join the one active job.
    set_chat_expiry(&fx, file_a, false).await?;
    let (status, joined, _) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_editor2),
            Some(&body_b),
            Some("k-active-audio-b-joined"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{joined}");
    assert_eq!(
        joined.get("id").and_then(Value::as_str),
        Some(job.to_string().as_str())
    );
    assert_eq!(joined.get("status").and_then(Value::as_str), Some("queued"));
    assert_eq!(request_count(&fx, job).await?, 2);
    assert_eq!(active_exports(&fx).await?, 1);
    Ok(())
}
