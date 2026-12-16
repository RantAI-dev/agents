//! M10: concurrent proposal acceptance, idempotent replay, manual-save race and reply race.
use crate::motion_proposal_support::*;

use std::error::Error;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Barrier;
use uuid::Uuid;

type TestFut<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

async fn join_all<'a, T>(mut futures: Vec<TestFut<'a, T>>) -> Vec<T> {
    let mut outputs: Vec<Option<T>> = (0..futures.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut pending = false;
        for (index, future) in futures.iter_mut().enumerate() {
            if outputs.get(index).is_some_and(Option::is_some) {
                continue;
            }
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => {
                    if let Some(slot) = outputs.get_mut(index) {
                        *slot = Some(value);
                    }
                }
                Poll::Pending => pending = true,
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(outputs.iter_mut().filter_map(Option::take).collect())
        }
    })
    .await
}

fn rotation_op() -> Value {
    json!({
        "op": "replaceKeys",
        "sceneId": "reveal",
        "layerId": "can",
        "property": "rotation",
        "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
    })
}

async fn proposal_parts(
    fx: &Fx,
    label: &str,
) -> Result<(Uuid, Uuid, Uuid, String, String), Box<dyn Error>> {
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx.add_root(prism_id, &can_anchor(), label).await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op()],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let ready = fx
        .create_ready_proposal(prism_id, vec![thread_ref(&root)], json!({}))
        .await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let proposal_id: Uuid = serde_json::from_value(ready.get("id").cloned().ok_or("proposal id")?)?;
    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("candidate digest")?
        .to_owned();
    let body = ready
        .get("candidateBody")
        .and_then(Value::as_str)
        .ok_or("candidate body")?
        .to_owned();
    Ok((prism_id, root.id, proposal_id, digest, body))
}

#[tokio::test]
async fn concurrent_accepts_with_distinct_keys_create_one_version() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (prism_id, root_id, proposal_id, digest, candidate) =
        proposal_parts(&fx, "Concurrent distinct keys").await?;
    let path = format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/accept");
    let body = json!({
        "expectedBaseVersion": 1,
        "candidateDigest": digest,
        "resolveRootIds": [root_id]
    });
    let barrier = Arc::new(Barrier::new(6));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for index in 0..6 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = path.clone();
        let body = body.clone();
        let key = format!("distinct-{index}-{}", Uuid::now_v7());
        futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let results = join_all(futures).await;
    let mut created = Vec::new();
    let mut conflicts = Vec::new();
    for result in results {
        let (status, value) = result?;
        if status == StatusCode::CREATED {
            created.push(value);
        } else if status == StatusCode::CONFLICT {
            conflicts.push(value);
        } else {
            return Err(format!("unexpected accept status {status}: {value}").into());
        }
    }
    assert_eq!(created.len(), 1, "exactly one accept wins: {created:?}");
    assert_eq!(
        conflicts.len(),
        5,
        "the other accepts conflict: {conflicts:?}"
    );
    let winner = created.first().ok_or("missing winner")?;
    assert_eq!(winner.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        winner.get("bodyContent").and_then(Value::as_str),
        Some(candidate.as_str())
    );
    let versions = fx.versions(prism_id).await?;
    assert_eq!(versions.len(), 2, "{versions:?}");
    let (status, proposal) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{proposal}");
    assert_eq!(
        proposal.get("state").and_then(Value::as_str),
        Some("accepted")
    );
    assert_eq!(
        proposal.get("acceptedVersion").and_then(Value::as_i64),
        Some(2)
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_accepts_with_the_same_key_replay_one_version() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (prism_id, root_id, proposal_id, digest, _) =
        proposal_parts(&fx, "Concurrent same key").await?;
    let path = format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/accept");
    let body = json!({
        "expectedBaseVersion": 1,
        "candidateDigest": digest,
        "resolveRootIds": [root_id]
    });
    let key = format!("same-{}", Uuid::now_v7());
    let barrier = Arc::new(Barrier::new(6));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..6 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = path.clone();
        let body = body.clone();
        let key = key.clone();
        futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let results = join_all(futures).await;
    let mut version_ids = std::collections::BTreeSet::new();
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("version").and_then(Value::as_i64),
            Some(2),
            "{value}"
        );
        version_ids.insert(
            value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    assert_eq!(version_ids.len(), 1, "all replays name one version");
    assert_eq!(fx.versions(prism_id).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn accept_races_a_manual_save_to_one_head() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let mut accept_wins = 0;
    let mut save_wins = 0;
    for round in 0..4 {
        let (prism_id, root_id, proposal_id, digest, candidate) =
            proposal_parts(&fx, &format!("Manual save race {round}")).await?;
        fx.grant_access(prism_id, fx.other_user_id(), "edit")
            .await?;
        let accept_path = format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/accept");
        let accept_body = json!({
            "expectedBaseVersion": 1,
            "candidateDigest": digest,
            "resolveRootIds": [root_id]
        });
        let mut manual_scene = scene_multi();
        if let Some(layers) = manual_scene
            .pointer_mut("/scenes/0/layers")
            .and_then(Value::as_array_mut)
        {
            for layer in layers {
                if layer.get("id").and_then(Value::as_str) == Some("headline")
                    && let Some(map) = layer.as_object_mut()
                {
                    map.insert("text".to_owned(), json!("Manual save."));
                }
            }
        }
        let manual_body_text = manual_scene.to_string();
        let manual_body = json!({
            "bodyContent": manual_body_text,
            "expectedBaseVersion": 1
        });
        let barrier = Arc::new(Barrier::new(2));
        let deadline = Arc::clone(&barrier);
        let accept_key = format!("race-accept-{round}-{}", Uuid::now_v7());
        let accept_future = async {
            deadline.wait().await;
            fx.call(
                Method::POST,
                &accept_path,
                Some(&fx.tok_owner),
                Some(accept_body),
                Some(&accept_key),
            )
            .await
        };
        let save_barrier = barrier;
        let save_future = async {
            save_barrier.wait().await;
            fx.call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                Some(&fx.tok_other),
                Some(manual_body),
                None,
            )
            .await
        };
        let race: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> =
            vec![Box::pin(accept_future), Box::pin(save_future)];
        let results = join_all(race).await;
        let mut results = results.into_iter();
        let (accept_status, accept_value) = results.next().ok_or("missing accept result")??;
        let (save_status, save_value) = results.next().ok_or("missing save result")??;
        let versions = fx.versions(prism_id).await?;
        assert_eq!(versions.len(), 2, "exactly one new version: {versions:?}");
        let version_two = versions
            .iter()
            .find(|(version, _)| *version == 2)
            .map(|(_, body)| body.clone())
            .ok_or("missing version 2")?;
        match (accept_status, save_status) {
            (StatusCode::CREATED, StatusCode::CONFLICT) => {
                accept_wins += 1;
                assert_eq!(version_two, candidate);
                assert_eq!(accept_value.get("version").and_then(Value::as_i64), Some(2));
            }
            (StatusCode::CONFLICT, StatusCode::OK) => {
                save_wins += 1;
                assert_eq!(version_two, manual_body_text);
                assert_eq!(save_value.get("version").and_then(Value::as_i64), Some(2));
            }
            other => {
                return Err(format!(
                    "unexpected race outcome {other:?}: accept={accept_value} save={save_value}"
                )
                .into());
            }
        }
    }
    assert_eq!(accept_wins + save_wins, 4);
    Ok(())
}

#[tokio::test]
async fn accept_races_a_reply_without_losing_the_note() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism_id, &can_anchor(), "Race reply root")
        .await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op()],
        vec![(root.id, "addressed", "Kept upright.")],
    ))?;
    let ready = fx
        .create_ready_proposal(prism_id, vec![thread_ref(&root)], json!({}))
        .await?;
    let proposal_id: Uuid = serde_json::from_value(ready.get("id").cloned().ok_or("proposal id")?)?;
    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("digest")?
        .to_owned();
    let accept_path = format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/accept");
    let accept_body = json!({
        "expectedBaseVersion": 1,
        "candidateDigest": digest,
        "resolveRootIds": [root.id]
    });
    let reply_body = json!({
        "version": 1,
        "parentId": root.id,
        "anchorKind": "motion",
        "anchor": root.anchor,
        "body": "Racing reply note"
    });
    let barrier = Arc::new(Barrier::new(2));
    let accept_barrier = Arc::clone(&barrier);
    let accept_key = format!("reply-race-accept-{}", Uuid::now_v7());
    let accept_future = async {
        accept_barrier.wait().await;
        fx.call(
            Method::POST,
            &accept_path,
            Some(&fx.tok_owner),
            Some(accept_body),
            Some(&accept_key),
        )
        .await
    };
    let reply_key = format!("reply-race-{}", Uuid::now_v7());
    let reply_future = async {
        barrier.wait().await;
        fx.call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_owner),
            Some(reply_body),
            Some(&reply_key),
        )
        .await
    };
    let race: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> =
        vec![Box::pin(accept_future), Box::pin(reply_future)];
    let results = join_all(race).await;
    let mut results = results.into_iter();
    let (accept_status, accept_value) = results.next().ok_or("missing accept result")??;
    let (reply_status, reply_value) = results.next().ok_or("missing reply result")??;
    assert_eq!(reply_status, StatusCode::CREATED, "{reply_value}");
    let versions = fx.versions(prism_id).await?;
    match accept_status {
        StatusCode::CREATED => {
            assert_eq!(accept_value.get("version").and_then(Value::as_i64), Some(2));
            assert_eq!(versions.len(), 2);
        }
        StatusCode::CONFLICT => {
            assert_eq!(versions.len(), 1);
        }
        other => {
            return Err(format!("unexpected accept status {other}: {accept_value}").into());
        }
    }
    let comments: agents_server::routes_prisms_billing::dto::PrismCommentsResponse =
        serde_json::from_value(
            fx.call(
                Method::GET,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(&fx.tok_owner),
                None,
                None,
            )
            .await?
            .1,
        )?;
    let reply_count = comments
        .data
        .iter()
        .filter(|comment| comment.parent_id == Some(root.id))
        .count();
    assert_eq!(reply_count, 1, "the racing reply is kept: {comments:?}");
    Ok(())
}
