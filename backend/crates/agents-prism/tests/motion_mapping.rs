//! M08 pure version mapping rules: exact, mapped and needs_review projections (§5).

use std::error::Error;

use agents_motion::ValidateOptions;
use agents_prism::{MappingState, Scene, map_motion_anchor, validate_scene};
use serde_json::{Value, json};

fn parse(value: Value, max_schema: u8) -> Result<Scene, Box<dyn Error>> {
    Ok(validate_scene(
        value.to_string().as_bytes(),
        ValidateOptions { max_schema },
    )?)
}

fn base_scene() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 240, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [
            {
                "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 120,
                "layers": [
                    {
                        "id": "can", "type": "shape", "name": "Can", "z": 1,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [100, 100, 200, 200],
                        "shape": "rect", "fill": "#ff8a00"
                    }
                ]
            },
            {
                "id": "citrus", "name": "Citrus", "startFrame": 120, "durationFrames": 120,
                "layers": [
                    {
                        "id": "fruit", "type": "shape", "name": "Fruit", "z": 0,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [400, 300, 120, 120],
                        "shape": "ellipse", "fill": "#ff8a00"
                    }
                ]
            }
        ]
    })
}

fn layer_anchor(
    scene_id: &str,
    start: i64,
    end: i64,
    reference: i64,
    layer_id: &str,
    scene_offset: i64,
    stage: [f64; 2],
) -> Value {
    json!({
        "schema": 1,
        "sceneId": scene_id,
        "startFrame": start,
        "endFrameExclusive": end,
        "referenceFrame": reference,
        "sceneOffsetFrames": scene_offset,
        "fps": 30,
        "target": {
            "type": "layer",
            "layerId": layer_id,
            "local": [0.5, 0.5],
            "stage": stage,
        }
    })
}

fn point_anchor(scene_id: &str, start: i64, end: i64, reference: i64, scene_offset: i64) -> Value {
    json!({
        "schema": 1, "sceneId": scene_id, "startFrame": start, "endFrameExclusive": end,
        "referenceFrame": reference, "sceneOffsetFrames": scene_offset, "fps": 30,
        "target": { "type": "point", "stage": [0.25, 0.4] }
    })
}

fn frame_anchor(scene_id: &str, start: i64, end: i64, reference: i64, scene_offset: i64) -> Value {
    json!({
        "schema": 1, "sceneId": scene_id, "startFrame": start, "endFrameExclusive": end,
        "referenceFrame": reference, "sceneOffsetFrames": scene_offset, "fps": 30,
        "target": { "type": "frame" }
    })
}

fn two_group_scene(clip: bool, child_parent: &str, moved: bool, mask: bool) -> Value {
    let mut layers = vec![
        json!({
            "id": "card", "type": "group", "name": "Card", "z": 1,
            "inFrame": 0, "outFrameExclusive": 60, "box": [500, 200, 800, 600],
            "clip": clip,
            "keys": if moved {
                json!({ "translateX": [
                    {"frame": 0, "value": 0, "ease": "linear"},
                    {"frame": 30, "value": 100, "ease": "hold"}
                ]})
            } else { json!({}) }
        }),
        json!({
            "id": "other", "type": "group", "name": "Other", "z": 2,
            "inFrame": 0, "outFrameExclusive": 60, "box": [100, 100, 300, 300]
        }),
        json!({
            "id": "child", "type": "shape", "name": "Child", "z": 0,
            "inFrame": 0, "outFrameExclusive": 60, "box": [600, 300, 200, 200],
            "parent": child_parent,
            "shape": "rect", "fill": "#ff8a00"
        }),
    ];
    if mask {
        layers.push(json!({
            "id": "mask_src", "type": "shape", "name": "Mask", "z": 3,
            "inFrame": 0, "outFrameExclusive": 60, "box": [600, 300, 100, 100],
            "shape": "ellipse", "fill": "#000000"
        }));
        if let Some(child) = layers.get_mut(2).and_then(Value::as_object_mut) {
            child.insert(
                "mask".to_owned(),
                json!({"layer": "mask_src", "mode": "alpha"}),
            );
        }
    }
    let mut shot = json!({
        "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
        "layers": layers,
    });
    if moved {
        // 90 frames satisfies the minimum duration.
    } else {
        shot = json!({
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": layers,
        });
    }
    json!({
        "schema": 2, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [shot]
    })
}

fn image_scene(hash: &str, point_layer: bool) -> Value {
    let mut layers = vec![json!({
        "id": "photo", "type": "image", "name": "Photo", "z": 1,
        "inFrame": 0, "outFrameExclusive": 90, "box": [200, 100, 400, 600],
        "asset": "pack"
    })];
    if point_layer {
        layers.push(json!({
            "id": "dot", "type": "shape", "name": "Dot", "z": 0,
            "inFrame": 0, "outFrameExclusive": 90, "box": [10, 10, 40, 40],
            "shape": "rect", "fill": "#123456"
        }));
    }
    json!({
        "schema": 2, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack", "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": hash, "mime": "image/png", "bytes": 20480,
            "width": 800, "height": 1200
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": layers
        }]
    })
}

#[test]
fn reordered_unchanged_shot_translates_interval_and_keeps_local() -> Result<(), Box<dyn Error>> {
    let source = parse(base_scene(), 2)?;
    let mut moved = base_scene();
    if let Some(scenes) = moved.get_mut("scenes").and_then(Value::as_array_mut) {
        if let Some(reveal) = scenes.first_mut().and_then(Value::as_object_mut) {
            reveal.insert("durationFrames".to_owned(), json!(150));
        }
        if let Some(citrus) = scenes.get_mut(1).and_then(Value::as_object_mut) {
            citrus.insert("startFrame".to_owned(), json!(150));
        }
        if let Some(map) = moved.as_object_mut() {
            map.insert("durationFrames".to_owned(), json!(270));
        }
    }
    let target = parse(moved, 2)?;
    let anchor = layer_anchor("citrus", 159, 213, 170, "fruit", 50, [0.25, 0.25]);
    let outcome = map_motion_anchor(1, 2, &source, &target, &anchor);
    assert_eq!(outcome.state, MappingState::Mapped);
    assert_eq!(
        outcome.anchor.get("startFrame").and_then(Value::as_i64),
        Some(189)
    );
    assert_eq!(
        outcome
            .anchor
            .get("endFrameExclusive")
            .and_then(Value::as_i64),
        Some(243)
    );
    assert_eq!(
        outcome
            .anchor
            .get("sceneOffsetFrames")
            .and_then(Value::as_i64),
        Some(50)
    );
    assert_eq!(
        outcome.anchor.pointer("/target/local"),
        Some(&json!([0.5, 0.5]))
    );

    let point = point_anchor("citrus", 159, 160, 159, 39);
    let point_out = map_motion_anchor(1, 2, &source, &target, &point);
    assert_eq!(point_out.state, MappingState::Mapped);
    assert_eq!(
        point_out.anchor.get("startFrame").and_then(Value::as_i64),
        Some(189)
    );

    let frame = frame_anchor("citrus", 159, 160, 159, 39);
    let frame_out = map_motion_anchor(1, 2, &source, &target, &frame);
    assert_eq!(frame_out.state, MappingState::Mapped);
    assert_eq!(
        frame_out.anchor.get("startFrame").and_then(Value::as_i64),
        Some(189)
    );
    Ok(())
}

#[test]
fn moved_layer_reuses_local_point_and_reprojects_stage() -> Result<(), Box<dyn Error>> {
    let source = parse(base_scene(), 2)?;
    let mut moved = base_scene();
    if let Some(layer) = moved
        .pointer_mut("/scenes/0/layers/0")
        .and_then(Value::as_object_mut)
    {
        layer.insert("box".to_owned(), json!([300, 100, 200, 200]));
    }
    let target = parse(moved, 2)?;
    let anchor = layer_anchor("reveal", 10, 11, 10, "can", 10, [0.5, 0.5]);
    let outcome = map_motion_anchor(1, 2, &source, &target, &anchor);
    assert_eq!(outcome.state, MappingState::Mapped);
    assert_eq!(
        outcome.anchor.pointer("/target/local"),
        Some(&json!([0.5, 0.5]))
    );
    let stage_x = outcome
        .anchor
        .pointer("/target/stage/0")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    // Moved from center (200px px) to center (400px px).
    assert!((stage_x - 400.0 / 1920.0).abs() < 1e-9, "stage x {stage_x}");
    assert_eq!(
        outcome.anchor.get("startFrame").and_then(Value::as_i64),
        Some(10)
    );
    Ok(())
}

#[test]
fn schema2_group_child_anchor_maps_through_changed_ancestor_transform() -> Result<(), Box<dyn Error>>
{
    let source = parse(two_group_scene(false, "card", false, false), 2)?;
    let target = parse(two_group_scene(false, "card", true, false), 2)?;
    let anchor = layer_anchor(
        "reveal",
        0,
        1,
        0,
        "child",
        0,
        [200.0 / 1920.0, 400.0 / 1080.0],
    );
    let outcome = map_motion_anchor(1, 2, &source, &target, &anchor);
    assert_eq!(outcome.state, MappingState::Mapped);
    assert_eq!(
        outcome.anchor.pointer("/target/layerId"),
        Some(&json!("child"))
    );
    let x = outcome
        .anchor
        .pointer("/target/stage/0")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    // At frame 0 the group transform is identity, so the center stays at 700px.
    assert!((x - 700.0 / 1920.0).abs() < 1e-9, "stage x {x}");
    Ok(())
}

#[test]
fn changed_parent_mask_clip_and_transition_need_review() -> Result<(), Box<dyn Error>> {
    let source = parse(two_group_scene(false, "card", false, false), 2)?;
    let anchor = layer_anchor(
        "reveal",
        0,
        1,
        0,
        "child",
        0,
        [200.0 / 1920.0, 400.0 / 1080.0],
    );

    let parent_changed = parse(two_group_scene(false, "other", false, false), 2)?;
    let outcome = map_motion_anchor(1, 2, &source, &parent_changed, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("parent_changed"));

    let clip_changed = parse(two_group_scene(true, "card", false, false), 2)?;
    let outcome = map_motion_anchor(1, 2, &source, &clip_changed, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("clip_changed"));

    let mask_changed = parse(two_group_scene(false, "card", false, true), 2)?;
    let outcome = map_motion_anchor(1, 2, &source, &mask_changed, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("mask_changed"));

    let mut old_transition = base_scene();
    if let Some(map) = old_transition.as_object_mut() {
        map.insert("schema".to_owned(), json!(2));
    }
    if let Some(shot) = old_transition
        .pointer_mut("/scenes/1")
        .and_then(Value::as_object_mut)
    {
        shot.insert(
            "transition".to_owned(),
            json!({"type": "fade", "durationFrames": 10}),
        );
    }
    let mut new_transition = old_transition.clone();
    if let Some(shot) = new_transition
        .pointer_mut("/scenes/1")
        .and_then(Value::as_object_mut)
    {
        shot.insert(
            "transition".to_owned(),
            json!({"type": "slide", "direction": "left", "durationFrames": 10}),
        );
    }
    let old_scene = parse(old_transition, 2)?;
    let new_scene = parse(new_transition, 2)?;
    let anchor = frame_anchor("citrus", 122, 126, 124, 4);
    let outcome = map_motion_anchor(1, 2, &old_scene, &new_scene, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("transition_changed"));
    Ok(())
}

#[test]
fn changed_image_replacement_asset_and_missing_layer_need_review() -> Result<(), Box<dyn Error>> {
    let source = parse(image_scene("sha256:aaaa", false), 2)?;
    let target = parse(image_scene("sha256:bbbb", false), 2)?;
    let anchor = layer_anchor("reveal", 10, 11, 10, "photo", 10, [0.5, 0.5]);
    let outcome = map_motion_anchor(1, 2, &source, &target, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("replacement_asset"));

    let source_point = parse(image_scene("sha256:aaaa", true), 2)?;
    let target_point = parse(image_scene("sha256:bbbb", true), 2)?;
    let point = point_anchor("reveal", 10, 11, 10, 10);
    let outcome = map_motion_anchor(1, 2, &source_point, &target_point, &point);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("changed_image"));

    let mut missing = base_scene();
    if let Some(layers) = missing
        .pointer_mut("/scenes/0/layers")
        .and_then(Value::as_array_mut)
    {
        layers.clear();
    }
    // Empty layers are invalid? A shot with no layers is valid; use another layer id instead.
    let missing_scene = parse(base_scene(), 2)?;
    let mut renamed = base_scene();
    if let Some(layer) = renamed
        .pointer_mut("/scenes/0/layers/0")
        .and_then(Value::as_object_mut)
    {
        layer.insert("id".to_owned(), json!("other_can"));
    }
    let renamed_scene = parse(renamed, 2)?;
    let anchor = layer_anchor("reveal", 10, 11, 10, "can", 10, [0.5, 0.5]);
    let outcome = map_motion_anchor(1, 2, &missing_scene, &renamed_scene, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("missing_layer"));
    let _ = missing;
    Ok(())
}

#[test]
fn retiming_rounds_endpoints_and_keeps_one_frame_anchors_single() -> Result<(), Box<dyn Error>> {
    let source = parse(base_scene(), 2)?;
    let mut retimed = base_scene();
    if let Some(reveal) = retimed
        .pointer_mut("/scenes/0")
        .and_then(Value::as_object_mut)
    {
        reveal.insert("durationFrames".to_owned(), json!(150));
    }
    if let Some(citrus) = retimed
        .pointer_mut("/scenes/1")
        .and_then(Value::as_object_mut)
    {
        citrus.insert("startFrame".to_owned(), json!(150));
    }
    if let Some(map) = retimed.as_object_mut() {
        map.insert("durationFrames".to_owned(), json!(270));
    }
    let target = parse(retimed, 2)?;
    let one = frame_anchor("reveal", 31, 32, 31, 31);
    let outcome = map_motion_anchor(1, 2, &source, &target, &one);
    assert_eq!(outcome.state, MappingState::Mapped);
    let start = outcome
        .anchor
        .get("startFrame")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let end = outcome
        .anchor
        .get("endFrameExclusive")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    // 31 * 150 / 120 = 38.75 -> nearest frame 39, still one frame wide.
    assert_eq!((start, end), (39, 40));

    let range = frame_anchor("reveal", 10, 41, 10, 10);
    let outcome = map_motion_anchor(1, 2, &source, &target, &range);
    let start = outcome
        .anchor
        .get("startFrame")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let end = outcome
        .anchor
        .get("endFrameExclusive")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    // floor(12.5) = 12, ceil(51.25) = 52.
    assert_eq!((start, end), (12, 52));
    Ok(())
}

#[test]
fn identical_scene_projection_is_exact_and_missing_scene_needs_review() -> Result<(), Box<dyn Error>>
{
    let source = parse(base_scene(), 2)?;
    let point = point_anchor("reveal", 10, 11, 10, 10);
    let same = map_motion_anchor(1, 2, &source, &source, &point);
    assert_eq!(same.state, MappingState::Exact);
    assert_eq!(same.anchor, point);

    let mut missing = base_scene();
    if let Some(shot) = missing
        .pointer_mut("/scenes/1")
        .and_then(Value::as_object_mut)
    {
        shot.insert("id".to_owned(), json!("other_citrus"));
    }
    let missing_scene = parse(missing, 2)?;
    let frame = frame_anchor("citrus", 122, 123, 122, 2);
    let outcome = map_motion_anchor(1, 2, &source, &missing_scene, &frame);
    assert_eq!(outcome.state, MappingState::NeedsReview);
    assert_eq!(outcome.reason, Some("missing_scene"));
    Ok(())
}
