//! Audit remediation regressions: dispatch reauthorization, verified preview media, expiry races
//! and durable recovery hooks.
use crate::motion_proposal_support::*;

use std::error::Error;
use std::time::Duration;

use agents_worker::motion::{
    ProposalLlmConfig, sweep_motion_proposals_tenant, sweep_motion_tenant,
};
use axum::http::{Method, StatusCode};
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

fn rotation_op(value: f64) -> Value {
    json!({
        "op": "replaceKeys",
        "sceneId": "reveal",
        "layerId": "can",
        "property": "rotation",
        "keys": [{"frame": 0, "value": value, "ease": "hold"}]
    })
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

async fn seed_stale_queued(
    fx: &Fx,
    prism_id: Uuid,
    root: &agents_server::routes_prisms_billing::dto::PrismCommentDto,
) -> Result<Uuid, Box<dyn Error>> {
    let old = Utc::now() - ChronoDuration::minutes(10);
    fx.seed_proposal_from_thread(prism_id, root, "queued", 0, None, old)
        .await
}

#[tokio::test]
async fn proposal_revocation_before_dispatch_sends_nothing() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let config = fx.stub.llm_config();

    // 1. Prism deleted after the proposal was committed.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep it upright.")
        .await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
        .bind(fx.tenant_a.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let report = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(report.recovered + report.failed, 0, "{report:?}");
    assert_eq!(proposal_state(&fx, proposal).await?, "stale");
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "model was called after prism deletion"
    );

    // 2. Selected root removed after creation.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep it upright.")
        .await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("DELETE FROM prism_comments WHERE tenant_id = $1 AND id = $2")
        .bind(fx.tenant_a.as_uuid())
        .bind(root.id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, proposal).await?, "stale");
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "model was called after root deletion"
    );

    // 3. Placement revision moved.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep it upright.")
        .await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_comment_placements SET placement_revision = placement_revision + 1 \
         WHERE tenant_id = $1 AND root_id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(root.id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, proposal).await?, "stale");
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "model was called after placement move"
    );

    // 4. Selected reply removed without bumping the root revision.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep it upright.")
        .await?;
    let reply_id = Uuid::now_v7();
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_comments \
           (id, tenant_id, prism_id, version, parent_id, author_user_id, author_label, \
            anchor_kind, anchor_json, body, status, revision) \
         VALUES ($1, $2, $3, 1, $4, $5, 'Owner', 'motion', $6, 'Reply canary', 'open', 1)",
    )
    .bind(reply_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(prism)
    .bind(root.id)
    .bind(fx.owner.as_uuid())
    .bind(can_anchor())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("DELETE FROM prism_comments WHERE tenant_id = $1 AND id = $2")
        .bind(fx.tenant_a.as_uuid())
        .bind(reply_id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(proposal_state(&fx, proposal).await?, "stale");
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "model was called after reply removal"
    );

    // 5. Actor loses edit access.
    let Some(revoked) = Fx::new().await? else {
        return Ok(());
    };
    let prism = revoked.create_motion_prism(&scene_multi()).await?;
    let root = revoked
        .add_root(prism, &can_anchor(), "Keep it upright.")
        .await?;
    let proposal = seed_stale_queued(&revoked, prism, &root).await?;
    let mut tx = revoked
        .pool
        .begin_tenant(revoked.tenant_a, Some(revoked.owner))
        .await?;
    sqlx::query("DELETE FROM role_assignments WHERE tenant_id = $1 AND user_id = $2")
        .bind(revoked.tenant_a.as_uuid())
        .bind(revoked.owner.as_uuid())
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    sweep_motion_proposals_tenant(
        &revoked.pool,
        &revoked.stub.llm_config(),
        revoked.tenant_a,
        50,
    )
    .await?;
    assert_eq!(proposal_state(&revoked, proposal).await?, "stale");
    assert_eq!(
        revoked.stub.bodies().len(),
        0,
        "model was called after edit access was revoked"
    );
    Ok(())
}

#[tokio::test]
async fn proposal_revocation_before_repair_dispatch_sends_no_second_request()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep it upright.")
        .await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let wrong = motion_reply(
        vec![json!({
            "op": "replaceKeys",
            "sceneId": "reveal",
            "layerId": "can",
            "property": "rotation",
            "durationFrames": 24,
            "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
        })],
        vec![(root.id, "addressed", "Kept the can upright.")],
    );
    fx.stub.enqueue_delayed(&wrong, 600)?;
    let pool = fx.pool.clone();
    let config = fx.stub.llm_config();
    let tenant = fx.tenant_a;
    let task =
        tokio::spawn(
            async move { sweep_motion_proposals_tenant(&pool, &config, tenant, 50).await },
        );
    fx.stub.wait_captured(1).await?;
    // Revoke the selected root while the first reply is still in flight.
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("DELETE FROM prism_comments WHERE tenant_id = $1 AND id = $2")
        .bind(fx.tenant_a.as_uuid())
        .bind(root.id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let _ = task
        .await
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        fx.stub.bodies().len(),
        1,
        "repair request was sent after revocation"
    );
    assert_eq!(proposal_state(&fx, proposal).await?, "stale");
    Ok(())
}

#[tokio::test]
async fn proposal_dispatch_masks_all_turns_and_projects_design_tokens() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(
            prism,
            &can_anchor(),
            "SELECTED keep upright; contact selected-canary@example.com",
        )
        .await?;
    fx.stub.enqueue(&motion_reply(
        vec![json!({
            "op": "replaceKeys",
            "sceneId": "reveal",
            "layerId": "can",
            "property": "rotation",
            "durationFrames": 24,
            "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
        })],
        vec![(
            root.id,
            "addressed",
            "Reply canary reply-canary@example.com",
        )],
    ))?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    // Inject a frozen design snapshot with allowlisted and forbidden fields.
    let snapshot = json!({
        "id": "SECRET_ID",
        "name": "Acme Brand",
        "rulesMarkdown": "SECRET_RULE",
        "hidden": "SECRET_FIELD",
        "tokensJson": {
            "color": {"primary": "#123456", "secretKey": "SECRET_COLOR"},
            "typography": {"bodyFont": "Brand Sans"},
            "hidden": {"token": "SECRET_GROUP"}
        }
    });
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_versions SET design_snapshot_json = $3 \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism)
    .bind(&snapshot)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let key = format!("proposal-{}", Uuid::now_v7());
    let (status, created) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "threads": [thread_ref(&root)],
                "instruction": "Tighten for ops-canary@example.com"
            })),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    fx.stub.wait_captured(2).await?;
    let first = fx.stub.body(0);
    let second = fx.stub.body(1);
    for (index, body) in [&first, &second].into_iter().enumerate() {
        assert!(
            body.contains("Acme Brand"),
            "call {index} missing design name: {body}"
        );
        assert!(
            body.contains("#123456"),
            "call {index} missing design color: {body}"
        );
        for secret in [
            "SECRET_ID",
            "SECRET_RULE",
            "SECRET_FIELD",
            "SECRET_COLOR",
            "SECRET_GROUP",
            "selected-canary@example.com",
            "reply-canary@example.com",
            "ops-canary@example.com",
        ] {
            assert!(
                !body.contains(secret),
                "call {index} leaked {secret}: {body}"
            );
        }
        assert!(
            body.contains("[EMAIL_"),
            "call {index} did not mask email: {body}"
        );
    }
    assert!(
        second.contains("Reply canary"),
        "restored assistant repair turn was not sent: {second}"
    );
    Ok(())
}

#[tokio::test]
async fn proposal_requires_verified_media_before_ready_and_accept() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let (status, created) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals"),
            Some(&fx.tok_owner),
            Some(json!({"expectedBaseVersion": 1, "threads": [thread_ref(&root)]})),
            Some(&format!("proposal-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let proposal_id: Uuid =
        serde_json::from_value(created.get("id").cloned().unwrap_or(Value::Null))?;
    let mut validating = Value::Null;
    for _ in 0..200 {
        let (status, value) = fx
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
                Some(&fx.tok_owner),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        if value.get("state").and_then(Value::as_str) == Some("validating") {
            validating = value;
            break;
        }
        if value.get("state").and_then(Value::as_str) == Some("ready") {
            return Err(
                format!("proposal became ready without a verified visual proof: {value}").into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        validating.get("state").and_then(Value::as_str),
        Some("validating"),
        "{validating}"
    );
    let digest = validating
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("digest")?
        .to_owned();
    let candidate_body = validating
        .get("candidateBody")
        .and_then(Value::as_str)
        .ok_or("candidate body")?
        .to_owned();
    let (status, denied) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": digest,
                "resolveRootIds": [root.id]
            })),
            Some(&format!("accept-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(
        fx.versions(prism).await?.len(),
        1,
        "unverified preview created a version"
    );
    let comments: Value = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism}/comments"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?
        .1;
    let root_open = comments
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find(|item| {
                item.get("id").and_then(Value::as_str) == Some(root.id.to_string().as_str())
            })
        })
        .and_then(|item| item.get("status"))
        .and_then(Value::as_str);
    assert_eq!(
        root_open,
        Some("open"),
        "unverified preview resolved a root"
    );

    // Positive control: verified proof promotes and accepts into v2.
    fx.seed_proposal_proof(prism, proposal_id, &digest, &candidate_body)
        .await?;
    let (_, ready) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": digest,
                "resolveRootIds": [root.id]
            })),
            Some(&format!("accept-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{accepted}");
    assert_eq!(accepted.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(fx.versions(prism).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn proposal_corrupt_and_missing_media_never_become_ready_or_resolve()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // Missing media: asset references a file with no attachment row.
    let missing_scene = json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack", "fileId": "00000000-0000-4000-8000-000000000009",
            "hash": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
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
    });
    let anchor = layer_anchor(
        "reveal",
        "photo",
        10,
        11,
        10,
        [400.0 / 1920.0, 300.0 / 1080.0],
        0,
    );
    let file_id = Uuid::parse_str("00000000-0000-4000-8000-000000000009")?;
    for corrupt in [false, true] {
        let scene = if corrupt {
            use base64::Engine as _;
            let png = base64::engine::general_purpose::STANDARD
                .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=")?;
            let hash = fx
                .seed_attachment_bytes(file_id, "source.png", "image/png", &png)
                .await?;
            let mut scene = missing_scene.clone();
            let asset = scene
                .pointer_mut("/assets/0")
                .and_then(Value::as_object_mut)
                .ok_or("missing test asset")?;
            asset.insert("hash".to_owned(), json!(format!("sha256:{hash}")));
            asset.insert("bytes".to_owned(), json!(u64::try_from(png.len())?));
            scene
        } else {
            fx.seed_attachment_meta(
                file_id,
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "image/png",
                20480,
            )
            .await?;
            missing_scene.clone()
        };
        let prism = fx.create_motion_prism(&scene).await?;
        if corrupt {
            agents_storage::ObjectStore::default()
                .put(
                    &format!(
                        "tenants/{}/files/00000000-0000-4000-8000-000000000009/upload",
                        fx.tenant_a.as_uuid()
                    ),
                    b"corrupt bytes",
                    "image/png",
                )
                .await
                .map_err(|_| "corrupt bytes")?;
        } else {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
            sqlx::query("DELETE FROM chat_attachments WHERE tenant_id = $1 AND id = $2")
                .bind(fx.tenant_a.as_uuid())
                .bind(file_id)
                .execute(tx.conn())
                .await?;
            tx.commit().await?;
        }
        let root = fx.add_root(prism, &anchor, "Keep it still.").await?;
        fx.stub.enqueue(&motion_reply(
            vec![json!({
                "op": "replaceKeys", "sceneId": "reveal", "layerId": "photo",
                "property": "rotation",
                "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
            })],
            vec![(root.id, "addressed", "Kept it still.")],
        ))?;
        let (status, created) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism}/motion/proposals"),
                Some(&fx.tok_owner),
                Some(json!({"expectedBaseVersion": 1, "threads": [thread_ref(&root)]})),
                Some(&format!("proposal-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let proposal_id: Uuid =
            serde_json::from_value(created.get("id").cloned().unwrap_or(Value::Null))?;
        let mut failed = Value::Null;
        for _ in 0..300 {
            let (status, value) = fx
                .call(
                    Method::GET,
                    &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
                    Some(&fx.tok_owner),
                    None,
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{value}");
            let state = value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(
                state,
                "failed" | "needs_input" | "stale" | "expired" | "ready"
            ) {
                failed = value;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            failed.get("state").and_then(Value::as_str),
            Some("failed"),
            "{failed}"
        );
        assert_eq!(
            failed.get("errorCode").and_then(Value::as_str),
            Some("asset_unavailable"),
            "{failed}"
        );
        assert_eq!(fx.versions(prism).await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn empty_or_unsupported_outcome_is_needs_input_never_ready() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    for operations in [vec![], vec![rotation_op(0.0)]] {
        let prism = fx.create_motion_prism(&scene_multi()).await?;
        let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
        let reply = if operations.is_empty() {
            motion_reply(vec![], vec![(root.id, "addressed", "Done.")])
        } else {
            motion_reply(operations, vec![(root.id, "unsupported", "Not possible.")])
        };
        fx.stub.enqueue(&reply)?;
        let ended = fx
            .create_ready_proposal(prism, vec![thread_ref(&root)], json!({}))
            .await?;
        assert_eq!(
            ended.get("state").and_then(Value::as_str),
            Some("needs_input"),
            "{ended}"
        );
        assert!(ended.get("candidateDigest").is_some_and(Value::is_null));
        assert_eq!(fx.versions(prism).await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn accept_rechecks_visual_proof_digest_and_engine_under_lock() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let ready = fx
        .create_ready_proposal(prism, vec![thread_ref(&root)], json!({}))
        .await?;
    let proposal_id: Uuid =
        serde_json::from_value(ready.get("id").cloned().unwrap_or(Value::Null))?;
    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("digest")?
        .to_owned();
    for tamper in ["digest", "engine", "missing"] {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        match tamper {
            "digest" => {
                sqlx::query(
                    "UPDATE prism_motion_proposal_artifacts SET source_sha256 = $3 \
                     WHERE tenant_id = $1 AND proposal_id = $2",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(proposal_id)
                .bind("0".repeat(64))
                .execute(tx.conn())
                .await?;
            }
            "engine" => {
                sqlx::query(
                    "UPDATE prism_motion_proposal_artifacts SET engine_fingerprint = 'old-engine' \
                     WHERE tenant_id = $1 AND proposal_id = $2",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(proposal_id)
                .execute(tx.conn())
                .await?;
            }
            _ => {
                sqlx::query(
                    "DELETE FROM prism_motion_proposal_artifacts \
                     WHERE tenant_id = $1 AND proposal_id = $2",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(proposal_id)
                .execute(tx.conn())
                .await?;
            }
        }
        tx.commit().await?;
        let (status, denied) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
                Some(&fx.tok_owner),
                Some(json!({
                    "expectedBaseVersion": 1,
                    "candidateDigest": digest,
                    "resolveRootIds": [root.id]
                })),
                Some(&format!("tamper-{tamper}-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{tamper}: {denied}");
        assert_eq!(fx.versions(prism).await?.len(), 1, "{tamper}");
    }
    Ok(())
}

#[tokio::test]
async fn lost_candidate_media_hook_recovers_once_on_sweep() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "lost_candidate_media_hook_recovers_once_on_sweep";
    let dir = std::env::temp_dir().join(format!("lost-hook-render-{}", Uuid::now_v7()));
    let renderer = crate::common::fake_motion_renderer(&dir)?;
    let envs = vec![
        ("MOTION_RENDER_BIN", renderer.to_string_lossy().into_owned()),
        ("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()),
        ("MOTION_RENDER_TIMEOUT_MS", "30000".to_owned()),
    ];
    if !crate::common::enter_child_with_env(NAME, "LOST_HOOK_CHILD", &envs).await? {
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    let candidate_body = scene_multi().to_string();
    let digest = format!("{:064x}", 0xabu64);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'validating', operations_json = '[]'::jsonb, \
             outcomes_json = '[]'::jsonb, candidate_digest = $3, candidate_body = $4, \
             affected_scope_json = '{}'::jsonb \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal)
    .bind(&digest)
    .bind(&candidate_body)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let store = agents_storage::ObjectStore::local(dir.join("storage"));
    let report = sweep_motion_tenant(&fx.pool, &store, fx.tenant_a, 50).await?;
    assert_eq!(report.proposal_rendered, 1, "{report:?}");
    assert_eq!(proposal_state(&fx, proposal).await?, "ready");
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let artifact_state: String = sqlx::query_scalar(
        "SELECT state FROM prism_motion_proposal_artifacts \
         WHERE tenant_id = $1 AND proposal_id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(artifact_state, "ready");
    let again = sweep_motion_tenant(&fx.pool, &store, fx.tenant_a, 50).await?;
    assert_eq!(again.proposal_rendered, 0, "{again:?}");
    assert_eq!(again.proposal_ready, 0, "{again:?}");
    Ok(())
}

#[tokio::test]
async fn proposal_expiry_sweep_keeps_accepted_history() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let ready = fx
        .create_ready_proposal(prism, vec![thread_ref(&root)], json!({}))
        .await?;
    let proposal_id: Uuid =
        serde_json::from_value(ready.get("id").cloned().unwrap_or(Value::Null))?;
    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("digest")?
        .to_owned();
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": digest,
                "resolveRootIds": [root.id]
            })),
            Some(&format!("accept-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{accepted}");
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_proposals SET expires_at = now() - INTERVAL '1 hour' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let report =
        sweep_motion_proposals_tenant(&fx.pool, &ProposalLlmConfig::default(), fx.tenant_a, 50)
            .await?;
    assert_eq!(report.expired, 0, "{report:?}");
    let (status, after) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after.get("state").and_then(Value::as_str), Some("accepted"));
    assert_eq!(
        after.get("acceptedVersion").and_then(Value::as_i64),
        Some(2)
    );
    assert!(
        after
            .get("operations")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()),
        "accepted operations were garbage-collected: {after}"
    );
    assert!(
        after
            .get("candidateDigest")
            .and_then(Value::as_str)
            .is_some()
    );
    assert!(after.get("candidateBody").and_then(Value::as_str).is_some());
    Ok(())
}

#[tokio::test]
async fn delayed_candidate_media_stays_validating_until_verified() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "delayed_candidate_media_stays_validating_until_verified";
    let dir = std::env::temp_dir().join(format!("delayed-render-{}", Uuid::now_v7()));
    let fake = crate::common::fake_motion_renderer(&dir)?;
    let delayed = dir.join("delayed-motion-render.sh");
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
    if !crate::common::enter_child_with_env(NAME, "DELAYED_MEDIA_CHILD", &envs).await? {
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let (status, created) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals"),
            Some(&fx.tok_owner),
            Some(json!({"expectedBaseVersion": 1, "threads": [thread_ref(&root)]})),
            Some(&format!("proposal-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let proposal_id: Uuid =
        serde_json::from_value(created.get("id").cloned().unwrap_or(Value::Null))?;
    let mut digest = String::new();
    let mut saw_validating = false;
    for _ in 0..400 {
        let (status, value) = fx
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
                Some(&fx.tok_owner),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let state = value
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if state == "validating"
            && let Some(found) = value.get("candidateDigest").and_then(Value::as_str)
        {
            saw_validating = true;
            digest = found.to_owned();
            let (status, denied) = fx
                .call(
                    Method::POST,
                    &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
                    Some(&fx.tok_owner),
                    Some(json!({
                        "expectedBaseVersion": 1,
                        "candidateDigest": digest,
                        "resolveRootIds": [root.id]
                    })),
                    Some(&format!("delayed-accept-{}", Uuid::now_v7())),
                )
                .await?;
            assert_eq!(status, StatusCode::CONFLICT, "{denied}");
            assert_eq!(fx.versions(prism).await?.len(), 1);
            break;
        }
        if state == "ready" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        saw_validating,
        "delayed media never held the proposal in validating"
    );
    let mut ready = Value::Null;
    for _ in 0..400 {
        let (status, value) = fx
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
                Some(&fx.tok_owner),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        if value.get("state").and_then(Value::as_str) == Some("ready") {
            ready = value;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": digest,
                "resolveRootIds": [root.id]
            })),
            Some(&format!("delayed-accept-ok-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{accepted}");
    assert_eq!(accepted.get("version").and_then(Value::as_i64), Some(2));
    Ok(())
}

#[tokio::test]
async fn proposal_expiry_sweep_expires_abandoned_ready_candidates() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let ready = fx
        .create_ready_proposal(prism, vec![thread_ref(&root)], json!({}))
        .await?;
    let proposal_id: Uuid =
        serde_json::from_value(ready.get("id").cloned().unwrap_or(Value::Null))?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_proposals SET expires_at = now() - INTERVAL '1 hour' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let report =
        sweep_motion_proposals_tenant(&fx.pool, &ProposalLlmConfig::default(), fx.tenant_a, 50)
            .await?;
    assert_eq!(report.expired, 1, "{report:?}");
    let (status, after) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after.get("state").and_then(Value::as_str), Some("expired"));
    assert!(
        after
            .get("operations")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    );
    assert!(after.get("candidateDigest").is_some_and(Value::is_null));
    Ok(())
}

#[tokio::test]
async fn lost_proposal_generation_hook_is_recovered_once() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism, &can_anchor(), "Keep upright.").await?;
    let proposal = seed_stale_queued(&fx, prism, &root).await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let config = fx.stub.llm_config();
    let report = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(report.recovered, 1, "{report:?}");
    assert_eq!(proposal_state(&fx, proposal).await?, "validating");
    assert_eq!(fx.stub.bodies().len(), 1);
    let again = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(again, Default::default());
    assert_eq!(fx.stub.bodies().len(), 1, "recovery called the model twice");
    Ok(())
}

#[tokio::test]
async fn addressed_outcome_must_match_a_supported_change_and_cannot_resolve_unrelated()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root_a = fx
        .add_root(prism, &can_anchor(), "Keep can upright.")
        .await?;
    let root_b = fx
        .add_root(prism, &headline_anchor(), "Change headline.")
        .await?;
    let refs = vec![thread_ref(&root_a), thread_ref(&root_b)];
    // Operation changes only root A's layer, but claims both roots addressed.
    let unsupported = motion_reply(
        vec![rotation_op(0.0)],
        vec![
            (root_a.id, "addressed", "Kept upright."),
            (root_b.id, "addressed", "Changed headline."),
        ],
    );
    fx.stub.enqueue(&unsupported)?;
    fx.stub.enqueue(&unsupported)?;
    let failed = fx
        .create_ready_proposal(prism, refs.clone(), json!({}))
        .await?;
    assert_eq!(
        failed.get("state").and_then(Value::as_str),
        Some("failed"),
        "{failed}"
    );
    assert_eq!(fx.versions(prism).await?.len(), 1);
    let diagnostics = failed
        .get("diagnostics")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        diagnostics
            .iter()
            .any(|text| text.contains("supported change")),
        "missing outcome binding diagnostic: {failed}"
    );
    // Positive control: the supported address resolves A, leaving B clarify open.
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op(0.0)],
        vec![
            (root_a.id, "addressed", "Kept upright."),
            (root_b.id, "clarify", "Which headline?"),
        ],
    ))?;
    let ready = fx.create_ready_proposal(prism, refs, json!({})).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let proposal_id: Uuid =
        serde_json::from_value(ready.get("id").cloned().unwrap_or(Value::Null))?;
    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("digest")?
        .to_owned();
    // Attempting to resolve the unrelated clarify root is refused.
    let (status, denied) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/motion/proposals/{proposal_id}/accept"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": digest,
                "resolveRootIds": [root_b.id]
            })),
            Some(&format!("unrelated-resolve-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{denied}");
    assert_eq!(fx.versions(prism).await?.len(), 1);
    Ok(())
}
