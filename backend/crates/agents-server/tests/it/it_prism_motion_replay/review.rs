use super::child::ReplayChild;
use super::*;

pub(super) async fn check(child: &ReplayChild<'_>) -> Result<(), Box<dyn Error>> {
    let state = child.state;
    let pool = child.pool;
    let app = child.app;
    let tenant = child.tenant;
    let owner = child.owner;
    let owner_token = child.owner_token;

    // Member review: replay survives advanced root revision and pause; fresh refused; changed
    // payload conflicts; revoked grant returns no cached content.
    {
        let prism = state_uuid(state, "/member/prism_id")?;
        let root_key = state_str(state, "/member/root_key")?;
        let root_body = state_body(state, "/member/root_body")?;
        let root_id = state_uuid(state, "/member/root_id")?;
        let reply_key = state_str(state, "/member/reply_key")?;
        let reply_body = state_body(state, "/member/reply_body")?;
        let reply_id = state_uuid(state, "/member/reply_id")?;
        let path = format!("/v1/prisms/{prism}/comments");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE prism_comments SET revision = revision + 1 \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .bind(root_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(root_id.to_string().as_str())
        );
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(reply_id.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&root_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&reply_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed_root = root_body.clone();
        if let Some(map) = changed_root.as_object_mut() {
            map.insert("body".to_owned(), json!("changed root"));
        }
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&changed_root),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut changed_reply = reply_body.clone();
        if let Some(map) = changed_reply.as_object_mut() {
            map.insert("body".to_owned(), json!("changed reply"));
        }
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&changed_reply),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "DELETE FROM resource_grants \
                 WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        let (status, value) = child_call(
            app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }

    // Invite review: replay survives pause; fresh refused; changed payload conflicts; revoked
    // invite returns no cached content.
    {
        let prism = state_uuid(state, "/invite/prism_id")?;
        let path = state_str(state, "/invite/path")?;
        let root_key = state_str(state, "/invite/root_key")?;
        let root_body = state_body(state, "/invite/root_body")?;
        let root_id = state_uuid(state, "/invite/root_id")?;
        let reply_key = state_str(state, "/invite/reply_key")?;
        let reply_body = state_body(state, "/invite/reply_body")?;
        let reply_id = state_uuid(state, "/invite/reply_id")?;
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(root_id.to_string().as_str())
        );
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(reply_id.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&root_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&reply_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed_root = root_body.clone();
        if let Some(map) = changed_root.as_object_mut() {
            map.insert("body".to_owned(), json!("changed guest root"));
        }
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&changed_root),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut changed_reply = reply_body.clone();
        if let Some(map) = changed_reply.as_object_mut() {
            map.insert("body".to_owned(), json!("changed guest reply"));
        }
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&changed_reply),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE prism_email_invites SET status = 'revoked', updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            None,
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }
    Ok(())
}
