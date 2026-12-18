//! M04 creation checkpoint: storyboard create from a chat turn, edit/OCC, access, PII masking,
//! Create draft into Motion v1 and concurrent draft idempotence (§3).
mod consistency;

use crate::motion_proposal_support::*;

use std::error::Error;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

use axum::http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tower::ServiceExt;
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

fn storyboard_json(copy: &str) -> Value {
    json!({
        "title": "Sola launch",
        "shots": [
            {
                "id": "reveal",
                "copy": copy,
                "durationFrames": 90,
                "assetRefs": [],
                "notes": "bright opening"
            },
            {
                "id": "second",
                "copy": "Finish on the pack.",
                "durationFrames": 90,
                "assetRefs": [],
                "notes": "end card"
            }
        ],
        "audio": {"choice": "none", "fileId": null, "title": null, "license": null},
        "assumptions": ["prop shot is approved"]
    })
}

fn storyboard_artifact(copy: &str) -> String {
    format!(
        "<rantai-artifact id=\"sola-film\" kind=\"motion\" title=\"Sola launch\">{}</rantai-artifact>",
        storyboard_json(copy)
    )
}

async fn create_storyboard(fx: &Fx, copy: &str) -> Result<(Uuid, Value), Box<dyn Error>> {
    let chat = fx.create_chat("Storyboard chat").await?;
    fx.stub.enqueue(&storyboard_artifact(copy))?;
    let (status, body) = fx
        .post_chat_message_text(
            chat,
            json!({
                "content": "Make a short product launch film.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("event: done"), "turn must finish: {body}");
    let (status, page) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{chat}/motion/storyboards"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let first = page
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .cloned()
        .ok_or("no storyboard saved from the chat turn")?;
    Ok((chat, first))
}

async fn wait_storyboard(
    fx: &Fx,
    chat: Uuid,
    storyboard_id: Uuid,
) -> Result<Value, Box<dyn Error>> {
    let mut last = Value::Null;
    for _ in 0..300 {
        let (status, value) = fx
            .call(
                Method::GET,
                &format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}"),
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
        if state != "building" {
            return Ok(value);
        }
        last = value;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Err(format!("storyboard never settled: {last}").into())
}

async fn motion_prism_count(fx: &Fx) -> Result<i64, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM prisms WHERE tenant_id = $1 AND kind = 'motion'")
            .bind(fx.tenant_a.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    Ok(count)
}

async fn enter_render_child(name: &str) -> Result<bool, Box<dyn Error>> {
    let dir = std::env::temp_dir().join(format!("storyboard-render-{}", Uuid::now_v7()));
    let script = crate::common::fake_motion_renderer(&dir)?;
    let envs = vec![
        ("MOTION_RENDER_BIN", script.to_string_lossy().into_owned()),
        ("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()),
        ("MOTION_RENDER_TIMEOUT_MS", "30000".to_owned()),
    ];
    let child = crate::common::enter_child_with_env(name, "STORYBOARD_RENDER_CHILD", &envs).await?;
    if !child {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Ok(child)
}

#[tokio::test]
async fn storyboard_create_edit_occ_access_and_create_draft_v1() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "storyboard_create_edit_occ_access_and_create_draft_v1";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (chat, created) = create_storyboard(&fx, "Bright by nature.").await?;
    let storyboard_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("storyboard id")?)?;
    assert_eq!(
        created.get("title").and_then(Value::as_str),
        Some("Sola launch")
    );
    assert_eq!(created.get("revision").and_then(Value::as_i64), Some(1));
    assert_eq!(created.get("state").and_then(Value::as_str), Some("draft"));
    assert_eq!(
        created.get("shots").and_then(Value::as_array).map(Vec::len),
        Some(2)
    );
    assert_eq!(
        created
            .get("assumptions")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        motion_prism_count(&fx).await?,
        0,
        "no Prism before Create draft"
    );

    // Access: owner reads; a workspace member (invitee), another tenant and an invite token are denied.
    let path = format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}");
    for token in [&fx.tok_viewer, &fx.tok_other, &fx.tok_outsider] {
        let (status, denied) = fx.call(Method::GET, &path, Some(token), None, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    }
    let invite = fx
        .invite_token(
            fx.create_motion_prism(&scene_multi()).await?,
            "guest@example.com",
        )
        .await?;
    let (status, guest) = fx
        .call(Method::GET, &path, Some(&invite), None, None)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{guest}");
    assert_eq!(error_code(&guest), "unauthenticated");
    let baseline_prisms = motion_prism_count(&fx).await?;

    // Edit changes copy/assets/durations and bumps the revision.
    let mut edited = storyboard_json("Contact ops@example.com for launch.");
    for (shot_index, duration) in [(0usize, 120i64), (1, 90)] {
        if let Some(shot) = edited.pointer_mut(&format!("/shots/{shot_index}"))
            && let Some(map) = shot.as_object_mut()
        {
            map.insert("durationFrames".to_owned(), json!(duration));
        }
    }
    let edit_body = json!({
        "expectedRevision": 1,
        "title": edited.get("title").cloned().unwrap_or(Value::Null),
        "shots": edited.get("shots").cloned().unwrap_or(Value::Null),
        "audio": edited.get("audio").cloned().unwrap_or(Value::Null),
        "assumptions": edited.get("assumptions").cloned().unwrap_or(Value::Null)
    });
    let (status, updated) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(edit_body.clone()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated.get("revision").and_then(Value::as_i64), Some(2));
    assert_eq!(
        updated.pointer("/shots/0/copy").and_then(Value::as_str),
        Some("Contact ops@example.com for launch.")
    );
    // Stale OCC is rejected with the current revision; the positive edit above already saved.
    let (status, stale) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(edit_body),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(error_code(&stale), "prism_conflict");
    assert_eq!(
        stale
            .pointer("/error/details/latestRevision")
            .and_then(Value::as_i64),
        Some(2)
    );
    let (status, after_stale) = fx
        .call(Method::GET, &path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{after_stale}");
    assert_eq!(after_stale.get("revision").and_then(Value::as_i64), Some(2));

    // Create draft builds Motion v1 through the model with masked PII.
    fx.stub.enqueue(&scene_multi().to_string())?;
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!("{path}/draft"),
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 2})),
            Some(&format!("draft-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(
        accepted.get("state").and_then(Value::as_str),
        Some("building")
    );
    assert!(
        accepted
            .get("retryAfterMs")
            .and_then(Value::as_i64)
            .is_some()
    );
    let ready = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    assert_eq!(ready.get("version").and_then(Value::as_i64), Some(1));
    let prism_id: Uuid = serde_json::from_value(ready.get("prismId").cloned().ok_or("prismId")?)?;
    assert_eq!(motion_prism_count(&fx).await?, baseline_prisms + 1);
    let (status, prism) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{prism}");
    let versions = prism
        .get("versions")
        .and_then(Value::as_array)
        .ok_or("versions")?;
    assert_eq!(versions.len(), 1);
    let version = versions.first().ok_or("missing v1")?;
    assert_eq!(
        version.get("bodyContent").and_then(Value::as_str),
        Some(scene_multi().to_string().as_str())
    );
    assert_eq!(
        version.get("model").and_then(Value::as_str),
        Some("stub-model")
    );

    // The captured draft model request carried the storyboard but masked the email.
    fx.stub.wait_captured(2).await?;
    let request = fx.stub.body(1);
    let value: Value = serde_json::from_str(&request)?;
    assert!(value.get("tools").is_none(), "no tools sent: {value}");
    let user = fx.stub.user_content(1);
    assert!(
        user.contains("Sola launch"),
        "storyboard title sent: {user}"
    );
    assert!(
        !user.contains("ops@example.com"),
        "raw email must be masked: {user}"
    );
    assert!(
        user.contains("EMAIL"),
        "PII placeholder expected in model input: {user}"
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_create_draft_calls_create_one_v1() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "concurrent_create_draft_calls_create_one_v1";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (chat, created) = create_storyboard(&fx, "Bright by nature.").await?;
    let storyboard_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("storyboard id")?)?;
    fx.stub.enqueue_delayed(&scene_multi().to_string(), 180)?;
    let path = format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}/draft");
    let barrier = Arc::new(Barrier::new(6));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..6 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = path.clone();
        let key = format!("concurrent-draft-{}", Uuid::now_v7());
        futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(json!({"expectedRevision": 1})),
                    Some(&key),
                )
                .await
        }));
    }
    let results = join_all(futures).await;
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    }
    let ready = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    assert_eq!(ready.get("version").and_then(Value::as_i64), Some(1));
    assert!(ready.get("prismId").and_then(Value::as_str).is_some());
    // One chat answer call plus one draft call; no competing claim called the model again.
    fx.stub.wait_captured(2).await?;
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert_eq!(fx.stub.bodies().len(), 2, "one draft model call");
    assert_eq!(
        motion_prism_count(&fx).await?,
        1,
        "exactly one Motion Prism"
    );
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let versions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM prism_versions v \
         JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
         WHERE v.tenant_id = $1 AND p.kind = 'motion'",
    )
    .bind(fx.tenant_a.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(versions, 1, "exactly one v1");

    // A repeat after ready returns the same Prism without another model call.
    let (status, replay) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 1})),
            Some(&format!("draft-replay-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(replay.get("state").and_then(Value::as_str), Some("ready"));
    assert_eq!(
        replay.get("prismId").and_then(Value::as_str),
        ready.get("prismId").and_then(Value::as_str)
    );
    assert_eq!(fx.stub.bodies().len(), 2);
    Ok(())
}

fn scene_with_asset(hash: &str, bytes: usize) -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack",
            "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": hash,
            "mime": "image/png", "bytes": bytes, "width": 2, "height": 2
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

fn rotation_op() -> Value {
    json!({
        "op": "replaceKeys", "sceneId": "reveal", "layerId": "photo",
        "property": "rotation", "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
    })
}

async fn fetch_media(
    fx: &Fx,
    uri: &str,
    token: &str,
) -> Result<(StatusCode, axum::http::HeaderMap, Vec<u8>), Box<dyn Error>> {
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let request = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())?;
    let response = fx.app.clone().oneshot(request).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await?.to_bytes().to_vec();
    Ok((status, headers, bytes))
}

#[tokio::test]
async fn proposal_candidate_stills_enforce_auth_cache_and_membership() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=")?;
    let sha = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(&png);
        let mut out = String::with_capacity(64);
        for byte in digest {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
        }
        out
    };
    fx.seed_attachment_bytes(
        Uuid::parse_str("00000000-0000-4000-8000-000000000001")?,
        "source.png",
        "image/png",
        &png,
    )
    .await?;
    let prism_id = fx
        .create_motion_prism(&scene_with_asset(&format!("sha256:{sha}"), png.len()))
        .await?;
    let anchor = layer_anchor(
        "reveal",
        "photo",
        10,
        11,
        10,
        [400.0 / 1920.0, 300.0 / 1080.0],
        0,
    );
    let root = fx.add_root(prism_id, &anchor, "Keep it still.").await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op()],
        vec![(root.id, "addressed", "Kept it still.")],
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
        .ok_or("digest")?
        .to_owned();
    let still_sha = format!("{:064x}", 0x55u64);
    let still_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let tenant_text = fx.tenant_a.as_uuid().to_string();
    let storage_root = std::env::temp_dir().join("rantai-agents-blobs");
    let key = agents_prism::motion_still_object_key(&tenant_text, &still_sha);
    let path = storage_root.join(&key);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &still_bytes)?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_proposal_artifacts \
           (tenant_id, prism_id, proposal_id, state, source_sha256, engine_fingerprint) \
         VALUES ($1, $2, $3, 'ready', $4, $5) \
         ON CONFLICT (tenant_id, prism_id, proposal_id) DO UPDATE SET \
           state = 'ready', source_sha256 = EXCLUDED.source_sha256, \
           engine_fingerprint = EXCLUDED.engine_fingerprint, error_code = NULL, \
           claimed_at = NULL, updated_at = now()",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(&digest)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_motion_proposal_stills \
           (tenant_id, prism_id, proposal_id, asset_id, source_sha256, sha256, width, height, \
            byte_size) \
         VALUES ($1, $2, $3, 'pack', 'sha256:source', $4, 2, 2, $5) \
         ON CONFLICT (tenant_id, prism_id, proposal_id, asset_id) DO UPDATE SET \
           sha256 = EXCLUDED.sha256, byte_size = EXCLUDED.byte_size, updated_at = now()",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(&still_sha)
    .bind(i64::try_from(still_bytes.len()).unwrap_or(0))
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    fx.grant_access(prism_id, fx.viewer.as_uuid(), "view")
        .await?;

    let route = format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/stills/pack");
    let (status, headers, bytes) = fetch_media(&fx, &route, &fx.tok_owner).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, still_bytes);
    assert_eq!(
        headers
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        headers
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("private, max-age=604800")
    );

    // Same auth as proposal read: view-only is forbidden, another tenant hidden, not an asset 404.
    for (uri, token, expected) in [
        (
            format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/stills/pack"),
            fx.tok_viewer.as_str(),
            StatusCode::FORBIDDEN,
        ),
        (
            route.clone(),
            fx.tok_outsider.as_str(),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/stills/unknown"),
            fx.tok_owner.as_str(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, _, _) = fetch_media(&fx, &uri, token).await?;
        assert_eq!(status, expected, "{uri}");
    }
    let (status, value) = fx
        .call(Method::GET, &route, Some(&fx.tok_viewer), None, None)
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "permission_denied");

    // Discarding clears the candidate, so the still is no longer in it.
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = fetch_media(&fx, &route, &fx.tok_owner).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn motion_prism_conflicts_include_latest_version_details() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism_id, &can_anchor(), "Keep the can upright.")
        .await?;

    // Proposal create with a stale expected base.
    let (status, stale_create) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/motion/proposals"),
            Some(&fx.tok_owner),
            Some(json!({"expectedBaseVersion": 2, "threads": [thread_ref(&root)]})),
            Some(&format!("stale-create-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_create}");
    assert_eq!(error_code(&stale_create), "prism_conflict");
    assert_eq!(
        stale_create
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(1)
    );

    // Proposal accept with a stale expected base, then the positive accept control.
    fx.stub.enqueue(&motion_reply(
        vec![json!({
            "op": "replaceKeys", "sceneId": "reveal", "layerId": "can",
            "property": "rotation", "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
        })],
        vec![(root.id, "addressed", "Kept the can upright.")],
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
        .ok_or("digest")?
        .to_owned();
    let accept_path = format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}/accept");
    let (status, stale_accept) = fx
        .call(
            Method::POST,
            &accept_path,
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 2,
                "candidateDigest": digest,
                "resolveRootIds": []
            })),
            Some(&format!("stale-accept-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_accept}");
    assert_eq!(error_code(&stale_accept), "prism_conflict");
    assert_eq!(
        stale_accept
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(1)
    );
    let (status, accepted) = fx
        .call(
            Method::POST,
            &accept_path,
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

    // Direct override stale version guard names the current head.
    let operation = json!({
        "op": "replaceKeys", "sceneId": "reveal", "layerId": "can",
        "property": "rotation", "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
    });
    let (status, stale_override) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "operations": [operation]
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_override}");
    assert_eq!(error_code(&stale_override), "prism_conflict");
    assert_eq!(
        stale_override
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(2)
    );
    Ok(())
}

#[tokio::test]
async fn stale_storyboard_build_claim_is_recovered_by_the_worker_sweep()
-> Result<(), Box<dyn Error>> {
    const NAME: &str = "stale_storyboard_build_claim_is_recovered_by_the_worker_sweep";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (chat, created) = create_storyboard(&fx, "Bright by nature.").await?;
    let storyboard_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("storyboard id")?)?;
    let old = chrono::Utc::now() - chrono::Duration::minutes(10);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_storyboards \
         SET state = 'building', attempts = 1, claimed_at = $3, updated_at = $3, \
             created_prism_id = NULL, created_version = NULL, error_code = NULL, \
             diagnostics_json = '[]'::jsonb \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(storyboard_id)
    .bind(old)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let maint_url = std::env::var("MAINTENANCE_DATABASE_URL")?;
    let maint = agents_db::DbPool::connect(&maint_url, 2).await?;
    fx.stub.enqueue(&scene_multi().to_string())?;
    let config = fx.stub.llm_config();
    let report =
        agents_worker::motion::sweep_motion_storyboards_tenant(&maint, &config, fx.tenant_a, 50)
            .await?;
    assert_eq!(report.recovered, 1, "{report:?}");
    let ready = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    assert_eq!(ready.get("version").and_then(Value::as_i64), Some(1));
    assert_eq!(motion_prism_count(&fx).await?, 1);
    Ok(())
}

async fn seed_building_storyboard(
    pool: &agents_db::DbPool,
    tenant: agents_kernel::TenantId,
    user: agents_kernel::UserId,
    claimed_at: chrono::DateTime<chrono::Utc>,
) -> Result<Uuid, Box<dyn Error>> {
    let chat_id = Uuid::now_v7();
    let message_id = Uuid::now_v7();
    let storyboard_id = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO chat_sessions (id, tenant_id, user_id, title) \
         VALUES ($1, $2, $3, 'Due sweep')",
    )
    .bind(chat_id)
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
         VALUES ($1, $2, $3, 1, 'user', '{}'::jsonb)",
    )
    .bind(message_id)
    .bind(tenant.as_uuid())
    .bind(chat_id)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_motion_storyboards \
           (id, tenant_id, chat_id, message_id, ordinal, owner_user_id, title, shots_json, \
            audio_json, state, attempts, claimed_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 0, $5, 'Due sweep', '[]'::jsonb, '{}'::jsonb, \
                 'building', 1, $6, now(), $6)",
    )
    .bind(storyboard_id)
    .bind(tenant.as_uuid())
    .bind(chat_id)
    .bind(message_id)
    .bind(user.as_uuid())
    .bind(claimed_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(storyboard_id)
}

#[tokio::test]
async fn storyboard_sweep_due_tenants_only_returns_tenants_with_due_work()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let migrator = agents_db::DbPool::connect(&std::env::var("MIGRATOR_DATABASE_URL")?, 2).await?;
    let maint = agents_db::DbPool::connect(&std::env::var("MAINTENANCE_DATABASE_URL")?, 2).await?;
    let old = chrono::Utc::now() - chrono::Duration::minutes(10);
    let now = chrono::Utc::now();
    let _due = seed_building_storyboard(&fx.pool, fx.tenant_a, fx.owner, old).await?;

    let live_tenant = agents_kernel::TenantId::new();
    let live_user = agents_kernel::UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Storyboard live')")
        .bind(live_tenant.as_uuid())
        .bind(format!(
            "storyboard-live-{}",
            live_tenant.as_uuid().simple()
        ))
        .execute(migrator.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Storyboard live')")
        .bind(live_user.as_uuid())
        .bind(format!(
            "storyboard-live-{}@example.test",
            live_user.as_uuid().simple()
        ))
        .execute(migrator.raw_pool())
        .await?;
    let _live = seed_building_storyboard(&fx.pool, live_tenant, live_user, now).await?;

    let idle = agents_kernel::TenantId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Storyboard idle')")
        .bind(idle.as_uuid())
        .bind(format!("storyboard-idle-{}", idle.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;

    let tenants = agents_worker::motion::storyboard_tenants(&maint).await?;
    assert!(
        tenants.contains(&fx.tenant_a),
        "due tenant missing: {tenants:?}"
    );
    assert!(
        !tenants.contains(&live_tenant),
        "live lease tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&idle),
        "idle tenant was returned: {tenants:?}"
    );
    Ok(())
}

async fn seed_storyboard_with_shot_asset(
    fx: &Fx,
    file_id: Option<Uuid>,
    design_snapshot: Option<Value>,
) -> Result<Uuid, Box<dyn Error>> {
    let chat_id = fx.create_chat("Seeded storyboard chat").await?;
    let message_id = Uuid::now_v7();
    let storyboard_id = Uuid::now_v7();
    let old = chrono::Utc::now() - chrono::Duration::minutes(10);
    let asset_refs = file_id.into_iter().map(|id| json!(id)).collect::<Vec<_>>();
    let shots = json!([
        {
            "id": "reveal",
            "copy": "Bright by nature.",
            "durationFrames": 90,
            "assetRefs": asset_refs,
            "notes": "opening"
        },
        {
            "id": "second",
            "copy": "Finish on the pack.",
            "durationFrames": 90,
            "assetRefs": [],
            "notes": "end"
        }
    ]);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
         VALUES ($1, $2, $3, 1, 'user', '{}'::jsonb)",
    )
    .bind(message_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(chat_id)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_motion_storyboards \
           (id, tenant_id, chat_id, message_id, ordinal, owner_user_id, title, shots_json, \
            audio_json, assumptions_json, design_snapshot_json, model, state, attempts, \
            claimed_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 0, $5, 'Seeded draft', $6, $7, '[]'::jsonb, $8, \
                 'stub-model', 'building', 1, $9, now(), $9)",
    )
    .bind(storyboard_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(chat_id)
    .bind(message_id)
    .bind(fx.owner.as_uuid())
    .bind(&shots)
    .bind(json!({"choice": "none", "fileId": null, "title": null, "license": null}))
    .bind(&design_snapshot)
    .bind(old)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(storyboard_id)
}

#[tokio::test]
async fn storyboard_revoked_file_before_dispatch_sends_no_request_and_no_version()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let file_id = Uuid::now_v7();
    let png = b"\x89PNG\r\n\x1a\nfake";
    fx.seed_attachment_bytes(file_id, "source.png", "image/png", png)
        .await?;
    let storyboard_id = seed_storyboard_with_shot_asset(&fx, Some(file_id), None).await?;
    // Revoke by expiring the attachment after storyboard creation.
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
    fx.stub.enqueue(&scene_multi().to_string())?;
    let config = fx.stub.llm_config();
    let report =
        agents_worker::motion::sweep_motion_storyboards_tenant(&fx.pool, &config, fx.tenant_a, 50)
            .await?;
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "model was called after file revocation"
    );
    assert_eq!(motion_prism_count(&fx).await?, 0);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let (state, error): (String, Option<String>) = sqlx::query_as(
        "SELECT state, error_code FROM prism_motion_storyboards \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(storyboard_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(state, "failed");
    assert_eq!(error.as_deref(), Some("not_found"));
    Ok(())
}

#[tokio::test]
async fn storyboard_dispatch_masks_filename_and_projects_design_tokens()
-> Result<(), Box<dyn Error>> {
    const NAME: &str = "storyboard_dispatch_masks_filename_and_projects_design_tokens";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let file_id = Uuid::now_v7();
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=")?;
    fx.seed_attachment_bytes(file_id, "client-secret@example.com.png", "image/png", &png)
        .await?;
    let snapshot = json!({
        "id": "SECRET_STORYBOARD_ID",
        "name": "Story Brand",
        "rulesMarkdown": "SECRET_STORYBOARD_RULE",
        "hidden": "SECRET_STORYBOARD_FIELD",
        "tokensJson": {
            "color": {"primary": "#654321", "secretKey": "SECRET_STORYBOARD_COLOR"},
            "typography": {"bodyFont": "Brand Sans"}
        }
    });
    let _storyboard_id =
        seed_storyboard_with_shot_asset(&fx, Some(file_id), Some(snapshot)).await?;
    fx.stub.enqueue(&scene_multi().to_string())?;
    let config = fx.stub.llm_config();
    let report =
        agents_worker::motion::sweep_motion_storyboards_tenant(&fx.pool, &config, fx.tenant_a, 50)
            .await?;
    assert_eq!(report.recovered, 1, "{report:?}");
    assert_eq!(motion_prism_count(&fx).await?, 1);
    assert_eq!(fx.stub.bodies().len(), 1, "one draft model call");
    let body = fx.stub.body(0);
    assert!(body.contains("Story Brand"), "design name missing: {body}");
    assert!(body.contains("#654321"), "design color missing: {body}");
    assert!(
        body.contains("[EMAIL_"),
        "filename email was not masked: {body}"
    );
    for secret in [
        "client-secret@example.com",
        "SECRET_STORYBOARD_ID",
        "SECRET_STORYBOARD_RULE",
        "SECRET_STORYBOARD_FIELD",
        "SECRET_STORYBOARD_COLOR",
    ] {
        assert!(
            !body.contains(secret),
            "storyboard request leaked {secret}: {body}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn storyboard_unavailable_renderer_creates_no_version() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let _storyboard_id = seed_storyboard_with_shot_asset(&fx, None, None).await?;
    fx.stub.enqueue(&scene_multi().to_string())?;
    let config = fx.stub.llm_config();
    let report =
        agents_worker::motion::sweep_motion_storyboards_tenant(&fx.pool, &config, fx.tenant_a, 50)
            .await?;
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(report.recovered, 0, "{report:?}");
    assert_eq!(
        fx.stub.bodies().len(),
        1,
        "model runs before visual verification"
    );
    assert_eq!(
        motion_prism_count(&fx).await?,
        0,
        "an unverified draft created a Prism version"
    );
    Ok(())
}

#[tokio::test]
async fn storyboard_asset_refs_require_actor_rights_before_metadata_or_model()
-> Result<(), Box<dyn Error>> {
    const NAME: &str = "storyboard_asset_refs_require_actor_rights_before_metadata_or_model";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let other_attachment = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO chat_attachments \
               (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                object_key, extracted_text, page_count, visual_page_keys, is_incognito) \
             VALUES ($1, $2, $3, 'other-secret.png', 'image/png', 'image', 20480, $4, \
                     'seed/other.png', '', 1, '[]', false)",
        )
        .bind(other_attachment)
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.other.as_uuid())
        .bind("c".repeat(64))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let owner_attachment = Uuid::parse_str("00000000-0000-4000-8000-000000000001")?;
    fx.seed_attachment(
        owner_attachment,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    )
    .await?;

    let (chat, created) = create_storyboard(&fx, "Bright by nature.").await?;
    let storyboard_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("storyboard id")?)?;
    let path = format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}");
    let body_for = |asset: Uuid, revision: i32| {
        let mut shots = created
            .get("shots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(first) = shots.first_mut().and_then(Value::as_object_mut) {
            first.insert("assetRefs".to_owned(), json!([asset]));
        }
        json!({
            "expectedRevision": revision,
            "title": created.get("title").cloned().unwrap_or_else(|| json!("Sola launch")),
            "shots": shots,
            "audio": created.get("audio").cloned().unwrap_or(Value::Null),
            "assumptions": created.get("assumptions").cloned().unwrap_or(json!([])),
        })
    };

    // Another member's attachment is refused with a field error and no update.
    let (status, refused) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body_for(other_attachment, 1)),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(error_code(&refused), "invalid_request");
    assert_eq!(
        refused
            .pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/shots/0/assetRefs/0")
    );
    let (status, unchanged) = fx
        .call(Method::GET, &path, Some(&fx.tok_owner), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged.get("revision").and_then(Value::as_i64), Some(1));

    // Positive control: the owner's own attachment is accepted.
    let (status, updated) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(body_for(owner_attachment, 1)),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated.get("revision").and_then(Value::as_i64), Some(2));

    // A later ownership/lifecycle change is revalidated before generation reads metadata or
    // calls the model.
    let captured_before = fx.stub.bodies().len();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query("UPDATE chat_attachments SET user_id = $3 WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant_a.as_uuid())
            .bind(owner_attachment)
            .bind(fx.other.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!("{path}/draft"),
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 2})),
            Some(&format!("draft-denied-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let failed = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        failed.get("state").and_then(Value::as_str),
        Some("failed"),
        "{failed}"
    );
    assert_eq!(
        failed.get("errorCode").and_then(Value::as_str),
        Some("not_found"),
        "{failed}"
    );
    assert_eq!(
        fx.stub.bodies().len(),
        captured_before,
        "no model call may carry unauthorized file metadata"
    );
    assert_eq!(motion_prism_count(&fx).await?, 0);

    // Restore ownership and clear the failed draft; the same storyboard now builds v1.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query("UPDATE chat_attachments SET user_id = $3 WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant_a.as_uuid())
            .bind(owner_attachment)
            .bind(fx.owner.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let retry_body = {
        let mut shots = updated
            .get("shots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(first) = shots.first_mut().and_then(Value::as_object_mut) {
            first.insert("assetRefs".to_owned(), json!([owner_attachment]));
        }
        json!({
            "expectedRevision": 2,
            "title": updated.get("title").cloned().unwrap_or_else(|| json!("Sola launch")),
            "shots": shots,
            "audio": updated.get("audio").cloned().unwrap_or(Value::Null),
            "assumptions": updated.get("assumptions").cloned().unwrap_or(json!([])),
        })
    };
    let (status, retried) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(retry_body),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{retried}");
    fx.stub.enqueue(&scene_multi().to_string())?;
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!("{path}/draft"),
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 3})),
            Some(&format!("draft-ok-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let ready = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    assert_eq!(motion_prism_count(&fx).await?, 1);
    Ok(())
}

#[tokio::test]
async fn storyboard_draft_requires_idempotency_key_before_claiming() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "storyboard_draft_requires_idempotency_key_before_claiming";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (chat, created) = create_storyboard(&fx, "Bright by nature.").await?;
    let storyboard_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("storyboard id")?)?;
    let path = format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}/draft");
    let (status, missing) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    assert_eq!(error_code(&missing), "idempotency_key_required");
    assert_eq!(motion_prism_count(&fx).await?, 0);
    let (status, still) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{still}");
    assert_eq!(still.get("state").and_then(Value::as_str), Some("draft"));

    // Positive control: the same draft with a key builds v1.
    fx.stub.enqueue(&scene_multi().to_string())?;
    let key = format!("draft-{}", Uuid::now_v7());
    let (status, accepted) = fx
        .call(
            Method::POST,
            &path,
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 1})),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let ready = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    assert_eq!(motion_prism_count(&fx).await?, 1);
    Ok(())
}

#[tokio::test]
async fn storyboard_draft_idempotency_conflict_and_typed_json_limits() -> Result<(), Box<dyn Error>>
{
    const NAME: &str = "storyboard_draft_idempotency_conflict_and_typed_json_limits";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (chat, created) = create_storyboard(&fx, "Bright by nature.").await?;
    let storyboard_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("storyboard id")?)?;
    let path = format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}");
    let draft_path = format!("{path}/draft");
    fx.stub.enqueue(&scene_multi().to_string())?;
    let key = format!("draft-{}", Uuid::now_v7());
    let (status, first) = fx
        .call(
            Method::POST,
            &draft_path,
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 1})),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let ready = wait_storyboard(&fx, chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let bodies_after_build = fx.stub.bodies().len();
    // Identical replay returns the stored accepted response without another model call.
    let (status, replay) = fx
        .call(
            Method::POST,
            &draft_path,
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 1})),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(replay.get("id"), first.get("id"));
    assert_eq!(fx.stub.bodies().len(), bodies_after_build);

    // Same key with a changed canonical payload is an idempotency conflict.
    let (status, conflict) = fx
        .call(
            Method::POST,
            &draft_path,
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 2})),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict");

    // Malformed JSON is 400 invalid_request; an oversized body is 413 payload_too_large; a
    // stale draft revision is 409 prism_conflict with the latest revision.
    let malformed = axum::http::Request::builder()
        .method(Method::PUT)
        .uri(&path)
        .header(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", fx.tok_owner),
        )
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from("{nope"))?;
    let response = fx.app.clone().oneshot(malformed).await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = response.into_body().collect().await?.to_bytes();
    let value: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(error_code(&value), "invalid_request");

    let mut oversized = created.clone();
    if let Some(map) = oversized.as_object_mut() {
        map.insert("expectedRevision".to_owned(), json!(1));
        map.insert("title".to_owned(), json!("x".repeat(1_100_000)));
        map.remove("id");
        map.remove("chatId");
        map.remove("messageId");
        map.remove("ordinal");
        map.remove("revision");
        map.remove("state");
        map.remove("designSystemId");
        map.remove("prismId");
        map.remove("version");
        map.remove("errorCode");
        map.remove("diagnostics");
        map.remove("retryAfterMs");
        map.remove("createdAt");
        map.remove("updatedAt");
    }
    let (status, value) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(oversized),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(error_code(&value), "payload_too_large");

    let (status, stale) = fx
        .call(
            Method::POST,
            &format!("{path}/draft"),
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision": 99})),
            Some(&format!("stale-draft-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(error_code(&stale), "prism_conflict");
    assert_eq!(
        stale
            .pointer("/error/details/latestRevision")
            .and_then(Value::as_i64),
        Some(1)
    );
    Ok(())
}
