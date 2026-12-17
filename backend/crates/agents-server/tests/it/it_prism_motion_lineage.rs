//! M08/F10: durable per-version lineage, explicit retime declarations, tombstones, manual
//! placement precedence and final-timeline `affectedFrames` (every negative has a positive).
use crate::motion_proposal_support::*;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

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

fn scene_inserted_intro() -> Value {
    let mut scene = scene_multi();
    if let Some(scenes) = scene.get_mut("scenes").and_then(Value::as_array_mut) {
        if let Some(reveal) = scenes.first_mut().and_then(Value::as_object_mut) {
            reveal.insert("startFrame".to_owned(), json!(30));
        }
        if let Some(second) = scenes.get_mut(1).and_then(Value::as_object_mut) {
            second.insert("startFrame".to_owned(), json!(120));
        }
        scenes.insert(
            0,
            json!({
                "id": "intro", "name": "Intro", "startFrame": 0, "durationFrames": 30,
                "layers": [{
                    "id": "intro_dot", "type": "shape", "name": "Intro dot", "z": 0,
                    "inFrame": 0, "outFrameExclusive": 30, "box": [100, 100, 60, 60],
                    "shape": "ellipse", "fill": "#ff8a00"
                }]
            }),
        );
    }
    if let Some(map) = scene.as_object_mut() {
        map.insert("durationFrames".to_owned(), json!(210));
    }
    scene
}

fn scene_reordered() -> Value {
    let mut scene = scene_multi();
    if let Some(scenes) = scene.get_mut("scenes").and_then(Value::as_array_mut) {
        scenes.swap(0, 1);
        if let Some(second) = scenes.first_mut().and_then(Value::as_object_mut) {
            second.insert("startFrame".to_owned(), json!(0));
        }
        if let Some(reveal) = scenes.get_mut(1).and_then(Value::as_object_mut) {
            reveal.insert("startFrame".to_owned(), json!(90));
        }
    }
    scene
}

fn scene_only_reveal() -> Value {
    let mut scene = scene_multi();
    if let Some(scenes) = scene.get_mut("scenes").and_then(Value::as_array_mut) {
        scenes.truncate(1);
    }
    if let Some(map) = scene.as_object_mut() {
        map.insert("durationFrames".to_owned(), json!(90));
    }
    scene
}

async fn save_raw_version(
    fx: &Fx,
    prism_id: Uuid,
    body: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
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
) -> Result<Option<(String, i32, Value, Value)>, Box<dyn std::error::Error>> {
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

fn shot_lineage<'a>(lineage: &'a Value, shot_id: &str) -> Option<&'a Value> {
    lineage
        .get("shots")
        .and_then(Value::as_array)
        .and_then(|shots| {
            shots
                .iter()
                .find(|shot| shot.get("shotId").and_then(Value::as_str) == Some(shot_id))
        })
}

#[tokio::test]
async fn lineage_records_inserted_reordered_retimed_and_unchanged_cut()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };

    // Positive control: an unchanged cut maps every anchor 1:1 and persists a full identity record.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;
    let saved = save_raw_version(&fx, prism, &scene_multi()).await?;
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    assert_eq!(
        shot_lineage(&lineage, "reveal").and_then(|shot| shot.get("old")),
        Some(&json!([0, 90])),
        "{lineage}"
    );
    assert_eq!(
        shot_lineage(&lineage, "reveal").and_then(|shot| shot.get("new")),
        Some(&json!([0, 90])),
        "{lineage}"
    );
    assert_eq!(
        shot_lineage(&lineage, "reveal").and_then(|shot| shot.get("retimed")),
        Some(&json!(false))
    );
    let mapped = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("unchanged cut did not map")?;
    assert_eq!(mapped.0, "exact", "{:?}", mapped);
    assert_eq!(mapped.2, root.anchor, "unchanged anchor moved");
    let list = fx.versions(prism).await?;
    let (_v1, _body1) = list.first().ok_or("v1 missing")?;
    let (status, detail) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let version_two = detail
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("version") == Some(&json!(2)))
        })
        .ok_or("v2 missing from prism detail")?;
    assert_eq!(version_two.get("lineage"), Some(&lineage));

    // Inserted shot before the anchor: later shots translate by the insertion delta.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &second_anchor(), "End card note")
        .await?;
    let saved = save_raw_version(&fx, prism, &scene_inserted_intro()).await?;
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    assert_eq!(
        shot_lineage(&lineage, "second").and_then(|shot| shot.get("old")),
        Some(&json!([90, 180])),
        "{lineage}"
    );
    assert_eq!(
        shot_lineage(&lineage, "second").and_then(|shot| shot.get("new")),
        Some(&json!([120, 210])),
        "{lineage}"
    );
    let mapped = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("inserted-shot mapping missing")?;
    assert_eq!(mapped.0, "mapped", "{:?}", mapped);
    assert_eq!(
        mapped.2.get("startFrame").and_then(Value::as_i64),
        Some(150),
        "{:?}",
        mapped.2
    );
    assert_eq!(
        mapped.2.get("sceneOffsetFrames").and_then(Value::as_i64),
        Some(30)
    );

    // Reordered shots keep their shot-local offsets.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;
    let saved = save_raw_version(&fx, prism, &scene_reordered()).await?;
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    assert_eq!(
        shot_lineage(&lineage, "reveal").and_then(|shot| shot.get("new")),
        Some(&json!([90, 180])),
        "{lineage}"
    );
    assert_eq!(
        shot_lineage(&lineage, "second").and_then(|shot| shot.get("new")),
        Some(&json!([0, 90])),
        "{lineage}"
    );
    let mapped = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("reordered-shot mapping missing")?;
    assert_eq!(mapped.0, "mapped", "{:?}", mapped);
    assert_eq!(
        mapped.2.get("startFrame").and_then(Value::as_i64),
        Some(162),
        "{:?}",
        mapped.2
    );

    // Declared retime through a direct operation set maps by local offset (not a ratio).
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;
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
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    let reveal = shot_lineage(&lineage, "reveal").ok_or("reveal lineage missing")?;
    assert_eq!(reveal.get("old"), Some(&json!([0, 90])), "{lineage}");
    assert_eq!(reveal.get("new"), Some(&json!([0, 120])), "{lineage}");
    assert_eq!(reveal.get("retimed"), Some(&json!(true)), "{lineage}");
    assert_eq!(
        reveal.get("retimedBySetShotDuration"),
        Some(&json!(true)),
        "{lineage}"
    );
    let mapped = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("declared retime mapping missing")?;
    assert_eq!(mapped.0, "exact", "{:?}", mapped);
    assert_eq!(
        mapped.2.get("startFrame").and_then(Value::as_i64),
        Some(72),
        "declared setShotDuration keeps the local offset: {:?}",
        mapped.2
    );

    // The same duration change without a declaration is uncertain and never guessed.
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;
    let saved = save_raw_version(&fx, prism, &scene_v2_retimed()).await?;
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    let reveal = shot_lineage(&lineage, "reveal").ok_or("reveal lineage missing")?;
    assert_eq!(reveal.get("retimed"), Some(&json!(true)), "{lineage}");
    assert_eq!(
        reveal.get("retimedBySetShotDuration"),
        Some(&json!(false)),
        "{lineage}"
    );
    let mapped = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("undeclared retime placement missing")?;
    assert_eq!(mapped.0, "needs_review", "{:?}", mapped);
    assert_eq!(
        mapped.3.get("reason").and_then(Value::as_str),
        Some("retime_undeclared"),
        "{:?}",
        mapped.3
    );
    assert_eq!(
        mapped.2, root.anchor,
        "uncertain mapping must preserve source"
    );
    Ok(())
}

#[tokio::test]
async fn deleted_shot_tombstone_prevents_recreated_id_from_inheriting_anchor()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let deleted_root = fx
        .add_root(prism, &second_anchor(), "End card note")
        .await?;
    let control_root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;

    let saved = save_raw_version(&fx, prism, &scene_only_reveal()).await?;
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    let tombstones = lineage
        .get("tombstones")
        .and_then(Value::as_array)
        .ok_or("tombstones missing")?;
    assert!(
        tombstones.iter().any(|tombstone| {
            tombstone.get("shotId").and_then(Value::as_str) == Some("second")
                && tombstone.get("old") == Some(&json!([90, 180]))
        }),
        "{lineage}"
    );
    let removed = placement(&fx, prism, deleted_root.id, 2)
        .await?
        .ok_or("deleted shot placement missing")?;
    assert_eq!(removed.0, "needs_review", "{:?}", removed);
    assert_eq!(
        removed.3.get("reason").and_then(Value::as_str),
        Some("shot_deleted"),
        "{:?}",
        removed.3
    );
    // Positive control: the untouched shot still maps.
    let control = placement(&fx, prism, control_root.id, 2)
        .await?
        .ok_or("control placement missing")?;
    assert_eq!(control.0, "exact", "{:?}", control);

    // Recreating the same shot id is a new identity, never the deleted anchor's lineage.
    let saved = save_raw_version(&fx, prism, &scene_multi()).await?;
    let lineage = saved.get("lineage").cloned().unwrap_or(Value::Null);
    assert!(
        shot_lineage(&lineage, "second").is_none(),
        "recreated shot must not map from the version where it was absent: {lineage}"
    );
    let recreated = placement(&fx, prism, deleted_root.id, 3)
        .await?
        .ok_or("recreated shot placement missing")?;
    assert_eq!(recreated.0, "needs_review", "{:?}", recreated);
    assert_eq!(recreated.2, deleted_root.anchor, "{:?}", recreated.2);
    let control_v3 = placement(&fx, prism, control_root.id, 3)
        .await?
        .ok_or("control v3 placement missing")?;
    assert_eq!(control_v3.0, "exact", "{:?}", control_v3);
    Ok(())
}

#[tokio::test]
async fn manual_placement_takes_precedence_and_survives_the_next_version()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;
    save_raw_version(&fx, prism, &scene_multi()).await?;
    let initial = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("v2 placement missing")?;
    assert_eq!(initial.0, "exact");

    let manual_anchor = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 30, "endFrameExclusive": 31,
        "referenceFrame": 30, "sceneOffsetFrames": 30, "fps": 30,
        "target": {
            "type": "layer", "layerId": "can", "local": [0.5, 0.5],
            "stage": [1500.0 / 1920.0, 500.0 / 1080.0]
        }
    });
    let (status, pinned) = fx
        .call(
            Method::PUT,
            &format!("/v1/prisms/{prism}/comments/{}/placements/2", root.id),
            Some(&fx.tok_owner),
            Some(json!({
                "anchor": manual_anchor,
                "expectedPlacementRevision": initial.1
            })),
            Some(&format!("repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(
        pinned.get("mappingState").and_then(Value::as_str),
        Some("manually_pinned")
    );
    assert_eq!(
        pinned.pointer("/provenance/source").and_then(Value::as_str),
        Some("manual_pin")
    );
    assert_eq!(
        pinned
            .pointer("/provenance/actorUserId")
            .and_then(Value::as_str),
        Some(fx.owner.as_uuid().to_string().as_str())
    );

    save_raw_version(&fx, prism, &scene_multi()).await?;
    // The manual placement row for v2 survives untouched.
    let manual_v2 = placement(&fx, prism, root.id, 2)
        .await?
        .ok_or("manual v2 placement missing")?;
    assert_eq!(manual_v2.0, "manually_pinned", "{:?}", manual_v2);
    assert_eq!(manual_v2.1, initial.1 + 1);
    assert_eq!(manual_v2.2, manual_anchor);
    assert_eq!(
        manual_v2.3.get("source").and_then(Value::as_str),
        Some("manual_pin")
    );
    // The next version derives from the manual placement, not the original root anchor.
    let mapped_v3 = placement(&fx, prism, root.id, 3)
        .await?
        .ok_or("v3 placement missing")?;
    assert_eq!(
        mapped_v3.2.get("startFrame").and_then(Value::as_i64),
        Some(30)
    );
    assert_eq!(
        mapped_v3.3.get("fromVersion").and_then(Value::as_i64),
        Some(2),
        "{:?}",
        mapped_v3.3
    );
    assert_eq!(
        mapped_v3.3.get("fromMappingState").and_then(Value::as_str),
        Some("manually_pinned"),
        "{:?}",
        mapped_v3.3
    );
    assert!(
        mapped_v3.3.get("fromManualProvenance").is_some(),
        "manual provenance must carry forward: {:?}",
        mapped_v3.3
    );
    // Original v1 placement remains the original anchor.
    let original_v1 = placement(&fx, prism, root.id, 1)
        .await?
        .ok_or("original v1 placement missing")?;
    assert_eq!(original_v1.0, "exact");
    assert_eq!(original_v1.2, root.anchor);
    Ok(())
}

#[tokio::test]
async fn proposal_lineage_and_affected_frames_use_the_candidate_final_timeline()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism, &can_anchor(), "Keep the can upright.")
        .await?;
    fx.stub.enqueue(&motion_reply(
        vec![
            json!({
                "op": "replaceKeys", "sceneId": "second", "layerId": "endcard",
                "property": "opacity",
                "keys": [{"frame": 0, "value": 1.0, "ease": "hold"}]
            }),
            json!({
                "op": "setShotDuration", "sceneId": "reveal", "durationFrames": 120
            }),
        ],
        vec![(
            root.id,
            "addressed",
            "Adjusted the end card and reveal length.",
        )],
    ))?;
    let ready = fx
        .create_ready_proposal(
            prism,
            vec![thread_ref(&root)],
            json!({"scope": "film", "allowDurationChange": true}),
        )
        .await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let operations = ready
        .get("operations")
        .and_then(Value::as_array)
        .ok_or("operations missing")?;
    assert_eq!(
        operations.first().and_then(|op| op.get("affectedFrames")),
        Some(&json!([[120, 210]])),
        "operation before setShotDuration must be on the final timeline: {ready}"
    );
    assert_eq!(
        operations.get(1).and_then(|op| op.get("affectedFrames")),
        Some(&json!([[0, 210]])),
        "{ready}"
    );
    let lineage = ready.get("lineage").cloned().unwrap_or(Value::Null);
    let reveal = shot_lineage(&lineage, "reveal").ok_or("candidate lineage missing")?;
    assert_eq!(reveal.get("old"), Some(&json!([0, 90])), "{lineage}");
    assert_eq!(reveal.get("new"), Some(&json!([0, 120])), "{lineage}");
    assert_eq!(
        reveal.get("retimedBySetShotDuration"),
        Some(&json!(true)),
        "{lineage}"
    );

    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("candidate digest missing")?;
    let (status, accepted) = fx
        .call(
            Method::POST,
            &format!(
                "/v1/prisms/{prism}/motion/proposals/{}/accept",
                ready.get("id").and_then(Value::as_str).unwrap_or_default()
            ),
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
    assert!(
        accepted
            .pointer("/lineage/shots")
            .and_then(Value::as_array)
            .is_some(),
        "accepted version must persist lineage: {accepted}"
    );
    Ok(())
}
