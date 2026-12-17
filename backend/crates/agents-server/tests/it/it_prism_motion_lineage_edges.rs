//! N06: placement mapping proves shot, layer, ancestors, crop/media and visibility on every
//! intermediate saved version and lineage edge, even when no mapping row was written there.

use std::error::Error;

use crate::motion_proposal_support::*;

use agents_motion::{Film, Fonts};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

fn scene_hidden_can() -> Value {
    let mut scene = scene_multi();
    if let Some(can) = scene
        .pointer_mut("/scenes/0/layers/1")
        .and_then(Value::as_object_mut)
    {
        can.insert(
            "keys".to_owned(),
            json!({"opacity": [{"frame": 0, "value": 0, "ease": "hold"}]}),
        );
    }
    scene
}

fn scene_without_can() -> Value {
    let mut scene = scene_multi();
    if let Some(layers) = scene
        .pointer_mut("/scenes/0/layers")
        .and_then(Value::as_array_mut)
    {
        layers.retain(|layer| layer.get("id").and_then(Value::as_str) != Some("can"));
    }
    scene
}

fn scene_moved_can(box_rect: [f64; 4]) -> Value {
    let mut scene = scene_multi();
    if let Some(can) = scene
        .pointer_mut("/scenes/0/layers/1")
        .and_then(Value::as_object_mut)
    {
        can.insert("box".to_owned(), json!(box_rect));
    }
    scene
}

fn scene_v2_retimed() -> Value {
    let mut scene = scene_multi();
    if let Some(reveal) = scene
        .pointer_mut("/scenes/0")
        .and_then(Value::as_object_mut)
    {
        reveal.insert("durationFrames".to_owned(), json!(120));
    }
    if let Some(second) = scene
        .pointer_mut("/scenes/1")
        .and_then(Value::as_object_mut)
    {
        second.insert("startFrame".to_owned(), json!(120));
    }
    if let Some(map) = scene.as_object_mut() {
        map.insert("durationFrames".to_owned(), json!(210));
    }
    scene
}

fn scene_parent(parent: &str) -> Value {
    json!({
        "schema": 2, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [
                {
                    "id": "card", "type": "group", "name": "Card", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [500, 200, 800, 600]
                },
                {
                    "id": "other", "type": "group", "name": "Other", "z": 2,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [500, 200, 800, 600]
                },
                {
                    "id": "child", "type": "shape", "name": "Child", "z": 3,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [600, 300, 200, 200],
                    "parent": parent, "shape": "rect", "fill": "#ff8a00"
                },
                {
                    "id": "steady", "type": "shape", "name": "Steady", "z": 4,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [100, 100, 100, 100],
                    "shape": "rect", "fill": "#00aa00"
                }
            ]
        }]
    })
}

fn anchored_layer(scene: &Value, layer_id: &str, frame: i64) -> Result<Value, Box<dyn Error>> {
    let parsed = agents_prism::validate_scene(
        scene.to_string().as_bytes(),
        agents_prism::ValidateOptions { max_schema: 2 },
    )?;
    let fonts = Fonts::packaged();
    let film = Film::prepare(parsed, &fonts)?;
    let frame_u32 = u32::try_from(frame)?;
    let local = [0.5, 0.5];
    let stage = film
        .project(frame_u32, layer_id, local)
        .ok_or("layer projection missing")?;
    let Some(x) = stage.first().copied() else {
        return Err("stage x missing".into());
    };
    let Some(y) = stage.get(1).copied() else {
        return Err("stage y missing".into());
    };
    Ok(json!({
        "schema": 1,
        "sceneId": "reveal",
        "startFrame": frame,
        "endFrameExclusive": frame + 1,
        "referenceFrame": frame,
        "sceneOffsetFrames": frame,
        "fps": 30,
        "target": {
            "type": "layer",
            "layerId": layer_id,
            "local": local,
            "stage": [x, y]
        }
    }))
}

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

async fn placement(
    fx: &Fx,
    prism_id: Uuid,
    root_id: Uuid,
    version: i32,
) -> Result<Option<(String, i32, Value, Value)>, Box<dyn Error>> {
    let (status, value) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let root = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("id") == Some(&json!(root_id)))
        })
        .ok_or("root missing from comments response")?;
    let Some(found) = root
        .get("placements")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("version") == Some(&json!(version)))
        })
    else {
        return Ok(None);
    };
    let state = found
        .get("mappingState")
        .and_then(Value::as_str)
        .ok_or("missing mappingState")?
        .to_owned();
    let revision = found
        .get("placementRevision")
        .and_then(Value::as_i64)
        .ok_or("missing placementRevision")?;
    let revision = i32::try_from(revision).map_err(|_| "placementRevision out of range")?;
    let anchor = found.get("anchor").cloned().unwrap_or(Value::Null);
    let provenance = found.get("provenance").cloned().unwrap_or(Value::Null);
    Ok(Some((state, revision, anchor, provenance)))
}

fn stage_x(anchor: &Value) -> Option<f64> {
    anchor.pointer("/target/stage/0").and_then(Value::as_f64)
}

#[tokio::test]
async fn continuous_moved_layer_maps_through_skipped_intermediate_version()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism, &scene_moved_can([1400.0, 200.0, 400.0, 600.0])).await?;
    // Root created on v1 after v2 was saved: no v2 placement row exists.
    let anchor = can_anchor();
    let root = fx.add_root(prism, &anchor, "Moved layer control.").await?;
    save_raw_version(&fx, prism, &scene_moved_can([1500.0, 200.0, 400.0, 600.0])).await?;
    assert!(placement(&fx, prism, root.id, 2).await?.is_none());
    let mapped = placement(&fx, prism, root.id, 3)
        .await?
        .ok_or("v3 placement missing")?;
    assert_eq!(mapped.0, "mapped", "{:?}", mapped);
    assert_eq!(mapped.2.get("startFrame").and_then(Value::as_i64), Some(72));
    assert_eq!(
        mapped.2.pointer("/target/local"),
        Some(&json!([0.5, 0.5])),
        "{:?}",
        mapped.2
    );
    let x = stage_x(&mapped.2).ok_or("stage x")?;
    assert!((x - 1700.0 / 1920.0).abs() < 1e-9, "stage x {x}");
    Ok(())
}

#[tokio::test]
async fn declared_hold_preserves_offset_across_skipped_intermediate_version()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let (status, saved) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/versions"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "approvedOperations": ["setShotDuration"],
                "operations": [{
                    "op": "setShotDuration", "sceneId": "reveal", "durationFrames": 120
                }]
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let anchor = can_anchor();
    let root = fx
        .add_root(prism, &anchor, "Declared hold control.")
        .await?;
    save_raw_version(&fx, prism, &scene_v2_retimed()).await?;
    assert!(placement(&fx, prism, root.id, 2).await?.is_none());
    let mapped = placement(&fx, prism, root.id, 3)
        .await?
        .ok_or("v3 placement missing")?;
    assert!(
        matches!(mapped.0.as_str(), "exact" | "mapped"),
        "declared hold should map: {:?}",
        mapped
    );
    assert_eq!(
        mapped.2.get("startFrame").and_then(Value::as_i64),
        Some(72),
        "offset preserved, never scaled: {:?}",
        mapped.2
    );
    assert_eq!(
        mapped.2.get("sceneOffsetFrames").and_then(Value::as_i64),
        Some(72)
    );
    let stage = stage_x(&mapped.2).ok_or("stage x")?;
    assert!((stage - 1500.0 / 1920.0).abs() < 1e-9, "stage x {stage}");
    Ok(())
}

#[tokio::test]
async fn intermediate_hidden_layer_requires_review_while_surviving_sibling_maps()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism, &scene_hidden_can()).await?;
    let can = fx
        .add_root(prism, &can_anchor(), "Can hidden in v2.")
        .await?;
    let headline = fx
        .add_root(prism, &headline_anchor(), "Headline stays visible.")
        .await?;
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let hidden = placement(&fx, prism, can.id, 3)
        .await?
        .ok_or("can v3 placement missing")?;
    assert_eq!(hidden.0, "needs_review", "{:?}", hidden);
    assert_eq!(hidden.2, can.anchor);
    let control = placement(&fx, prism, headline.id, 3)
        .await?
        .ok_or("headline v3 placement missing")?;
    assert_eq!(control.0, "exact", "{:?}", control);
    assert_eq!(control.2, headline.anchor);
    Ok(())
}

#[tokio::test]
async fn intermediate_deleted_and_reused_layer_id_requires_review_persistently()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // No v2 mapping row: a layer absent in intermediate v2 and back in v3 must still review.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    save_raw_version(&fx, prism, &scene_without_can()).await?;
    let can = fx
        .add_root(prism, &can_anchor(), "Can deleted in v2.")
        .await?;
    let headline = fx
        .add_root(prism, &headline_anchor(), "Headline survives deletion.")
        .await?;
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let reused = placement(&fx, prism, can.id, 3)
        .await?
        .ok_or("can v3 placement missing")?;
    assert_eq!(reused.0, "needs_review", "{:?}", reused);
    assert_eq!(reused.2, can.anchor);
    let control = placement(&fx, prism, headline.id, 3)
        .await?
        .ok_or("headline v3 placement missing")?;
    assert_eq!(control.0, "exact", "{:?}", control);

    // Preexisting needs_review on v2 is retained on v3 even when the layer returns.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let can = fx
        .add_root(prism, &can_anchor(), "Can deleted in v2 with row.")
        .await?;
    save_raw_version(&fx, prism, &scene_without_can()).await?;
    let v2 = placement(&fx, prism, can.id, 2)
        .await?
        .ok_or("can v2 placement missing")?;
    assert_eq!(v2.0, "needs_review", "{:?}", v2);
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let v3 = placement(&fx, prism, can.id, 3)
        .await?
        .ok_or("can v3 placement missing")?;
    assert_eq!(v3.0, "needs_review", "{:?}", v3);
    assert_eq!(v3.2, can.anchor);
    Ok(())
}

#[tokio::test]
async fn preexisting_needs_review_persists_and_manual_repin_carries_forward()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let can = fx
        .add_root(prism, &can_anchor(), "Undeclared retime review.")
        .await?;
    // v2 retimes the reveal shot without an accepted declaration: review is required.
    save_raw_version(&fx, prism, &scene_v2_retimed()).await?;
    let v2 = placement(&fx, prism, can.id, 2)
        .await?
        .ok_or("can v2 placement missing")?;
    assert_eq!(v2.0, "needs_review", "{:?}", v2);
    assert_eq!(
        v2.3.get("reason").and_then(Value::as_str),
        Some("retime_undeclared"),
        "{:?}",
        v2.3
    );
    // v3 is an unchanged cut of v2: mapping from v2 alone would succeed, so review must persist.
    save_raw_version(&fx, prism, &scene_v2_retimed()).await?;
    let v3 = placement(&fx, prism, can.id, 3)
        .await?
        .ok_or("can v3 placement missing")?;
    assert_eq!(v3.0, "needs_review", "{:?}", v3);
    assert_eq!(v3.2, can.anchor);

    // Explicit re-pin resolves the review on v3 and the succeeding transition carries it.
    let path = format!("/v1/prisms/{prism}/comments/{}/placements/3", can.id);
    let (status, pinned) = fx
        .call(
            Method::PUT,
            &path,
            Some(&fx.tok_owner),
            Some(json!({
                "anchor": can.anchor,
                "expectedPlacementRevision": v3.1
            })),
            Some(&format!("repin-edge-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(
        pinned.get("mappingState").and_then(Value::as_str),
        Some("manually_pinned")
    );
    let pinned_revision = pinned
        .get("placementRevision")
        .and_then(Value::as_i64)
        .ok_or("pinned revision")?;
    assert_eq!(pinned_revision, i64::from(v3.1) + 1);
    let mut v4_scene = scene_v2_retimed();
    if let Some(can_layer) = v4_scene
        .pointer_mut("/scenes/0/layers/1")
        .and_then(Value::as_object_mut)
    {
        can_layer.insert("box".to_owned(), json!([1500.0, 200.0, 400.0, 600.0]));
    }
    save_raw_version(&fx, prism, &v4_scene).await?;
    let v4 = placement(&fx, prism, can.id, 4)
        .await?
        .ok_or("can v4 placement missing")?;
    assert_eq!(v4.0, "mapped", "{:?}", v4);
    assert_eq!(v4.2.get("startFrame").and_then(Value::as_i64), Some(72));
    assert_eq!(
        v4.3.get("fromVersion").and_then(Value::as_i64),
        Some(3),
        "{:?}",
        v4.3
    );
    assert_eq!(
        v4.3.get("fromMappingState").and_then(Value::as_str),
        Some("manually_pinned"),
        "{:?}",
        v4.3
    );
    assert!(
        v4.3.get("fromManualProvenance").is_some(),
        "manual provenance must carry forward: {:?}",
        v4.3
    );
    let x = stage_x(&v4.2).ok_or("stage x")?;
    assert!((x - 1700.0 / 1920.0).abs() < 1e-9, "stage x {x}");
    Ok(())
}

#[tokio::test]
async fn reparenting_and_undo_need_review_without_intermediate_placement()
-> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_LINEAGE_S2_CHILD").is_err() {
        let exe = std::env::current_exe()?;
        let output = tokio::process::Command::new(exe)
            .args([
                "--exact",
                "it_prism_motion_lineage_edges::reparenting_and_undo_need_review_without_intermediate_placement",
                "--nocapture",
            ])
            .env("MOTION_LINEAGE_S2_CHILD", "1")
            .env("MOTION_MAX_SCHEMA", "2")
            .output()
            .await?;
        assert!(
            output.status.success(),
            "schema-2 lineage child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let v1 = scene_parent("card");
    let v2 = scene_parent("other");
    let child_anchor = anchored_layer(&v1, "child", 0)?;
    let steady_anchor = anchored_layer(&v1, "steady", 0)?;
    let prism = fx.create_motion_prism(&v1).await?;
    save_raw_version(&fx, prism, &v2).await?;
    let child = fx
        .add_root(prism, &child_anchor, "Child reparented then undone.")
        .await?;
    let steady = fx
        .add_root(prism, &steady_anchor, "Steady control.")
        .await?;
    save_raw_version(&fx, prism, &v1).await?;
    assert!(placement(&fx, prism, child.id, 2).await?.is_none());
    let reviewed = placement(&fx, prism, child.id, 3)
        .await?
        .ok_or("child v3 placement missing")?;
    assert_eq!(reviewed.0, "needs_review", "{:?}", reviewed);
    assert_eq!(reviewed.2, child.anchor);
    let control = placement(&fx, prism, steady.id, 3)
        .await?
        .ok_or("steady v3 placement missing")?;
    assert_eq!(control.0, "exact", "{:?}", control);
    Ok(())
}
