//! Dispatch file authorization regressions: live chat attachment identity drift across every
//! attempt, project grants (user, tenant, org unit), and project file identity/revocation.
use crate::it_prism_motion_reaudit::{
    integration_scene_with_asset, photo_anchor, proposal_state, rotation_op, seed_stale_queued,
};
use crate::motion_proposal_support::*;

use std::error::Error;
use std::time::Duration;

use agents_db::DbPool;
use agents_server::routes_prisms_billing::dto::PrismCommentDto;
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

async fn maintenance_pool() -> Option<DbPool> {
    let url = std::env::var("MAINTENANCE_DATABASE_URL").ok()?;
    if url.trim().is_empty() {
        return None;
    }
    DbPool::connect(&url, 8).await.ok()
}

fn wrong_reply_payload(root_id: Uuid) -> String {
    motion_reply(
        vec![json!({
            "op": "replaceKeys",
            "sceneId": "reveal",
            "layerId": "photo",
            "property": "rotation",
            "durationFrames": 24,
            "keys": [{"frame": 0, "value": 0.0, "ease": "hold"}]
        })],
        vec![(root_id, "addressed", "Kept still.")],
    )
}

async fn set_chat_meta(
    fx: &Fx,
    file_id: Uuid,
    sha: &str,
    mime: &str,
    bytes: i64,
) -> Result<(), Box<dyn Error>> {
    fx.seed_attachment_meta(file_id, sha, mime, bytes).await?;
    Ok(())
}

async fn apply_chat_drift(fx: &Fx, file_id: Uuid, drift: &str) -> Result<(), Box<dyn Error>> {
    let sha = if drift == "hash" {
        "b".repeat(64)
    } else {
        "a".repeat(64)
    };
    let mime = if drift == "mime" {
        "image/jpeg"
    } else {
        "image/png"
    };
    let bytes = if drift == "size" { 20481 } else { 20480 };
    set_chat_meta(fx, file_id, &sha, mime, bytes).await
}

fn project_scene(file_id: Uuid) -> Value {
    let mut scene = integration_scene_with_asset();
    if let Some(asset) = scene
        .pointer_mut("/assets/0")
        .and_then(Value::as_object_mut)
    {
        asset.insert("fileId".to_owned(), json!(file_id.to_string()));
    }
    scene
}

async fn seed_project(fx: &Fx, project_id: Uuid, file_id: Uuid) -> Result<(), Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO projects (id, tenant_id, owner_user_id, name, created_at, updated_at) \
         VALUES ($1, $2, $3, 'Motion Project', now(), now())",
    )
    .bind(project_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(fx.owner.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO project_files \
           (id, tenant_id, project_id, filename, content_type, size_bytes, object_key, \
            uploaded_by_user_id, source_kind, status) \
         VALUES ($1, $2, $3, 'pack.png', 'image/png', 20480, $4, $5, 'file', 'ready')",
    )
    .bind(file_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(project_id)
    .bind(format!(
        "tenants/{}/projects/{project_id}/files/{file_id}/pack.png",
        fx.tenant_a.as_uuid()
    ))
    .bind(fx.owner.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn seed_org_unit(fx: &Fx) -> Result<Uuid, Box<dyn Error>> {
    let org_unit = Uuid::now_v7();
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("INSERT INTO org_units (id, tenant_id, name) VALUES ($1, $2, 'Motion Team')")
        .bind(org_unit)
        .bind(fx.tenant_a.as_uuid())
        .execute(tx.conn())
        .await?;
    sqlx::query(
        "INSERT INTO org_unit_closure (tenant_id, ancestor_id, descendant_id, depth) \
         VALUES ($1, $2, $2, 0)",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(org_unit)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO org_unit_members (tenant_id, org_unit_id, user_id) VALUES ($1, $2, $3)",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(org_unit)
    .bind(fx.other.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(org_unit)
}

async fn replace_project_grant(
    fx: &Fx,
    project_id: Uuid,
    kind: Option<(&str, Uuid)>,
) -> Result<(), Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "DELETE FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'project' AND resource_id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(project_id)
    .execute(tx.conn())
    .await?;
    if let Some((principal_kind, principal_id)) = kind {
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, \
                access_level) \
             VALUES ($1, $2, 'project', $3, $4, $5, 'view')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(project_id)
        .bind(principal_kind)
        .bind(principal_id)
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn set_project_file(
    fx: &Fx,
    file_id: Uuid,
    mime: &str,
    bytes: i64,
) -> Result<(), Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE project_files SET content_type = $3, size_bytes = $4 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(file_id)
    .bind(mime)
    .bind(bytes)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn create_prism_as(fx: &Fx, token: &str, scene: &Value) -> Result<Uuid, Box<dyn Error>> {
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(token),
            Some(json!({
                "kind": "motion",
                "title": "Dispatch Files",
                "entryFile": "motion.json",
                "bodyContent": scene.to_string(),
                "files": [],
            })),
            Some(&format!("dispatch-file-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    Ok(serde_json::from_value(
        value.get("id").cloned().unwrap_or(Value::Null),
    )?)
}

async fn add_root_as(
    fx: &Fx,
    token: &str,
    prism_id: Uuid,
    anchor: &Value,
) -> Result<PrismCommentDto, Box<dyn Error>> {
    let key = format!("root-{}", Uuid::now_v7());
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(token),
            Some(comment_body(anchor, "Keep still.")),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    Ok(serde_json::from_value(value)?)
}

async fn seed_proposal_as_other(
    fx: &Fx,
    prism_id: Uuid,
    root: &PrismCommentDto,
) -> Result<Uuid, Box<dyn Error>> {
    let proposal = seed_stale_queued(fx, prism_id, root).await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_proposals SET owner_user_id = $3 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal)
    .bind(fx.other.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(proposal)
}

async fn replace_grant_and_create(
    fx: &Fx,
    project_id: Uuid,
    file_id: Uuid,
    kind: Option<(&str, Uuid)>,
) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    replace_project_grant(fx, project_id, kind).await?;
    let prism = create_prism_as(fx, &fx.tok_other, &project_scene(file_id)).await?;
    let root = add_root_as(fx, &fx.tok_other, prism, &photo_anchor()).await?;
    let proposal = seed_proposal_as_other(fx, prism, &root).await?;
    Ok((prism, proposal))
}

#[tokio::test]
async fn dispatch_rechecks_live_file_identity_before_call_and_repair() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let config = fx.stub.llm_config();
    let pool = maintenance_pool().await.unwrap_or_else(|| fx.pool.clone());
    let file_id = Uuid::parse_str("00000000-0000-4000-8000-000000000001")?;

    for phase in ["before", "repair"] {
        for drift in ["hash", "size", "mime"] {
            set_chat_meta(&fx, file_id, &"a".repeat(64), "image/png", 20480).await?;
            let prism = fx
                .create_motion_prism(&integration_scene_with_asset())
                .await?;
            let root = fx.add_root(prism, &photo_anchor(), "Keep still.").await?;
            let proposal = seed_stale_queued(&fx, prism, &root).await?;
            let before = fx.stub.bodies().len();
            fx.stub.clear_replies()?;
            if phase == "before" {
                apply_chat_drift(&fx, file_id, drift).await?;
                fx.stub.enqueue(&motion_reply(
                    vec![rotation_op("reveal", "photo", 0.0)],
                    vec![(root.id, "addressed", "Kept still.")],
                ))?;
                agents_worker::motion::sweep_motion_proposals_tenant(
                    &pool,
                    &config,
                    fx.tenant_a,
                    50,
                )
                .await?;
                assert_eq!(
                    fx.stub.bodies().len(),
                    before,
                    "{phase}/{drift}: provider was called after live identity drift"
                );
            } else {
                fx.stub
                    .enqueue_delayed(&wrong_reply_payload(root.id), 500)?;
                let sweep_pool = pool.clone();
                let tenant = fx.tenant_a;
                let sweep_config = fx.stub.llm_config();
                let task = tokio::spawn(async move {
                    agents_worker::motion::sweep_motion_proposals_tenant(
                        &sweep_pool,
                        &sweep_config,
                        tenant,
                        50,
                    )
                    .await
                });
                fx.stub.wait_captured(before + 1).await?;
                apply_chat_drift(&fx, file_id, drift).await?;
                task.await
                    .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
                    .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
                tokio::time::sleep(Duration::from_millis(80)).await;
                assert_eq!(
                    fx.stub.bodies().len(),
                    before + 1,
                    "{phase}/{drift}: repair dispatched after live identity drift"
                );
            }
            assert_eq!(
                proposal_state(&fx, proposal).await?,
                "stale",
                "{phase}/{drift}"
            );
        }
    }

    // Positive control: unchanged live metadata sends one request and validates.
    set_chat_meta(&fx, file_id, &"a".repeat(64), "image/png", 20480).await?;
    let prism = fx
        .create_motion_prism(&integration_scene_with_asset())
        .await?;
    let root = fx.add_root(prism, &photo_anchor(), "Keep still.").await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let before = fx.stub.bodies().len();
    fx.stub.clear_replies()?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op("reveal", "photo", 0.0)],
        vec![(root.id, "addressed", "Kept still.")],
    ))?;
    agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(fx.stub.bodies().len(), before + 1);
    assert_eq!(proposal_state(&fx, proposal).await?, "validating");
    Ok(())
}

#[tokio::test]
async fn dispatch_reauthorizes_project_file_grants_and_identity() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let config = fx.stub.llm_config();
    let pool = maintenance_pool().await.unwrap_or_else(|| fx.pool.clone());
    let project_id = Uuid::now_v7();
    let file_id = Uuid::now_v7();
    seed_project(&fx, project_id, file_id).await?;
    let org_unit = seed_org_unit(&fx).await?;

    // User, tenant and org-unit project grants each authorize a non-owner dispatch.
    for (kind, principal) in [
        ("user", fx.other.as_uuid()),
        ("tenant", fx.tenant_a.as_uuid()),
        ("org_unit", org_unit),
    ] {
        let (_prism, proposal) =
            replace_grant_and_create(&fx, project_id, file_id, Some((kind, principal))).await?;
        let before = fx.stub.bodies().len();
        fx.stub.clear_replies()?;
        let root_id = {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            let root_id: Uuid = sqlx::query_scalar(
                "SELECT root_id FROM prism_motion_proposal_roots \
                 WHERE tenant_id = $1 AND proposal_id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(proposal)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            root_id
        };
        fx.stub.enqueue(&motion_reply(
            vec![rotation_op("reveal", "photo", 0.0)],
            vec![(root_id, "addressed", "Kept still.")],
        ))?;
        agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50)
            .await?;
        assert_eq!(
            fx.stub.bodies().len(),
            before + 1,
            "{kind}: granted project file did not dispatch"
        );
        assert_eq!(proposal_state(&fx, proposal).await?, "validating", "{kind}");
    }

    // Size and MIME drift before call and before repair both stop dispatch.
    let user_grant = Some(("user", fx.other.as_uuid()));
    for phase in ["before", "repair"] {
        for drift in ["size", "mime"] {
            set_project_file(&fx, file_id, "image/png", 20480).await?;
            let (_prism, proposal) =
                replace_grant_and_create(&fx, project_id, file_id, user_grant).await?;
            let root_id = {
                let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
                let root_id: Uuid = sqlx::query_scalar(
                    "SELECT root_id FROM prism_motion_proposal_roots \
                     WHERE tenant_id = $1 AND proposal_id = $2",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(proposal)
                .fetch_one(tx.conn())
                .await?;
                tx.commit().await?;
                root_id
            };
            let before = fx.stub.bodies().len();
            fx.stub.clear_replies()?;
            let mime = if drift == "mime" {
                "image/jpeg"
            } else {
                "image/png"
            };
            let bytes = if drift == "size" { 20481 } else { 20480 };
            if phase == "before" {
                set_project_file(&fx, file_id, mime, bytes).await?;
                fx.stub.enqueue(&motion_reply(
                    vec![rotation_op("reveal", "photo", 0.0)],
                    vec![(root_id, "addressed", "Kept still.")],
                ))?;
                agents_worker::motion::sweep_motion_proposals_tenant(
                    &pool,
                    &config,
                    fx.tenant_a,
                    50,
                )
                .await?;
                assert_eq!(
                    fx.stub.bodies().len(),
                    before,
                    "{phase}/{drift}: project drift dispatched"
                );
            } else {
                fx.stub
                    .enqueue_delayed(&wrong_reply_payload(root_id), 500)?;
                let sweep_pool = pool.clone();
                let tenant = fx.tenant_a;
                let sweep_config = fx.stub.llm_config();
                let task = tokio::spawn(async move {
                    agents_worker::motion::sweep_motion_proposals_tenant(
                        &sweep_pool,
                        &sweep_config,
                        tenant,
                        50,
                    )
                    .await
                });
                fx.stub.wait_captured(before + 1).await?;
                set_project_file(&fx, file_id, mime, bytes).await?;
                task.await
                    .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
                    .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
                tokio::time::sleep(Duration::from_millis(80)).await;
                assert_eq!(
                    fx.stub.bodies().len(),
                    before + 1,
                    "{phase}/{drift}: project repair dispatched"
                );
            }
            assert_eq!(
                proposal_state(&fx, proposal).await?,
                "stale",
                "{phase}/{drift}"
            );
        }
    }

    // Revoked project grant before call and before repair sends no further request.
    for phase in ["before", "repair"] {
        set_project_file(&fx, file_id, "image/png", 20480).await?;
        let (_prism, proposal) =
            replace_grant_and_create(&fx, project_id, file_id, user_grant).await?;
        let root_id = {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            let root_id: Uuid = sqlx::query_scalar(
                "SELECT root_id FROM prism_motion_proposal_roots \
                 WHERE tenant_id = $1 AND proposal_id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(proposal)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            root_id
        };
        let before = fx.stub.bodies().len();
        fx.stub.clear_replies()?;
        if phase == "before" {
            replace_project_grant(&fx, project_id, None).await?;
            fx.stub.enqueue(&motion_reply(
                vec![rotation_op("reveal", "photo", 0.0)],
                vec![(root_id, "addressed", "Kept still.")],
            ))?;
            agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50)
                .await?;
            assert_eq!(
                fx.stub.bodies().len(),
                before,
                "{phase}: revoked grant dispatched"
            );
        } else {
            fx.stub
                .enqueue_delayed(&wrong_reply_payload(root_id), 500)?;
            let sweep_pool = pool.clone();
            let tenant = fx.tenant_a;
            let sweep_config = fx.stub.llm_config();
            let task = tokio::spawn(async move {
                agents_worker::motion::sweep_motion_proposals_tenant(
                    &sweep_pool,
                    &sweep_config,
                    tenant,
                    50,
                )
                .await
            });
            fx.stub.wait_captured(before + 1).await?;
            replace_project_grant(&fx, project_id, None).await?;
            task.await
                .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
                .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(
                fx.stub.bodies().len(),
                before + 1,
                "{phase}: revoked project repair dispatched"
            );
        }
        assert_eq!(proposal_state(&fx, proposal).await?, "stale", "{phase}");
    }

    // Positive control: restored user grant with unchanged file validates.
    set_project_file(&fx, file_id, "image/png", 20480).await?;
    let (_prism, proposal) = replace_grant_and_create(&fx, project_id, file_id, user_grant).await?;
    let root_id = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let root_id: Uuid = sqlx::query_scalar(
            "SELECT root_id FROM prism_motion_proposal_roots \
             WHERE tenant_id = $1 AND proposal_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(proposal)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        root_id
    };
    let before = fx.stub.bodies().len();
    fx.stub.clear_replies()?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op("reveal", "photo", 0.0)],
        vec![(root_id, "addressed", "Kept still.")],
    ))?;
    agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(fx.stub.bodies().len(), before + 1);
    assert_eq!(proposal_state(&fx, proposal).await?, "validating");
    Ok(())
}
