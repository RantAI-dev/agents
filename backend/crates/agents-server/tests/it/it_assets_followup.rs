//! Follow-up P0 shared asset tests: fact-bound confirmations, project image uploads with bounded
//! lazy legacy registration, and pin-carrying direct/repair version writes.
#![allow(
    clippy::indexing_slicing,
    reason = "integration tests read fixed JSON fixture pointers"
)]
use crate::common::*;
use crate::it_assets::{
    Env, TINY_PNG, TestResult, confirm_token, drain_asset_jobs, post_message, principal, promote,
    seed_prism_version, setup, upload_png,
};

use agents_server::AppState;
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn asset_confirm_tokens_bind_actor_and_current_audience() -> TestResult {
    let Some(env) = setup("assets-confirm-tokens").await? else {
        return Ok(());
    };
    let app = &env.app;
    let project: Value = json_expect(
        app,
        Method::POST,
        "/v1/projects",
        &env.owner_token,
        Some(json!({"name": "Confirmations"})),
        StatusCode::CREATED,
    )
    .await?;
    let project_id = id(&project)?;
    let uploaded = json_expect(
        app,
        Method::POST,
        &format!("/v1/projects/{project_id}/files"),
        &env.owner_token,
        Some(json!({
            "filename": "shared.png",
            "dataBase64": STANDARD.encode(TINY_PNG),
        })),
        StatusCode::CREATED,
    )
    .await?;
    let file_id = id(&uploaded)?;
    drain_asset_jobs(&env, env.tenant).await?;
    let asset_id: Uuid = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets \
             WHERE tenant_id = $1 AND source_kind = 'project_file' AND source_id = $2",
        )
        .bind(env.tenant.as_uuid())
        .bind(file_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        agents_db::rbac::RbacStore::upsert_resource_grant(
            &mut tx,
            "project",
            project_id,
            agents_db::rbac::PrincipalKind::User,
            env.peer.as_uuid(),
            agents_db::rbac::AccessLevel::Edit,
        )
        .await?;
        sqlx::query(
            "UPDATE org_roles SET permissions = ARRAY['prism.view', 'project.view', 'project.edit'] \
             WHERE tenant_id = $1 AND slug = 'member_tools'",
        )
        .bind(env.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // First call returns the impact summary and a token instead of accepting a boolean.
    let (status, challenge) = promote(
        app,
        &env.owner_token,
        project_id,
        "confirm-owner",
        json!({"assetId": asset_id}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{challenge}");
    assert_eq!(
        challenge["error"]["code"],
        json!("approval_required"),
        "{challenge}"
    );
    let owner_token = confirm_token(&challenge)?;
    let original_fingerprint = challenge
        .pointer("/error/details/audience/fingerprint")
        .and_then(Value::as_str)
        .ok_or("audience fingerprint missing")?
        .to_owned();
    assert!(challenge["error"]["details"]["audience"]["grants"].is_array());
    assert!(challenge["error"]["details"]["affectedArtifacts"].is_object());

    // Another actor cannot reuse this user's token, even with the same destination and audience.
    let (peer_status, peer_challenge) = promote(
        app,
        &env.peer_token,
        project_id,
        "confirm-peer",
        json!({"assetId": asset_id, "confirmToken": owner_token}),
    )
    .await?;
    assert_eq!(peer_status, StatusCode::CONFLICT, "{peer_challenge}");
    assert_eq!(
        peer_challenge["error"]["code"],
        json!("approval_required"),
        "{peer_challenge}"
    );
    let peer_token = confirm_token(&peer_challenge)?;
    assert_ne!(peer_token, owner_token, "tokens are bound to the actor");

    // Changing the destination project audience invalidates the old token and issues a fresh one.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        agents_db::rbac::RbacStore::upsert_resource_grant(
            &mut tx,
            "project",
            project_id,
            agents_db::rbac::PrincipalKind::User,
            env.peer.as_uuid(),
            agents_db::rbac::AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
    }
    let (stale_status, stale) = promote(
        app,
        &env.owner_token,
        project_id,
        "confirm-owner",
        json!({"assetId": asset_id, "confirmToken": owner_token}),
    )
    .await?;
    assert_eq!(stale_status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(
        stale["error"]["code"],
        json!("approval_required"),
        "{stale}"
    );
    let new_fingerprint = stale
        .pointer("/error/details/audience/fingerprint")
        .and_then(Value::as_str)
        .ok_or("fresh audience fingerprint missing")?;
    assert_ne!(new_fingerprint, original_fingerprint);
    let fresh_token = confirm_token(&stale)?;
    assert_ne!(
        fresh_token, owner_token,
        "fresh token after audience change"
    );
    let (confirmed_status, confirmed) = promote(
        app,
        &env.owner_token,
        project_id,
        "confirm-owner",
        json!({"assetId": asset_id, "confirmToken": fresh_token}),
    )
    .await?;
    assert_eq!(confirmed_status, StatusCode::CREATED, "{confirmed}");
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn project_image_uploads_register_assets_and_lazy_legacy_rows_are_bounded() -> TestResult {
    let Some(env) = setup("assets-project-uploads").await? else {
        return Ok(());
    };
    let app = &env.app;
    let project: Value = json_expect(
        app,
        Method::POST,
        "/v1/projects",
        &env.owner_token,
        Some(json!({"name": "Project Images"})),
        StatusCode::CREATED,
    )
    .await?;
    let project_id = id(&project)?;

    let uploaded = json_expect(
        app,
        Method::POST,
        &format!("/v1/projects/{project_id}/files"),
        &env.owner_token,
        Some(json!({
            "filename": "logo.png",
            "dataBase64": STANDARD.encode(TINY_PNG),
        })),
        StatusCode::CREATED,
    )
    .await?;
    let file_id = id(&uploaded)?;
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let asset_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets \
             WHERE tenant_id = $1 AND source_kind = 'project_file' AND source_id = $2",
        )
        .bind(env.tenant.as_uuid())
        .bind(file_id)
        .fetch_one(tx.conn())
        .await?;
        let bindings: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM asset_bindings \
             WHERE tenant_id = $1 AND asset_id = $2 AND scope_kind = 'project' \
               AND project_id = $3 AND revoked_at IS NULL",
        )
        .bind(env.tenant.as_uuid())
        .bind(asset_id)
        .bind(project_id)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(bindings, 1, "project image needs a project-scoped binding");
        tx.commit().await?;
    }
    let listed = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    let pending = listed["data"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["label"] == json!("logo")))
        .ok_or("uploaded project image asset missing from list")?;
    assert_eq!(pending["origin"], json!("project"));
    assert_eq!(pending["status"], json!("pending"));
    drain_asset_jobs(&env, env.tenant).await?;
    let ready = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    let ready_row = ready["data"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["label"] == json!("logo")))
        .ok_or("ready project asset missing")?;
    assert_eq!(ready_row["status"], json!("ready"));
    assert_eq!(ready_row["width"], json!(1));

    let peer_denied = call(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.peer_token,
        None,
    )
    .await?;
    assert_eq!(peer_denied.status(), StatusCode::NOT_FOUND);
    let outsider_denied = call(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.outsider_token,
        None,
    )
    .await?;
    assert_eq!(outsider_denied.status(), StatusCode::NOT_FOUND);
    let owner_control = call(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(owner_control.status(), StatusCode::OK);
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        agents_db::rbac::RbacStore::upsert_resource_grant(
            &mut tx,
            "project",
            project_id,
            agents_db::rbac::PrincipalKind::User,
            env.peer.as_uuid(),
            agents_db::rbac::AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
    }
    let peer_visible = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.peer_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        peer_visible["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["label"] == json!("logo"))),
        "project viewer sees the uploaded image asset"
    );

    // A pre-existing project image with no asset row registers lazily on the first inventory open.
    let legacy_file = Uuid::now_v7();
    let legacy_key = format!(
        "tenants/{}/projects/{project_id}/files/{legacy_file}/legacy.png",
        env.tenant.as_uuid()
    );
    env.store
        .put(&legacy_key, TINY_PNG, "image/png")
        .await
        .map_err(|_| "store put failed")?;
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        sqlx::query(
            "INSERT INTO project_files \
               (id, tenant_id, project_id, uploaded_by_user_id, filename, content_type, \
                source_kind, size_bytes, object_key, extracted_text, token_estimate, status) \
             VALUES ($1, $2, $3, $4, 'legacy.png', 'image/png', 'file', $5, $6, '', 0, 'ready')",
        )
        .bind(legacy_file)
        .bind(env.tenant.as_uuid())
        .bind(project_id)
        .bind(env.owner.as_uuid())
        .bind(i64::try_from(TINY_PNG.len())?)
        .bind(&legacy_key)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let lazy = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        lazy["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["label"] == json!("legacy"))),
        "{lazy}"
    );
    drain_asset_jobs(&env, env.tenant).await?;
    let lazy_ready = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    let lazy_row = lazy_ready["data"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["label"] == json!("legacy")))
        .ok_or("legacy project image not registered")?;
    assert_eq!(lazy_row["status"], json!("ready"));

    // Lazy registration is bounded per call and project-scoped.
    let bounded_project: Value = json_expect(
        app,
        Method::POST,
        "/v1/projects",
        &env.owner_token,
        Some(json!({"name": "Bounded Legacy"})),
        StatusCode::CREATED,
    )
    .await?;
    let bounded_id = id(&bounded_project)?;
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        for index in 0..33_i64 {
            let legacy_id = Uuid::now_v7();
            let filename = format!("legacy-{index}.png");
            let key = format!(
                "tenants/{}/projects/{bounded_id}/files/{legacy_id}/{filename}",
                env.tenant.as_uuid()
            );
            env.store
                .put(&key, TINY_PNG, "image/png")
                .await
                .map_err(|_| "store put failed")?;
            sqlx::query(
                "INSERT INTO project_files \
                   (id, tenant_id, project_id, uploaded_by_user_id, filename, content_type, \
                    source_kind, size_bytes, object_key, extracted_text, token_estimate, status) \
                 VALUES ($1, $2, $3, $4, $5, 'image/png', 'file', $6, $7, '', 0, 'ready')",
            )
            .bind(legacy_id)
            .bind(env.tenant.as_uuid())
            .bind(bounded_id)
            .bind(env.owner.as_uuid())
            .bind(&filename)
            .bind(i64::try_from(TINY_PNG.len())?)
            .bind(&key)
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }
    let _first = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{bounded_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let after_first = count_project_assets(&mut tx, env.tenant.as_uuid(), bounded_id).await?;
    tx.commit().await?;
    assert_eq!(
        after_first, 32,
        "one inventory call registers a bounded batch"
    );
    let _second = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{bounded_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let after_second = count_project_assets(&mut tx, env.tenant.as_uuid(), bounded_id).await?;
    tx.commit().await?;
    assert_eq!(after_second, 33, "the next call registers the remainder");
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn direct_version_writes_copy_base_pins() -> TestResult {
    let Some(env) = setup("assets-direct-pins").await? else {
        return Ok(());
    };
    let app = &env.app;
    let prism_id = Uuid::now_v7();
    let (asset_id, rendition_id, digest) = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        seed_prism_version(
            &mut tx,
            env.tenant.as_uuid(),
            env.owner.as_uuid(),
            prism_id,
            1,
        )
        .await?;
        let pinned = seed_pinned_asset(
            &mut tx,
            env.tenant.as_uuid(),
            env.owner.as_uuid(),
            prism_id,
            1,
            "asset:a1",
        )
        .await?;
        tx.commit().await?;
        pinned
    };
    let updated = json_expect(
        app,
        Method::POST,
        &format!("/v1/prisms/{prism_id}/versions"),
        &env.owner_token,
        Some(json!({
            "bodyContent": "<html><body>v2</body></html>",
            "expectedBaseVersion": 1,
        })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(updated["version"], json!(2));
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let pinned_v2: Option<(String, Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT handle, asset_id, rendition_id, digest FROM prism_version_assets \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 2",
    )
    .bind(env.tenant.as_uuid())
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        pinned_v2,
        Some(("asset:a1".to_owned(), asset_id, rendition_id, digest)),
        "direct version write must copy the base version's pins unchanged"
    );
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn repair_copies_base_pins_to_the_repaired_version() -> TestResult {
    let Some(env) = setup("assets-repair-pins").await? else {
        return Ok(());
    };
    let app = &env.app;
    let chat_id = id(&json_expect(
        app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": "Repair Pins"})),
        StatusCode::CREATED,
    )
    .await?)?;
    let prism_id = Uuid::now_v7();
    let message_id = Uuid::now_v7();
    let repair_claimed_at = chrono::Utc::now();
    let (asset_id, rendition_id, digest) = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        seed_prism_version(
            &mut tx,
            env.tenant.as_uuid(),
            env.owner.as_uuid(),
            prism_id,
            1,
        )
        .await?;
        let pinned = seed_pinned_asset(
            &mut tx,
            env.tenant.as_uuid(),
            env.owner.as_uuid(),
            prism_id,
            1,
            "asset:a1",
        )
        .await?;
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1",
        )
        .bind(chat_id)
        .fetch_one(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, status) \
             VALUES ($1, $2, $3, $4, 'assistant', '\"<html></html>\"'::jsonb, 'active')",
        )
        .bind(message_id)
        .bind(env.tenant.as_uuid())
        .bind(chat_id)
        .bind(seq)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id, repair_status, repair_claimed_at) \
             VALUES ($1, $2, $3, 0, 'asset-page', $4, 1, 'old', 'saved', $5, 'repairing', $6)",
        )
        .bind(env.tenant.as_uuid())
        .bind(chat_id)
        .bind(message_id.to_string())
        .bind(prism_id)
        .bind(env.owner.as_uuid())
        .bind(repair_claimed_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        pinned
    };
    let state = AppState {
        db: Some(env.pool.clone()),
        ..AppState::default()
    };
    let published = agents_server::routes_prisms_billing::prism_repair::store_repaired_for_test(
        &state,
        &principal(env.tenant, env.owner),
        chat_id,
        message_id.to_string(),
        0,
        prism_id,
        1,
        "html",
        "index.html",
        "<html><body>repaired</body></html>",
        repair_claimed_at,
    )
    .await;
    assert!(published, "repair should publish version 2");
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let pinned_v2: Option<(String, Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT handle, asset_id, rendition_id, digest FROM prism_version_assets \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 2",
    )
    .bind(env.tenant.as_uuid())
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        pinned_v2,
        Some(("asset:a1".to_owned(), asset_id, rendition_id, digest)),
        "repair must copy the base version's pins unchanged"
    );
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

async fn count_project_assets(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    project: Uuid,
) -> TestResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT a.source_id) FROM assets a \
         JOIN asset_bindings b ON b.tenant_id = a.tenant_id AND b.asset_id = a.id \
         WHERE a.tenant_id = $1 AND a.source_kind = 'project_file' \
           AND b.scope_kind = 'project' AND b.project_id = $2 AND b.revoked_at IS NULL",
    )
    .bind(tenant)
    .bind(project)
    .fetch_one(tx.conn())
    .await?;
    Ok(count)
}

async fn seed_pinned_asset(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    owner: Uuid,
    prism_id: Uuid,
    version: i32,
    handle: &str,
) -> TestResult<(Uuid, Uuid, String)> {
    let asset_id = Uuid::now_v7();
    let rendition_id = Uuid::now_v7();
    let digest = format!("{:064x}", Uuid::now_v7().as_u128());
    sqlx::query(
        "INSERT INTO assets \
           (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
            source_sha256, source_mime, source_byte_size, label, status) \
         VALUES ($1, $2, $3, 'chat', 'promotion', $1, $4, 'image/png', 10, 'pinned', 'ready')",
    )
    .bind(asset_id)
    .bind(tenant)
    .bind(owner)
    .bind(&digest)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO asset_renditions \
           (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height, \
            byte_size, sha256, object_key) \
         VALUES ($1, $2, $3, 'canonical', 1, 'image/png', 10, 10, 10, $4, 'pinned-key')",
    )
    .bind(rendition_id)
    .bind(tenant)
    .bind(asset_id)
    .bind(&digest)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_version_assets \
           (id, tenant_id, prism_id, version, handle, asset_id, rendition_id, digest, mime, \
            width, height, byte_size, allowed_use, authorizing_user_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'image/png', 10, 10, 10, 'place', $9)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(handle)
    .bind(asset_id)
    .bind(rendition_id)
    .bind(&digest)
    .bind(owner)
    .execute(tx.conn())
    .await?;
    Ok((asset_id, rendition_id, digest))
}

async fn asset_job_fixture(env: &Env, label: &str) -> TestResult<(Uuid, Uuid)> {
    let chat: Value = json_expect(
        &env.app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": label})),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id = id(&chat)?;
    let attachment = upload_png(&env.app, &env.owner_token, false).await?;
    post_message(
        &env.app,
        &env.owner_token,
        chat_id,
        json!({"content": "Normalize this image", "attachmentIds": [attachment]}),
    )
    .await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let (asset_id, job_id): (Uuid, Uuid) = sqlx::query_as(
        "SELECT a.id, j.id FROM assets a          JOIN jobs j ON j.tenant_id = a.tenant_id AND j.kind = 'asset.normalize' \
           AND (j.payload->>'assetId')::uuid = a.id          WHERE a.tenant_id = $1 AND a.source_kind = 'chat_attachment' AND a.source_id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(attachment)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((asset_id, job_id))
}

fn block_asset_puts(env: &Env) -> TestResult<std::path::PathBuf> {
    let blocker = env
        .storage_dir
        .join(format!("tenants/{}/assets", env.tenant.as_uuid()));
    std::fs::write(&blocker, b"not a directory")?;
    Ok(blocker)
}

async fn asset_and_job_state(
    env: &Env,
    asset_id: Uuid,
    job_id: Uuid,
) -> TestResult<(
    String,
    String,
    Option<String>,
    Option<chrono::DateTime<chrono::Utc>>,
    i32,
    bool,
)> {
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let (asset_status, asset_failure, asset_lease): (
        String,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as(
        "SELECT status, failure_code, lease_until FROM assets WHERE tenant_id = $1 AND id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let (job_status, attempts, run_after_future, job_lease): (
        String,
        i32,
        bool,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as(
        "SELECT status, attempts, run_after > now(), lease_until FROM jobs WHERE id = $1",
    )
    .bind(job_id)
    .fetch_one(env.maint.raw_pool())
    .await?;
    Ok((
        asset_status,
        job_status,
        asset_failure,
        job_lease.or(asset_lease),
        attempts,
        run_after_future,
    ))
}

#[tokio::test]
async fn transient_asset_failure_requeues_with_backoff_and_recovers() -> TestResult {
    let Some(env) = setup("assets-transient-retry").await? else {
        return Ok(());
    };
    let (asset_id, job_id) = asset_job_fixture(&env, "Transient retry").await?;
    let blocker = block_asset_puts(&env)?;
    assert!(
        agents_worker::assets::run_next_asset_normalization_job(
            &env.maint,
            &env.store,
            Some(env.tenant),
        )
        .await?
    );
    let (asset_status, job_status, asset_failure, lease, attempts, future) =
        asset_and_job_state(&env, asset_id, job_id).await?;
    assert_eq!(
        asset_status, "pending",
        "asset must stay processing while retrying"
    );
    assert!(asset_failure.is_none());
    assert!(lease.is_none(), "no lease should remain between attempts");
    assert_eq!(job_status, "queued");
    assert_eq!(attempts, 1);
    assert!(future, "requeued job must wait for its backoff");
    let backoff: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (run_after - now()))::double precision FROM jobs WHERE id = $1",
    )
    .bind(job_id)
    .fetch_one(env.maint.raw_pool())
    .await?;
    assert!(
        backoff > 20.0 && backoff <= 30.0,
        "first retry should use about 30s backoff, got {backoff}"
    );

    std::fs::remove_file(&blocker)?;
    sqlx::query("UPDATE jobs SET run_after = now() - INTERVAL '1 second' WHERE id = $1")
        .bind(job_id)
        .execute(env.maint.raw_pool())
        .await?;
    assert!(
        agents_worker::assets::run_next_asset_normalization_job(
            &env.maint,
            &env.store,
            Some(env.tenant),
        )
        .await?
    );
    let (asset_status, job_status, _, _, attempts, _) =
        asset_and_job_state(&env, asset_id, job_id).await?;
    assert_eq!(asset_status, "ready");
    assert_eq!(job_status, "succeeded");
    assert_eq!(attempts, 2, "next claim must increment attempts");
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn transient_asset_failure_fails_asset_and_job_after_attempt_cap() -> TestResult {
    let Some(env) = setup("assets-retry-cap").await? else {
        return Ok(());
    };
    let (asset_id, job_id) = asset_job_fixture(&env, "Retry cap").await?;
    let _blocker = block_asset_puts(&env)?;
    for attempt in 1..=agents_worker::assets::ASSET_MAX_ATTEMPTS {
        if attempt > 1 {
            sqlx::query("UPDATE jobs SET run_after = now() - INTERVAL '1 second' WHERE id = $1")
                .bind(job_id)
                .execute(env.maint.raw_pool())
                .await?;
        }
        assert!(
            agents_worker::assets::run_next_asset_normalization_job(
                &env.maint,
                &env.store,
                Some(env.tenant),
            )
            .await?
        );
        let (asset_status, job_status, asset_failure, _, attempts, future) =
            asset_and_job_state(&env, asset_id, job_id).await?;
        assert_eq!(attempts, attempt);
        if attempt < agents_worker::assets::ASSET_MAX_ATTEMPTS {
            assert_eq!(asset_status, "pending");
            assert!(asset_failure.is_none());
            assert_eq!(job_status, "queued");
            assert!(future);
        } else {
            assert_eq!(asset_status, "failed");
            assert_eq!(asset_failure.as_deref(), Some("internal"));
            assert_eq!(job_status, "failed");
        }
    }
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn generated_asset_schema_and_source_table_are_live_and_stub_table_is_gone() -> TestResult {
    let Some(env) = setup("assets-generated-schema").await? else {
        return Ok(());
    };
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let stub_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public.image_generation_stub_assets') IS NOT NULL")
            .fetch_one(tx.conn())
            .await?;
    assert!(!stub_exists, "the P1 stub asset table must be dropped");
    let asset_id = Uuid::now_v7();
    let digest = "a".repeat(64);
    sqlx::query(
        "INSERT INTO assets \
           (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
            source_sha256, source_mime, source_byte_size, label, role, status) \
         VALUES ($1, $2, $3, 'generated', 'generated', $4, $5, 'image/png', 3, \
                 'Generated background', 'background', 'pending')",
    )
    .bind(asset_id)
    .bind(env.tenant.as_uuid())
    .bind(env.owner.as_uuid())
    .bind(Uuid::now_v7())
    .bind(&digest)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO asset_generated_sources \
           (tenant_id, asset_id, object_key, mime, byte_size, sha256) \
         VALUES ($1, $2, $3, 'image/png', 3, $4)",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .bind(format!(
        "tenants/{}/image-generations/{}/source",
        env.tenant.as_uuid(),
        asset_id
    ))
    .bind(&digest)
    .execute(tx.conn())
    .await?;
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM asset_generated_sources \
         WHERE tenant_id = $1 AND asset_id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(source_rows, 1);
    sqlx::query("DELETE FROM assets WHERE tenant_id = $1 AND id = $2")
        .bind(env.tenant.as_uuid())
        .bind(asset_id)
        .execute(tx.conn())
        .await?;
    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM asset_generated_sources \
         WHERE tenant_id = $1 AND asset_id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(remaining, 0, "source rows cascade with their asset");
    tx.commit().await?;
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn generated_source_normalizes_under_the_maintenance_role_grants() -> TestResult {
    let Some(env) = setup("assets-generated-maintenance").await? else {
        return Ok(());
    };
    let asset_id = Uuid::now_v7();
    let digest = agents_storage::sha256_hex(TINY_PNG);
    let object_key = format!(
        "tenants/{}/image-generations/{}/source",
        env.tenant.as_uuid(),
        asset_id
    );
    env.store
        .put(&object_key, TINY_PNG, "image/png")
        .await
        .map_err(|_| "store put failed")?;
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        sqlx::query(
            "INSERT INTO assets \
               (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                source_sha256, source_mime, source_byte_size, label, role, status) \
             VALUES ($1, $2, $3, 'generated', 'generated', $4, $5, 'image/png', $6, \
                     'Generated background', 'background', 'pending')",
        )
        .bind(asset_id)
        .bind(env.tenant.as_uuid())
        .bind(env.owner.as_uuid())
        .bind(Uuid::now_v7())
        .bind(&digest)
        .bind(i64::try_from(TINY_PNG.len())?)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO asset_generated_sources \
               (tenant_id, asset_id, object_key, mime, byte_size, sha256) \
             VALUES ($1, $2, $3, 'image/png', $4, $5)",
        )
        .bind(env.tenant.as_uuid())
        .bind(asset_id)
        .bind(&object_key)
        .bind(i64::try_from(TINY_PNG.len())?)
        .bind(&digest)
        .execute(tx.conn())
        .await?;
        agents_worker::assets::enqueue_asset_normalization(
            &mut tx, env.tenant, env.owner, asset_id,
        )
        .await?;
        tx.commit().await?;
    }
    assert!(
        agents_worker::assets::run_next_asset_normalization_job(
            &env.maint,
            &env.store,
            Some(env.tenant),
        )
        .await?
    );
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let status: String =
        sqlx::query_scalar("SELECT status FROM assets WHERE tenant_id = $1 AND id = $2")
            .bind(env.tenant.as_uuid())
            .bind(asset_id)
            .fetch_one(tx.conn())
            .await?;
    let sources: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM asset_generated_sources \
         WHERE tenant_id = $1 AND asset_id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    let renditions: Vec<String> = sqlx::query_scalar(
        "SELECT variant FROM asset_renditions \
         WHERE tenant_id = $1 AND asset_id = $2 ORDER BY variant",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(status, "ready");
    assert_eq!(sources, 0, "raw generated source row is cleaned up");
    assert_eq!(
        renditions,
        vec!["canonical".to_owned(), "thumbnail".to_owned()]
    );
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn permanent_asset_failure_fails_immediately_without_requeue() -> TestResult {
    let Some(env) = setup("assets-permanent-failure").await? else {
        return Ok(());
    };
    let (asset_id, job_id) = asset_job_fixture(&env, "Permanent failure").await?;
    let object_key: String = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let key: String = sqlx::query_scalar(
            "SELECT object_key FROM chat_attachments WHERE tenant_id = $1 AND id = ( \
               SELECT source_id FROM assets WHERE tenant_id = $1 AND id = $2)",
        )
        .bind(env.tenant.as_uuid())
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        key
    };
    assert!(
        env.store
            .put(&object_key, b"changed bytes", "image/png")
            .await
            .is_ok(),
        "overwrite source object"
    );
    assert!(
        agents_worker::assets::run_next_asset_normalization_job(
            &env.maint,
            &env.store,
            Some(env.tenant),
        )
        .await?
    );
    let (asset_status, job_status, asset_failure, lease, attempts, _) =
        asset_and_job_state(&env, asset_id, job_id).await?;
    assert_eq!(asset_status, "failed");
    assert_eq!(asset_failure.as_deref(), Some("source_changed"));
    assert_eq!(
        job_status, "succeeded",
        "permanent failure must finish the job"
    );
    assert!(lease.is_none());
    assert_eq!(attempts, 1);
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn project_removal_requires_confirm_token_and_rejects_stale_token() -> TestResult {
    let Some(env) = setup("assets-project-remove-token").await? else {
        return Ok(());
    };
    let app = &env.app;
    let project: Value = json_expect(
        app,
        Method::POST,
        "/v1/projects",
        &env.owner_token,
        Some(json!({"name": "Removal confirmations"})),
        StatusCode::CREATED,
    )
    .await?;
    let project_id = id(&project)?;
    let uploaded = json_expect(
        app,
        Method::POST,
        &format!("/v1/projects/{project_id}/files"),
        &env.owner_token,
        Some(json!({
            "filename": "remove-me.png",
            "dataBase64": STANDARD.encode(TINY_PNG),
        })),
        StatusCode::CREATED,
    )
    .await?;
    let file_id = id(&uploaded)?;
    drain_asset_jobs(&env, env.tenant).await?;
    let asset_id: Uuid = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets \
             WHERE tenant_id = $1 AND source_kind = 'project_file' AND source_id = $2",
        )
        .bind(env.tenant.as_uuid())
        .bind(file_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };
    let path = format!("/v1/projects/{project_id}/assets/{asset_id}");

    let first = call(
        app,
        Method::DELETE,
        &path,
        &env.owner_token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(first.status(), StatusCode::CONFLICT);
    let challenge: Value = body_json(first).await?;
    assert_eq!(
        challenge["error"]["code"],
        json!("approval_required"),
        "{challenge}"
    );
    assert_eq!(
        challenge.pointer("/error/details/action"),
        Some(&json!("asset.project.remove"))
    );
    assert!(
        challenge
            .pointer("/error/details/impact/projectBindings")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            >= 1,
        "{challenge}"
    );
    assert!(
        challenge
            .pointer("/error/details/impact/affectedPrisms")
            .is_some()
    );
    assert!(
        challenge
            .pointer("/error/details/audience/fingerprint")
            .is_some()
    );
    assert!(
        challenge
            .pointer("/error/details/affectedArtifacts")
            .is_some()
    );
    let stale_token = confirm_token(&challenge)?;

    // Changing the project audience invalidates the previously issued token.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        agents_db::rbac::RbacStore::upsert_resource_grant(
            &mut tx,
            "project",
            project_id,
            agents_db::rbac::PrincipalKind::User,
            env.peer.as_uuid(),
            agents_db::rbac::AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
    }
    let stale = call(
        app,
        Method::DELETE,
        &path,
        &env.owner_token,
        Some(json!({"confirmToken": stale_token})),
    )
    .await?;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let refreshed: Value = body_json(stale).await?;
    assert_eq!(
        refreshed["error"]["code"],
        json!("approval_required"),
        "{refreshed}"
    );
    let fresh_token = confirm_token(&refreshed)?;
    assert_ne!(fresh_token, stale_token, "stale token gets a fresh one");

    let removed = call(
        app,
        Method::DELETE,
        &path,
        &env.owner_token,
        Some(json!({"confirmToken": fresh_token})),
    )
    .await?;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let gone = call(
        app,
        Method::GET,
        &format!("/v1/assets/{asset_id}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}
