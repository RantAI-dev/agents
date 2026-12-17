use super::child::ReplayChild;
use super::*;

pub(super) async fn check(child: &ReplayChild<'_>) -> Result<(), Box<dyn Error>> {
    let state = child.state;
    let pool = child.pool;
    let app = child.app;
    let tenant = child.tenant;
    let owner = child.owner;
    let owner_token = child.owner_token;
    let viewer_token = child.viewer_token;

    // Creation: replay before switch; fresh refused; changed payload conflicts; workspace feature
    // revocation denies cached content.
    {
        let key = state_str(state, "/creation/key")?;
        let body = state_body(state, "/creation/body")?;
        let prism = state_uuid(state, "/creation/prism_id")?;
        let original = state_body(state, "/creation/response")?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(prism.to_string().as_str())
        );
        assert_eq!(value, original, "creation replay changed its response");
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed = body.clone();
        if let Some(map) = changed.as_object_mut() {
            map.insert("title".to_owned(), json!("Changed payload"));
        }
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&changed),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");

        // Replay positive control, then deletion and grant revocation each deny cached content.
        let deleted_key = state_str(state, "/creation_deleted/key")?;
        let deleted_body = state_body(state, "/creation_deleted/body")?;
        let deleted_prism = state_uuid(state, "/creation_deleted/prism_id")?;
        let deleted_original = state_body(state, "/creation_deleted/response")?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&deleted_body),
            Some(deleted_key),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, deleted_original);
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        let updated =
            sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
                .bind(tenant.as_uuid())
                .bind(deleted_prism)
                .execute(tx.conn())
                .await?;
        assert_eq!(updated.rows_affected(), 1);
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&deleted_body),
            Some(deleted_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");

        let revoked_key = state_str(state, "/creation_revoked/key")?;
        let revoked_body = state_body(state, "/creation_revoked/body")?;
        let revoked_prism = state_uuid(state, "/creation_revoked/prism_id")?;
        let revoked_original = state_body(state, "/creation_revoked/response")?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&revoked_body),
            Some(revoked_key),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, revoked_original);
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        let removed = sqlx::query(
            "DELETE FROM resource_grants \
                 WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(revoked_prism)
        .execute(tx.conn())
        .await?;
        assert!(removed.rows_affected() >= 1);
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&revoked_body),
            Some(revoked_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");

        // A deletion holding the row lock blocks replay until commit, then returns 404.
        let concurrent_key = state_str(state, "/creation_concurrent/key")?.to_owned();
        let concurrent_body = state_body(state, "/creation_concurrent/body")?;
        let concurrent_prism = state_uuid(state, "/creation_concurrent/prism_id")?;
        let concurrent_original = state_body(state, "/creation_concurrent/response")?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&concurrent_body),
            Some(&concurrent_key),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, concurrent_original);
        let mut delete_tx = pool.begin_tenant(tenant, Some(owner)).await?;
        let updated =
            sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
                .bind(tenant.as_uuid())
                .bind(concurrent_prism)
                .execute(delete_tx.conn())
                .await?;
        assert_eq!(updated.rows_affected(), 1);
        let replay_app = app.clone();
        let replay_token = viewer_token.to_owned();
        let replay_key = concurrent_key.clone();
        let replay_body = concurrent_body.clone();
        let mut replay = tokio::spawn(async move {
            child_call(
                &replay_app,
                Method::POST,
                "/v1/prisms",
                Some(&replay_token),
                Some(&replay_body),
                Some(&replay_key),
            )
            .await
            .map_err(|error| error.to_string())
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut replay)
                .await
                .is_err(),
            "creation replay did not wait for the live delete lock"
        );
        delete_tx.commit().await?;
        let (status, value) = replay
            .await
            .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
            .map_err(|error| -> Box<dyn Error> { error.into() })?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");

        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "INSERT INTO tenant_feature_policies \
                   (tenant_id, allow_member_prisms_page, updated_at) \
                 VALUES ($1, false, now()) \
                 ON CONFLICT (tenant_id) DO UPDATE SET \
                   allow_member_prisms_page = false, updated_at = now()",
        )
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "permission_denied");
        assert!(
            value.get("id").is_none(),
            "revoked feature returned cached identity"
        );
    }

    // Draft: replay before revision and switch; fresh refused; changed payload conflicts; deleted
    // chat returns no cached content.
    {
        let key = state_str(state, "/draft/key")?;
        let body = state_body(state, "/draft/body")?;
        let path = state_str(state, "/draft/path")?;
        let chat = state_uuid(state, "/draft/chat_id")?;
        let storyboard = state_uuid(state, "/draft/storyboard_id")?;
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_storyboards SET revision = revision + 1 \
                 WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(storyboard)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(storyboard.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let changed = json!({"expectedRevision": 999});
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&changed),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE chat_sessions SET deleted_at = now() \
                 WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(chat)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }
    Ok(())
}
