//! N15: a Motion placement re-pin requires an Idempotency-Key scoped by actor, tenant, target
//! and payload. The live actor/Prism/root/version are authorized before replay; a concurrent
//! identical retry returns one revision with one audit event; a fresh key still sees stale 409.

use std::error::Error;
use std::sync::Arc;

use crate::motion_proposal_support::*;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tokio::task::JoinSet;
use tower::ServiceExt;
use uuid::Uuid;

async fn save_raw_version(fx: &Fx, prism_id: Uuid, body: &Value) -> Result<Value, Box<dyn Error>> {
    let latest = fx
        .versions(prism_id)
        .await?
        .into_iter()
        .map(|(version, _)| version)
        .max()
        .ok_or("prism has no base version")?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": latest,
                "bodyContent": body.to_string()
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    Ok(value)
}

fn repin_body(expected: i32, anchor: &Value) -> Value {
    json!({"anchor": anchor, "expectedPlacementRevision": expected})
}

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

async fn placement_updated_audits(fx: &Fx, prism_id: Uuid) -> Result<i64, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
         WHERE tenant_id = $1 AND resource_id = $2 \
           AND action = 'prism.comment.placement.updated'",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

async fn placement_row(
    fx: &Fx,
    prism_id: Uuid,
    root_id: Uuid,
    version: i32,
) -> Result<Option<(String, i32, Value)>, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let row = sqlx::query_as(
        "SELECT mapping_state, placement_revision, anchor_json \
         FROM prism_comment_placements \
         WHERE tenant_id = $1 AND prism_id = $2 AND root_id = $3 AND version = $4",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(root_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(row)
}

async fn grant_access(
    fx: &Fx,
    prism_id: Uuid,
    user: agents_kernel::UserId,
    level: &str,
) -> Result<(), Box<dyn Error>> {
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            Some(&fx.tok_owner),
            Some(json!({
                "principalKind": "user",
                "principalId": user,
                "accessLevel": level
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    Ok(())
}

async fn idempotency_row_count(fx: &Fx, prism_id: Uuid) -> Result<i64, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM idempotency_records \
         WHERE tenant_id = $1 AND action = 'prism.comment.placement.update' \
           AND resource LIKE $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(format!("prism:{prism_id}:%"))
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(count)
}

#[tokio::test]
async fn repin_requires_key_replays_identical_response_and_conflicts_on_changed_payload()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let anchor = can_anchor();
    let root = fx.add_root(prism, &anchor, "Keep the can upright.").await?;
    grant_access(&fx, prism, fx.viewer, "view").await?;
    grant_access(&fx, prism, fx.other, "edit").await?;
    let path = format!("/v1/prisms/{prism}/comments/{}/placements/2", root.id);

    // Authorized missing key is 400; a viewer without edit access is denied before key or replay.
    let (status, value) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(repin_body(0, &anchor)),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "idempotency_key_required", "{value}");
    let (status, value) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_viewer),
            Some(repin_body(0, &anchor)),
            Some(&format!("viewer-key-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "permission_denied", "{value}");

    // Positive control: first keyed save succeeds and records revision 1 plus one audit event.
    let key = format!("repin-{}", Uuid::now_v7());
    let body = repin_body(0, &anchor);
    let (status, first) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first.get("mappingState").and_then(Value::as_str),
        Some("manually_pinned")
    );
    assert_eq!(first.get("placementRevision"), Some(&json!(1)));
    assert_eq!(placement_updated_audits(&fx, prism).await?, 1);

    // A retry that lost its response replays the identical revision and placement, not a 409 or
    // a second audit, even though the row now differs from the request's expected revision 0.
    let (status, replay) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, first);
    assert_eq!(placement_updated_audits(&fx, prism).await?, 1);
    assert_eq!(
        placement_row(&fx, prism, root.id, 2).await?.map(|r| r.1),
        Some(1)
    );
    assert_eq!(idempotency_row_count(&fx, prism).await?, 1);

    // The same key with a genuinely changed payload conflicts and leaves the stored row alone.
    let mut changed = anchor.clone();
    if let Some(map) = changed.as_object_mut() {
        map.insert("startFrame".to_owned(), json!(30));
        map.insert("referenceFrame".to_owned(), json!(30));
        map.insert("endFrameExclusive".to_owned(), json!(31));
        map.insert("sceneOffsetFrames".to_owned(), json!(30));
    }
    let (status, conflict) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(repin_body(0, &changed)),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict", "{conflict}");
    assert_eq!(
        placement_row(&fx, prism, root.id, 2).await?.map(|r| r.1),
        Some(1)
    );
    assert_eq!(placement_updated_audits(&fx, prism).await?, 1);

    // A fresh key against the now-stale expected revision still gets a fresh state conflict.
    let (status, stale) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&format!("stale-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(error_code(&stale), "conflict", "{stale}");
    assert_eq!(placement_updated_audits(&fx, prism).await?, 1);

    // A fresh key at the current revision succeeds and advances the placement revision once.
    let (status, second) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(repin_body(1, &anchor)),
            Some(&format!("repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second.get("placementRevision"), Some(&json!(2)));
    assert_eq!(placement_updated_audits(&fx, prism).await?, 2);

    // A key is scoped by target: the same owner key on version 3 is a separate commitment.
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let v3 = placement_row(&fx, prism, root.id, 3)
        .await?
        .ok_or("v3 placement missing before target-scope check")?;
    let path3 = format!("/v1/prisms/{prism}/comments/{}/placements/3", root.id);
    let (status, third) = fx
        .call(
            Method::PUT,
            &path3,
            Some(&fx.tok_owner),
            Some(repin_body(v3.1, &anchor)),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{third}");
    assert_eq!(third.get("placementRevision"), Some(&json!(2)));
    assert_eq!(placement_updated_audits(&fx, prism).await?, 3);

    // A viewer presenting the owner's committed key is denied before any replay.
    let (status, viewer) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_viewer),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{viewer}");
    assert_eq!(error_code(&viewer), "permission_denied", "{viewer}");

    // The key is scoped by actor: another editor reusing the key does not replay the owner.
    let (status, other) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_other),
            Some(body),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{other}");
    assert_eq!(error_code(&other), "conflict", "{other}");
    Ok(())
}

async fn concurrent_request(
    app: axum::Router,
    path: String,
    token: String,
    body: Value,
    key: String,
    barrier: Arc<Barrier>,
) -> Result<(StatusCode, Value), String> {
    barrier.wait().await;
    let request = Request::builder()
        .method(Method::PUT)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("Idempotency-Key", key)
        .body(Body::from(body.to_string()))
        .map_err(|err| err.to_string())?;
    let response = match app.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|err| err.to_string())?
        .to_bytes();
    let value: Value = serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
    Ok((status, value))
}

#[tokio::test]
async fn concurrent_identical_keyed_repins_return_one_revision_and_one_audit()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let anchor = can_anchor();
    let root = fx.add_root(prism, &anchor, "Concurrent re-pin.").await?;
    let path = format!("/v1/prisms/{prism}/comments/{}/placements/2", root.id);
    let key = format!("concurrent-repin-{}", Uuid::now_v7());
    let body = repin_body(0, &anchor);
    let barrier = Arc::new(Barrier::new(3));
    let mut tasks = JoinSet::new();
    for _ in 0..2 {
        tasks.spawn(concurrent_request(
            fx.app.clone(),
            path.clone(),
            fx.tok_owner.clone(),
            body.clone(),
            key.clone(),
            Arc::clone(&barrier),
        ));
    }
    barrier.wait().await;
    let mut responses = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        let task_result = match joined {
            Ok(inner) => inner,
            Err(err) => {
                return Err(Box::new(std::io::Error::other(err.to_string())) as Box<dyn Error>);
            }
        };
        let (status, value): (StatusCode, Value) = match task_result {
            Ok((status, value)) => (status, value),
            Err(err) => {
                return Err(Box::new(std::io::Error::other(err)) as Box<dyn Error>);
            }
        };
        assert_eq!(status, StatusCode::OK, "{value}");
        responses.push(value);
    }
    assert_eq!(responses.len(), 2);
    assert_eq!(responses.first(), responses.get(1));
    assert_eq!(
        responses
            .first()
            .and_then(|value| value.get("placementRevision")),
        Some(&json!(1))
    );
    assert_eq!(
        placement_row(&fx, prism, root.id, 2).await?.map(|r| r.1),
        Some(1)
    );
    assert_eq!(placement_updated_audits(&fx, prism).await?, 1);
    assert_eq!(idempotency_row_count(&fx, prism).await?, 1);

    // Retry after both concurrent responses also replays the same commitment.
    let (status, replay) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(Some(&replay), responses.first());
    assert_eq!(placement_updated_audits(&fx, prism).await?, 1);

    // Different fresh keys at the same expected revision race under the root lock: exactly one
    // inserts revision 1 and the other sees the committed row and returns a fresh 409.
    let prism2 = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism2, &scene_multi()).await?;
    let root2 = fx.add_root(prism2, &anchor, "Fresh-key race.").await?;
    let path2 = format!("/v1/prisms/{prism2}/comments/{}/placements/2", root2.id);
    let barrier2 = Arc::new(Barrier::new(3));
    let mut fresh_tasks = JoinSet::new();
    for index in 0..2 {
        fresh_tasks.spawn(concurrent_request(
            fx.app.clone(),
            path2.clone(),
            fx.tok_owner.clone(),
            repin_body(0, &anchor),
            format!("fresh-race-{index}-{}", Uuid::now_v7()),
            Arc::clone(&barrier2),
        ));
    }
    barrier2.wait().await;
    let mut fresh_statuses = Vec::new();
    while let Some(joined) = fresh_tasks.join_next().await {
        let task_result = match joined {
            Ok(inner) => inner,
            Err(err) => {
                return Err(Box::new(std::io::Error::other(err.to_string())) as Box<dyn Error>);
            }
        };
        let (status, value) = match task_result {
            Ok((status, value)) => (status, value),
            Err(err) => {
                return Err(Box::new(std::io::Error::other(err)) as Box<dyn Error>);
            }
        };
        assert!(
            matches!(status, StatusCode::OK | StatusCode::CONFLICT),
            "unexpected race status {status}: {value}"
        );
        fresh_statuses.push(status);
    }
    fresh_statuses.sort();
    assert_eq!(fresh_statuses, vec![StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        placement_row(&fx, prism2, root2.id, 2).await?.map(|r| r.1),
        Some(1)
    );
    assert_eq!(placement_updated_audits(&fx, prism2).await?, 1);
    Ok(())
}

#[tokio::test]
async fn repin_replay_cannot_read_deleted_root_or_deleted_prism() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let anchor = can_anchor();
    let root = fx
        .add_root(prism, &anchor, "Delete me after re-pin.")
        .await?;
    let path = format!("/v1/prisms/{prism}/comments/{}/placements/2", root.id);
    let key = format!("deleted-root-repin-{}", Uuid::now_v7());
    let body = repin_body(0, &anchor);
    let (status, first) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism}/comments/{}", root.id),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, missing) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert!(missing.get("placementRevision").is_none(), "{missing}");

    // Positive control on another Prism: committed key replays, then deleting the Prism
    // invalidates the cached placement too.
    let prism2 = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism2, &scene_multi()).await?;
    let root2 = fx.add_root(prism2, &anchor, "Delete Prism.").await?;
    let path2 = format!("/v1/prisms/{prism2}/comments/{}/placements/2", root2.id);
    let key2 = format!("deleted-prism-repin-{}", Uuid::now_v7());
    let (status, first2) = fx
        .call(
            Method::PUT,
            &path2,
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key2),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{first2}");
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism2}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, missing2) = fx
        .call(
            Method::PUT,
            &path2,
            Some(&fx.tok_owner),
            Some(body),
            Some(&key2),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing2}");
    assert!(missing2.get("placementRevision").is_none(), "{missing2}");
    Ok(())
}

#[tokio::test]
async fn repin_replay_survives_paused_switch_but_fresh_intent_is_refused()
-> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_REPIN_PAUSED_CHILD").is_err() {
        let Some(fx) = Fx::new().await? else {
            return Ok(());
        };
        let prism = fx.create_motion_prism(&scene_multi()).await?;
        save_raw_version(&fx, prism, &scene_multi()).await?;
        let anchor = can_anchor();
        let root = fx.add_root(prism, &anchor, "Paused replay.").await?;
        let path = format!("/v1/prisms/{prism}/comments/{}/placements/2", root.id);
        let key = format!("paused-repin-{}", Uuid::now_v7());
        let body = repin_body(0, &anchor);
        let (status, first) = fx
            .call(
                Method::PUT,
                &path,
                Some(&fx.tok_owner),
                Some(body.clone()),
                Some(&key),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        let exe = std::env::current_exe()?;
        let output = tokio::process::Command::new(exe)
            .args([
                "--exact",
                "it_prism_motion_repin::repin_replay_survives_paused_switch_but_fresh_intent_is_refused",
                "--nocapture",
            ])
            .env("MOTION_REPIN_PAUSED_CHILD", "1")
            .env("MOTION_REVIEW", "off")
            .env("MOTION_REPIN_PRISM", prism.to_string())
            .env("MOTION_REPIN_ROOT", root.id.to_string())
            .env("MOTION_REPIN_TOKEN", &fx.tok_owner)
            .env("MOTION_REPIN_KEY", &key)
            .env("MOTION_REPIN_BODY", body.to_string())
            .env("MOTION_REPIN_EXPECTED_REVISION", "1")
            .output()
            .await?;
        assert!(
            output.status.success(),
            "paused replay child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(placement_updated_audits(&fx, prism).await?, 1);
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = Uuid::parse_str(&std::env::var("MOTION_REPIN_PRISM")?)?;
    let root = Uuid::parse_str(&std::env::var("MOTION_REPIN_ROOT")?)?;
    let token = std::env::var("MOTION_REPIN_TOKEN")?;
    let key = std::env::var("MOTION_REPIN_KEY")?;
    let body: Value = serde_json::from_str(&std::env::var("MOTION_REPIN_BODY")?)?;
    let expected = std::env::var("MOTION_REPIN_EXPECTED_REVISION")?.parse::<i64>()?;
    let path = format!("/v1/prisms/{prism}/comments/{root}/placements/2");
    let (status, replay) = fx
        .call(
            Method::PUT,
            &path,
            Some(&token),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay.get("placementRevision"), Some(&json!(1)));
    assert_eq!(
        replay.get("mappingState").and_then(Value::as_str),
        Some("manually_pinned")
    );
    let fresh_anchor = body.get("anchor").ok_or("child anchor missing")?;
    let fresh = repin_body(i32::try_from(expected)?, fresh_anchor);
    let (status, refused) = fx
        .call(
            Method::PUT,
            &path,
            Some(&token),
            Some(fresh),
            Some(&format!("fresh-paused-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(error_code(&refused), "motion_disabled", "{refused}");
    Ok(())
}
