use super::child::ReplayChild;
use super::*;

pub(super) async fn check(child: &ReplayChild<'_>) -> Result<(), Box<dyn Error>> {
    let state = child.state;
    let pool = child.pool;
    let app = child.app;
    let tenant = child.tenant;
    let owner = child.owner;
    let owner_token = child.owner_token;

    // Proposal creation: replay survives pause and advanced head; fresh refused; changed payload
    // conflicts; revoked grant returns no cached content.
    {
        let prism = state_uuid(state, "/proposal_create/prism_id")?;
        let path = state_str(state, "/proposal_create/path")?;
        let key = state_str(state, "/proposal_create/key")?;
        let body = state_body(state, "/proposal_create/body")?;
        let proposal = state_uuid(state, "/proposal_create/proposal_id")?;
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
            Some(proposal.to_string().as_str())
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
        let mut changed = body.clone();
        if let Some(map) = changed.as_object_mut() {
            map.insert("instruction".to_owned(), json!("Changed instruction"));
        }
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
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }

    // Acceptance: replay survives pause and advanced head; fresh refused; changed payload
    // conflicts; deleted target returns no cached content.
    {
        let prism = state_uuid(state, "/proposal_accept/prism_id")?;
        let path = state_str(state, "/proposal_accept/path")?;
        let key = state_str(state, "/proposal_accept/key")?;
        let body = state_body(state, "/proposal_accept/body")?;
        let version_id = state_uuid(state, "/proposal_accept/version_id")?;
        let (status, value) = child_call(
            app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(value.get("version").and_then(Value::as_i64), Some(2));
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(version_id.to_string().as_str())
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
        let mut changed = body.clone();
        if let Some(map) = changed.as_object_mut() {
            map.insert("resolveRootIds".to_owned(), json!([]));
        }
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
        sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(tenant.as_uuid())
            .bind(prism)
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
