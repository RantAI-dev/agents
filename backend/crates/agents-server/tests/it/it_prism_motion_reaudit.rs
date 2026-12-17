//! Motion re-audit recovery regressions: dispatch rechecks every attempt, authorized replay
//! ordering, validating-media preservation, and explicit pilot opt-in defaults.
use crate::motion_proposal_support::*;

use std::error::Error;
use std::time::Duration;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_storage::ObjectStore;
use agents_worker::motion::{
    PROPOSAL_ATTEMPT_CAP, StoryboardClaim, StoryboardRunOutcome, proposal_tenants,
    sweep_motion_tenant,
};
use axum::http::{Method, StatusCode};
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

fn integration_scene_with_asset() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack",
            "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mime": "image/png", "bytes": 20480, "width": 800, "height": 1200
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "photo", "type": "image", "name": "Photo", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [200, 100, 400, 400],
                "asset": "pack"
            }]
        }]
    })
}

fn photo_anchor() -> Value {
    layer_anchor(
        "reveal",
        "photo",
        10,
        11,
        10,
        [400.0 / 1920.0, 300.0 / 1080.0],
        0,
    )
}

fn rotation_op(scene_id: &str, layer_id: &str, value: f64) -> Value {
    json!({
        "op": "replaceKeys",
        "sceneId": scene_id,
        "layerId": layer_id,
        "property": "rotation",
        "keys": [{"frame": 0, "value": value, "ease": "hold"}]
    })
}

async fn maintenance_pool() -> Option<DbPool> {
    let url = std::env::var("MAINTENANCE_DATABASE_URL").ok()?;
    if url.trim().is_empty() {
        return None;
    }
    DbPool::connect(&url, 8).await.ok()
}

async fn seed_stale_queued(
    fx: &Fx,
    prism_id: Uuid,
    root: &agents_server::routes_prisms_billing::dto::PrismCommentDto,
) -> Result<Uuid, Box<dyn Error>> {
    let old = Utc::now() - ChronoDuration::minutes(10);
    fx.seed_proposal_from_thread(prism_id, root, "queued", 0, None, old)
        .await
}

async fn proposal_state(fx: &Fx, proposal_id: Uuid) -> Result<String, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let state: String = sqlx::query_scalar(
        "SELECT state FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(state)
}

async fn seed_building_storyboard(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    old: chrono::DateTime<Utc>,
) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let chat_id = Uuid::now_v7();
    let message_id = Uuid::now_v7();
    let storyboard_id = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO chat_sessions (id, tenant_id, user_id, title) \
         VALUES ($1, $2, $3, 'Reaudit storyboard')",
    )
    .bind(chat_id)
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
         VALUES ($1, $2, $3, 1, 'assistant', '\"\"'::jsonb)",
    )
    .bind(message_id)
    .bind(tenant.as_uuid())
    .bind(chat_id)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_motion_storyboards \
           (id, tenant_id, chat_id, message_id, ordinal, owner_user_id, title, shots_json, \
            audio_json, assumptions_json, model, state, attempts, claimed_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 0, $5, 'Reaudit storyboard', $6, $7, '[]'::jsonb, \
                 'stub-model', 'building', 1, $8, now(), $8)",
    )
    .bind(storyboard_id)
    .bind(tenant.as_uuid())
    .bind(chat_id)
    .bind(message_id)
    .bind(user.as_uuid())
    .bind(json!([{
        "id": "reveal", "copy": "Bright by nature.", "durationFrames": 90,
        "assetRefs": [], "notes": "opening"
    }]))
    .bind(json!({"choice": "none", "fileId": null, "title": null, "license": null}))
    .bind(old)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((chat_id, storyboard_id))
}

async fn spawn_dispatch_child(
    test_name: &str,
    mode: &str,
    envs: &[(&str, String)],
) -> Result<(), Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env("REAUDIT_DISPATCH_CHILD", mode)
        .env("MOTION_AUTHORING", "on")
        .env("MOTION_REVIEW", "on")
        .env("MOTION_PROPOSALS", "on")
        .env("MOTION_EXPORT", "on");
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().await?;
    if !output.status.success() {
        return Err(format!(
            "dispatch child {mode} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

async fn run_dispatch_child(mode: &str) -> Result<(), Box<dyn Error>> {
    match mode {
        "paused_proposals" => {
            let Some(fx) = Fx::new().await? else {
                return Ok(());
            };
            let prism = fx.create_motion_prism(&scene_multi()).await?;
            let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
            let queued = seed_stale_queued(&fx, prism, &root).await?;
            let old = Utc::now() - ChronoDuration::minutes(10);
            let generating = fx
                .seed_proposal_from_thread(prism, &root, "generating", 1, Some(old), old)
                .await?;
            let config = fx.stub.llm_config();
            let report = agents_worker::motion::sweep_motion_proposals_tenant(
                &fx.pool,
                &config,
                fx.tenant_a,
                50,
            )
            .await?;
            assert_eq!(report, Default::default(), "{report:?}");
            assert_eq!(
                agents_worker::motion::generate_motion_proposal(
                    &fx.pool,
                    &config,
                    fx.tenant_a,
                    fx.owner,
                    prism,
                    queued
                )
                .await?,
                agents_worker::motion::ProposalRunOutcome::Skipped
            );
            assert_eq!(fx.stub.bodies().len(), 0, "paused proposal dispatched");
            assert_eq!(proposal_state(&fx, queued).await?, "queued");
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            let (queued_attempts, queued_claimed): (i32, Option<chrono::DateTime<Utc>>) =
                sqlx::query_as(
                    "SELECT attempts, claimed_at FROM prism_motion_proposals \
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(queued)
                .fetch_one(tx.conn())
                .await?;
            let (gen_attempts, gen_claimed): (i32, Option<chrono::DateTime<Utc>>) = sqlx::query_as(
                "SELECT attempts, claimed_at FROM prism_motion_proposals \
                     WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(generating)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!((queued_attempts, queued_claimed), (0, None));
            assert_eq!(gen_attempts, 1);
            assert_eq!(
                gen_claimed.map(|at| at.timestamp_millis()),
                Some(old.timestamp_millis())
            );
            assert_eq!(proposal_state(&fx, generating).await?, "generating");
            Ok(())
        }
        "paused_storyboard" => {
            let Some(fx) = Fx::new().await? else {
                return Ok(());
            };
            let old = Utc::now() - ChronoDuration::minutes(10);
            let (chat, storyboard) =
                seed_building_storyboard(&fx.pool, fx.tenant_a, fx.owner, old).await?;
            let dir = std::env::temp_dir().join(format!("reaudit-paused-sb-{}", Uuid::now_v7()));
            std::fs::create_dir_all(&dir)?;
            let store = ObjectStore::local(dir.join("storage"));
            let config = fx.stub.llm_config();
            let outcome = agents_worker::motion::generate_motion_storyboard_claimed_with_store(
                &store,
                &fx.pool,
                &config,
                fx.tenant_a,
                fx.owner,
                storyboard,
                StoryboardClaim {
                    attempts: 1,
                    claimed_at: old,
                },
            )
            .await?;
            assert_eq!(outcome, StoryboardRunOutcome::Skipped);
            assert_eq!(fx.stub.bodies().len(), 0, "paused storyboard dispatched");
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            let (state, attempts, claimed): (String, i32, Option<chrono::DateTime<Utc>>) =
                sqlx::query_as(
                    "SELECT state, attempts, claimed_at FROM prism_motion_storyboards \
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(storyboard)
                .fetch_one(tx.conn())
                .await?;
            let prisms: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM prisms WHERE tenant_id = $1 AND kind = 'motion'",
            )
            .bind(fx.tenant_a.as_uuid())
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!((state.as_str(), attempts), ("building", 1));
            assert_eq!(
                claimed.map(|at| at.timestamp_millis()),
                Some(old.timestamp_millis())
            );
            assert_eq!(prisms, 0);
            let _ = chat;
            let _ = std::fs::remove_dir_all(&dir);
            Ok(())
        }
        "storyboard_positive" => {
            const NAME: &str = "dispatch_rechecks_head_grants_and_switch_each_attempt";
            let Some(fx) = Fx::new().await? else {
                return Ok(());
            };
            let old = Utc::now() - ChronoDuration::minutes(10);
            let (chat, storyboard) =
                seed_building_storyboard(&fx.pool, fx.tenant_a, fx.owner, old).await?;
            fx.stub.enqueue(&scene_multi().to_string())?;
            let dir = std::env::temp_dir().join(format!("reaudit-pos-sb-{}", Uuid::now_v7()));
            std::fs::create_dir_all(&dir)?;
            let store = ObjectStore::local(dir.join("storage"));
            let config = fx.stub.llm_config();
            let pool = maintenance_pool().await.unwrap_or_else(|| fx.pool.clone());
            let report = agents_worker::motion::sweep_motion_storyboards_tenant_with_store(
                &pool,
                &store,
                &config,
                fx.tenant_a,
                50,
            )
            .await?;
            assert_eq!(report.recovered, 1, "{report:?}");
            assert_eq!(fx.stub.bodies().len(), 1, "one storyboard draft call");
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            let (state, version, prism_id): (String, Option<i32>, Option<Uuid>) = sqlx::query_as(
                "SELECT state, created_version, created_prism_id FROM prism_motion_storyboards \
                     WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(storyboard)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!(state, "ready");
            assert_eq!(version, Some(1));
            assert!(prism_id.is_some(), "draft created no Motion Prism");
            let _ = (NAME, chat);
            let _ = std::fs::remove_dir_all(&dir);
            Ok(())
        }
        other => Err(format!("unknown dispatch child mode {other}").into()),
    }
}

async fn run_parent_dispatch_checks() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let config = fx.stub.llm_config();
    let pool = maintenance_pool().await.unwrap_or_else(|| fx.pool.clone());

    // Drift before first dispatch: advanced head, invalidated validation, expired grant, changed
    // owner. Each must mark stale with zero provider calls.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let head_advance = seed_stale_queued(&fx, prism, &root).await?;
    let (status, advanced) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/versions"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "bodyContent": scene_multi().to_string()
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{advanced}");
    agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, head_advance).await?, "stale");
    assert_eq!(fx.stub.bodies().len(), 0, "head drift dispatched");

    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let invalidated = seed_stale_queued(&fx, prism, &root).await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions SET validation_status = 'failed' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, invalidated).await?, "stale");
    assert_eq!(fx.stub.bodies().len(), 0, "validation drift dispatched");

    let file_id = Uuid::parse_str("00000000-0000-4000-8000-000000000001")?;
    fx.seed_attachment_meta(file_id, &"a".repeat(64), "image/png", 20480)
        .await?;
    let prism = fx
        .create_motion_prism(&integration_scene_with_asset())
        .await?;
    let root = fx.add_root(prism, &photo_anchor(), "Keep still.").await?;
    let expired_grant = seed_stale_queued(&fx, prism, &root).await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE chat_attachments SET expires_at = now() - INTERVAL '1 hour' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(file_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, expired_grant).await?, "stale");
    assert_eq!(fx.stub.bodies().len(), 0, "expired grant dispatched");

    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let claim_drift = seed_stale_queued(&fx, prism, &root).await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_proposals SET owner_user_id = $3 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(claim_drift)
        .bind(fx.viewer.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, claim_drift).await?, "stale");
    assert_eq!(fx.stub.bodies().len(), 0, "claim drift dispatched");

    // Drift between first call and repair: head advance and file expiry each send no second call.
    for drift in ["head", "file"] {
        let prism = if drift == "file" {
            fx.seed_attachment_meta(file_id, &"a".repeat(64), "image/png", 20480)
                .await?;
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            sqlx::query(
                "UPDATE chat_attachments SET expires_at = NULL                  WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(file_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
            fx.create_motion_prism(&integration_scene_with_asset())
                .await?
        } else {
            fx.create_motion_prism(&scene_multi()).await?
        };
        let (root_anchor, layer_id) = if drift == "file" {
            (photo_anchor(), "photo")
        } else {
            (can_anchor(), "can")
        };
        let root = fx.add_root(prism, &root_anchor, "Keep upright.").await?;
        let proposal = seed_stale_queued(&fx, prism, &root).await?;
        let before = fx.stub.bodies().len();
        let wrong = motion_reply(
            vec![json!({
                "op": "replaceKeys",
                "sceneId": "reveal",
                "layerId": layer_id,
                "property": "rotation",
                "durationFrames": 24,
                "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
            })],
            vec![(root.id, "addressed", "Kept upright.")],
        );
        fx.stub.enqueue_delayed(&wrong, 500)?;
        let sweep_pool = pool.clone();
        let tenant = fx.tenant_a;
        let tenant_config = fx.stub.llm_config();
        let task = tokio::spawn(async move {
            agents_worker::motion::sweep_motion_proposals_tenant(
                &sweep_pool,
                &tenant_config,
                tenant,
                50,
            )
            .await
        });
        fx.stub.wait_captured(before + 1).await?;
        if drift == "head" {
            let (status, body) = fx
                .call(
                    Method::POST,
                    &format!("/v1/prisms/{prism}/versions"),
                    Some(&fx.tok_owner),
                    Some(json!({
                        "expectedBaseVersion": 1,
                        "bodyContent": scene_multi().to_string()
                    })),
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{body}");
        } else {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            sqlx::query(
                "UPDATE chat_attachments SET expires_at = now() - INTERVAL '1 hour' \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(file_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let _ = task
            .await
            .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
            .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            fx.stub.bodies().len(),
            before + 1,
            "{drift}: repair dispatched after drift"
        );
        assert_eq!(proposal_state(&fx, proposal).await?, "stale", "{drift}");
    }

    // Positive control: an unchanged approved proposal sends one masked request.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(
            prism,
            &can_anchor(),
            "Keep upright. Contact ops@example.com.",
        )
        .await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let before = fx.stub.bodies().len();
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op("reveal", "can", 0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let report =
        agents_worker::motion::sweep_motion_proposals_tenant(&pool, &config, fx.tenant_a, 50)
            .await?;
    assert_eq!(report.recovered, 1, "{report:?}");
    assert_eq!(
        fx.stub.bodies().len(),
        before + 1,
        "positive control call count"
    );
    let body = fx.stub.body(before);
    assert!(body.contains("[EMAIL_"), "mask missing: {body}");
    assert!(
        !body.contains("ops@example.com"),
        "raw email leaked: {body}"
    );
    assert_eq!(proposal_state(&fx, proposal).await?, "validating");
    Ok(())
}

#[tokio::test]
async fn dispatch_rechecks_head_grants_and_switch_each_attempt() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "dispatch_rechecks_head_grants_and_switch_each_attempt";
    if let Ok(mode) = std::env::var("REAUDIT_DISPATCH_CHILD") {
        return run_dispatch_child(&mode).await;
    }
    spawn_dispatch_child(
        NAME,
        "paused_proposals",
        &[("MOTION_PROPOSALS", "off".to_owned())],
    )
    .await?;
    spawn_dispatch_child(
        NAME,
        "paused_storyboard",
        &[("MOTION_AUTHORING", "off".to_owned())],
    )
    .await?;
    let renderer_dir = std::env::temp_dir().join(format!("reaudit-render-{}", Uuid::now_v7()));
    let renderer = crate::common::fake_motion_renderer(&renderer_dir)?;
    let stories = spawn_dispatch_child(
        NAME,
        "storyboard_positive",
        &[
            ("MOTION_RENDER_BIN", renderer.to_string_lossy().into_owned()),
            ("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()),
            ("MOTION_RENDER_TIMEOUT_MS", "30000".to_owned()),
        ],
    )
    .await;
    let _ = std::fs::remove_dir_all(&renderer_dir);
    stories?;
    run_parent_dispatch_checks().await
}

async fn seed_validating_candidate(
    fx: &Fx,
    prism_id: Uuid,
    root: &agents_server::routes_prisms_billing::dto::PrismCommentDto,
    digest: &str,
    body: &str,
    attempts: i32,
    claimed_at: chrono::DateTime<Utc>,
) -> Result<Uuid, Box<dyn Error>> {
    let old = claimed_at;
    let proposal = fx
        .seed_proposal_from_thread(prism_id, root, "queued", 0, None, old)
        .await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'validating', operations_json = '[]'::jsonb, outcomes_json = '[]'::jsonb, \
             candidate_digest = $3, candidate_body = $4, affected_scope_json = '{}'::jsonb, \
             attempts = $5, claimed_at = $6 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal)
    .bind(digest)
    .bind(body)
    .bind(attempts)
    .bind(claimed_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(proposal)
}

#[tokio::test]
async fn validating_media_never_reclaims_generation() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "validating_media_never_reclaims_generation";
    let dir = std::env::temp_dir().join(format!("reaudit-delayed-render-{}", Uuid::now_v7()));
    let fake = crate::common::fake_motion_renderer(&dir)?;
    let delayed = dir.join("delayed-render.sh");
    std::fs::write(
        &delayed,
        format!("#!/bin/sh\nsleep 0.8\nexec '{}' \"$@\"\n", fake.display()),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&delayed, std::fs::Permissions::from_mode(0o755))?;
    }
    let envs = vec![
        ("MOTION_RENDER_BIN", delayed.to_string_lossy().into_owned()),
        ("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()),
        ("MOTION_RENDER_TIMEOUT_MS", "30000".to_owned()),
    ];
    if !crate::common::enter_child_with_env(NAME, "REAUDIT_MEDIA_CHILD", &envs).await? {
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(());
    };
    let worker_pool = maintenance_pool().await.unwrap_or_else(|| fx.pool.clone());
    let config = fx.stub.llm_config();
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let candidate_body = scene_multi().to_string();
    let digest = format!("{:064x}", 0xabu64);
    let old = Utc::now() - ChronoDuration::minutes(10);
    let proposal = seed_validating_candidate(
        &fx,
        prism,
        &root,
        &digest,
        &candidate_body,
        PROPOSAL_ATTEMPT_CAP,
        old,
    )
    .await?;
    let due = proposal_tenants(&worker_pool).await?;
    assert!(
        !due.contains(&fx.tenant_a),
        "validating media wait is due for generation reclaim: {due:?}"
    );

    let store_dir = std::env::temp_dir().join(format!("reaudit-store-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&store_dir)?;
    let store = ObjectStore::local(&store_dir);
    let artifact_pool = worker_pool.clone();
    let artifact_store = store.clone();
    let artifact_tenant = fx.tenant_a;
    let artifact_task = tokio::spawn(async move {
        sweep_motion_tenant(&artifact_pool, &artifact_store, artifact_tenant, 50).await
    });
    let mut saw_rendering = false;
    for _ in 0..300 {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM prism_motion_proposal_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism)
        .bind(proposal)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        if state.as_deref() == Some("rendering") {
            saw_rendering = true;
            break;
        }
        if artifact_task.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(saw_rendering, "artifact render never claimed the candidate");
    let generation_pool = worker_pool.clone();
    let generation_config = fx.stub.llm_config();
    let generation_tenant = fx.tenant_a;
    let generation_task = tokio::spawn(async move {
        agents_worker::motion::sweep_motion_proposals_tenant(
            &generation_pool,
            &generation_config,
            generation_tenant,
            50,
        )
        .await
    });
    let generation_report = generation_task
        .await
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
    assert_eq!(
        generation_report,
        Default::default(),
        "{generation_report:?}"
    );
    let artifact_report = artifact_task
        .await
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
    assert!(
        artifact_report.proposal_rendered >= 1,
        "{artifact_report:?}"
    );
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "validating media wait called model"
    );

    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let row: (
            String,
            i32,
            Option<chrono::DateTime<Utc>>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT state, attempts, claimed_at, candidate_digest, candidate_body \
                 FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(proposal)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(row.0, "ready");
        assert_eq!(
            row.1, PROPOSAL_ATTEMPT_CAP,
            "attempts changed while media waited"
        );
        assert_eq!(
            row.2.map(|at| at.timestamp_millis()),
            Some(old.timestamp_millis()),
            "generation claim changed while media waited"
        );
        assert_eq!(row.3.as_deref(), Some(digest.as_str()));
        assert_eq!(row.4.as_deref(), Some(candidate_body.as_str()));
    }
    let again = sweep_motion_tenant(&worker_pool, &store, fx.tenant_a, 50).await?;
    assert_eq!(again.proposal_rendered, 0, "{again:?}");
    assert_eq!(again.proposal_ready, 0, "{again:?}");
    assert_eq!(fx.stub.bodies().len(), 0);
    let _ = std::fs::remove_dir_all(&store_dir);

    // Positive control: a genuinely abandoned generating claim is recovered once.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let abandoned = fx
        .seed_proposal_from_thread(prism, &root, "generating", 1, Some(old), old)
        .await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op("reveal", "can", 0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let due = proposal_tenants(&worker_pool).await?;
    assert!(
        due.contains(&fx.tenant_a),
        "abandoned tenant missing: {due:?}"
    );
    let recovered = agents_worker::motion::sweep_motion_proposals_tenant(
        &worker_pool,
        &config,
        fx.tenant_a,
        50,
    )
    .await?;
    assert_eq!(recovered.recovered, 1, "{recovered:?}");
    assert_eq!(
        fx.stub.bodies().len(),
        1,
        "abandoned generation not recovered"
    );
    assert_eq!(proposal_state(&fx, abandoned).await?, "validating");

    // Exhausted genuinely abandoned generation still fails without another model call.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let exhausted = fx
        .seed_proposal_from_thread(
            prism,
            &root,
            "generating",
            PROPOSAL_ATTEMPT_CAP,
            Some(old),
            old,
        )
        .await?;
    let failed = agents_worker::motion::sweep_motion_proposals_tenant(
        &worker_pool,
        &config,
        fx.tenant_a,
        50,
    )
    .await?;
    assert_eq!(failed.failed, 1, "{failed:?}");
    assert_eq!(proposal_state(&fx, exhausted).await?, "failed");
    assert_eq!(fx.stub.bodies().len(), 1, "exhausted claim dispatched");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
