//! N06 chain mapping: every intermediate saved scene and adjacent lineage edge is checked.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use agents_motion::ValidateOptions;
use agents_prism::{
    MappingState, Scene, VersionLineage, derive_lineage, map_motion_anchor_across_versions,
    validate_scene,
};
use serde_json::{Value, json};

fn parse(value: &Value) -> Result<Scene, Box<dyn Error>> {
    Ok(validate_scene(
        value.to_string().as_bytes(),
        ValidateOptions { max_schema: 2 },
    )?)
}

fn scenes(values: &[(i32, Value)]) -> Result<BTreeMap<i32, Option<Scene>>, Box<dyn Error>> {
    let mut out = BTreeMap::new();
    for (version, value) in values {
        out.insert(*version, Some(parse(value)?));
    }
    Ok(out)
}

fn chain(values: &[(i32, Value)]) -> Result<Vec<VersionLineage>, Box<dyn Error>> {
    let mut lineages = Vec::new();
    for pair in values.windows(2) {
        let Some((from_version, from_value)) = pair.first() else {
            continue;
        };
        let Some((to_version, to_value)) = pair.get(1) else {
            continue;
        };
        lineages.push(derive_lineage(
            *from_version,
            *to_version,
            &parse(from_value)?,
            &parse(to_value)?,
            &BTreeSet::new(),
        ));
    }
    Ok(lineages)
}

fn base_scene() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [
                {
                    "id": "can", "type": "shape", "name": "Can", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [100, 100, 200, 200],
                    "shape": "rect", "fill": "#ff8a00"
                },
                {
                    "id": "steady", "type": "shape", "name": "Steady", "z": 0,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [1000, 600, 120, 120],
                    "shape": "rect", "fill": "#00aa00"
                }
            ]
        }]
    })
}

fn hidden_can() -> Value {
    let mut scene = base_scene();
    if let Some(can) = scene
        .pointer_mut("/scenes/0/layers/0")
        .and_then(Value::as_object_mut)
    {
        can.insert(
            "keys".to_owned(),
            json!({"opacity": [{"frame": 0, "value": 0, "ease": "hold"}]}),
        );
    }
    scene
}

fn moved_can(box_rect: [f64; 4]) -> Value {
    let mut scene = base_scene();
    if let Some(can) = scene
        .pointer_mut("/scenes/0/layers/0")
        .and_then(Value::as_object_mut)
    {
        can.insert("box".to_owned(), json!(box_rect));
    }
    scene
}

fn layer_anchor(layer_id: &str, stage: [f64; 2]) -> Value {
    json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 10, "endFrameExclusive": 11,
        "referenceFrame": 10, "sceneOffsetFrames": 10, "fps": 30,
        "target": {
            "type": "layer", "layerId": layer_id, "local": [0.5, 0.5], "stage": stage
        }
    })
}

fn point_anchor() -> Value {
    json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 10, "endFrameExclusive": 11,
        "referenceFrame": 10, "sceneOffsetFrames": 10, "fps": 30,
        "target": { "type": "point", "stage": [0.25, 0.4] }
    })
}

fn parent_scene(parent: &str, clip: bool) -> Value {
    json!({
        "schema": 2, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [
                {
                    "id": "card", "type": "group", "name": "Card", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [500, 200, 800, 600],
                    "clip": clip
                },
                {
                    "id": "other", "type": "group", "name": "Other", "z": 2,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [500, 200, 800, 600]
                },
                {
                    "id": "child", "type": "shape", "name": "Child", "z": 0,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [600, 300, 200, 200],
                    "parent": parent, "shape": "rect", "fill": "#ff8a00"
                },
                {
                    "id": "steady", "type": "shape", "name": "Steady", "z": 3,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [100, 100, 100, 100],
                    "shape": "rect", "fill": "#00aa00"
                }
            ]
        }]
    })
}

fn image_scene(crop: [i64; 4]) -> Value {
    json!({
        "schema": 2, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack", "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": "sha256:aaaa", "mime": "image/png", "bytes": 20480,
            "width": 800, "height": 1200
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [
                {
                    "id": "photo", "type": "image", "name": "Photo", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [200, 100, 400, 600],
                    "asset": "pack", "crop": crop, "fit": "cover"
                },
                {
                    "id": "dot", "type": "shape", "name": "Dot", "z": 2,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [10, 10, 40, 40],
                    "shape": "rect", "fill": "#123456"
                }
            ]
        }]
    })
}

#[test]
fn positive_control_continuous_moved_layer_maps_across_three_versions() -> Result<(), Box<dyn Error>>
{
    let v1 = base_scene();
    let v2 = moved_can([300.0, 100.0, 200.0, 200.0]);
    let v3 = moved_can([500.0, 100.0, 200.0, 200.0]);
    let maps = scenes(&[(1, v1.clone()), (2, v2.clone()), (3, v3.clone())])?;
    let lineage = chain(&[(1, v1), (2, v2), (3, v3)])?;
    let anchor = layer_anchor("can", [200.0 / 1920.0, 200.0 / 1080.0]);
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &anchor);
    assert_eq!(outcome.state, MappingState::Mapped, "{outcome:?}");
    assert_eq!(
        outcome.anchor.get("startFrame").and_then(Value::as_i64),
        Some(10)
    );
    let x = outcome
        .anchor
        .pointer("/target/stage/0")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    assert!((x - 600.0 / 1920.0).abs() < 1e-9, "stage x {x}");
    Ok(())
}

#[test]
fn hidden_intermediate_layer_needs_review_while_surviving_sibling_maps()
-> Result<(), Box<dyn Error>> {
    let v1 = base_scene();
    let v2 = hidden_can();
    let v3 = base_scene();
    let maps = scenes(&[(1, v1.clone()), (2, v2.clone()), (3, v3.clone())])?;
    let lineage = chain(&[(1, v1), (2, v2), (3, v3)])?;
    let can = layer_anchor("can", [200.0 / 1920.0, 200.0 / 1080.0]);
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &can);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("target_not_visible"));
    assert_eq!(outcome.anchor, can);
    let steady = layer_anchor("steady", [1060.0 / 1920.0, 660.0 / 1080.0]);
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &steady);
    assert_eq!(outcome.state, MappingState::Exact, "{outcome:?}");
    Ok(())
}

#[test]
fn changed_and_undone_parent_or_clip_needs_review_on_intermediate_edge()
-> Result<(), Box<dyn Error>> {
    let child = layer_anchor("child", [200.0 / 1920.0, 400.0 / 1080.0]);
    let v1 = parent_scene("card", false);
    let v2_parent = parent_scene("other", false);
    let v3_parent = parent_scene("card", false);
    let maps = scenes(&[
        (1, v1.clone()),
        (2, v2_parent.clone()),
        (3, v3_parent.clone()),
    ])?;
    let lineage = chain(&[(1, v1.clone()), (2, v2_parent), (3, v3_parent)])?;
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &child);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("parent_changed"));

    let v2_clip = parent_scene("card", true);
    let v3_clip = parent_scene("card", false);
    let maps = scenes(&[(1, v1.clone()), (2, v2_clip.clone()), (3, v3_clip.clone())])?;
    let lineage = chain(&[(1, v1), (2, v2_clip), (3, v3_clip)])?;
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &child);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("clip_changed"));
    Ok(())
}

#[test]
fn changed_and_undone_crop_needs_review_for_point_and_layer_target() -> Result<(), Box<dyn Error>> {
    let v1 = image_scene([0, 0, 800, 1200]);
    let v2 = image_scene([10, 10, 700, 1000]);
    let v3 = image_scene([0, 0, 800, 1200]);
    let maps = scenes(&[(1, v1.clone()), (2, v2.clone()), (3, v3.clone())])?;
    let lineage = chain(&[(1, v1.clone()), (2, v2), (3, v3.clone())])?;
    let point = point_anchor();
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &point);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("changed_image"));
    let layer = layer_anchor("photo", [400.0 / 1920.0, 400.0 / 1080.0]);
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &layer);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("crop_changed"));

    // Positive control: an unchanged crop maps the point and layer across the same chain.
    let same_scene = image_scene([0, 0, 800, 1200]);
    let maps = scenes(&[
        (1, v1.clone()),
        (2, same_scene.clone()),
        (3, same_scene.clone()),
    ])?;
    let lineage = chain(&[(1, v1), (2, same_scene.clone()), (3, same_scene)])?;
    let outcome = map_motion_anchor_across_versions(1, 3, &maps, &lineage, &point);
    assert_eq!(outcome.state, MappingState::Exact, "{outcome:?}");
    Ok(())
}

#[test]
fn missing_intermediate_scene_or_bad_edge_lineage_requires_review() -> Result<(), Box<dyn Error>> {
    let v1 = base_scene();
    let v2 = base_scene();
    let v3 = base_scene();
    let anchor = layer_anchor("can", [200.0 / 1920.0, 200.0 / 1080.0]);
    let full_maps = scenes(&[(1, v1.clone()), (2, v2.clone()), (3, v3.clone())])?;
    let lineage = chain(&[(1, v1.clone()), (2, v2.clone()), (3, v3.clone())])?;
    let outcome = map_motion_anchor_across_versions(1, 3, &full_maps, &lineage, &anchor);
    assert_eq!(outcome.state, MappingState::Exact, "{outcome:?}");

    let no_v2 = scenes(&[(1, v1.clone()), (3, v3.clone())])?;
    let outcome = map_motion_anchor_across_versions(1, 3, &no_v2, &lineage, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("missing_scene"));

    let only_first = vec![lineage.first().cloned().ok_or("first edge missing")?];
    let outcome = map_motion_anchor_across_versions(1, 3, &full_maps, &only_first, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("missing_lineage"));

    let mut malformed = lineage.clone();
    if let Some(edge) = malformed.first_mut() {
        edge.schema = 99;
    }
    let outcome = map_motion_anchor_across_versions(1, 3, &full_maps, &malformed, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");

    let mut inconsistent = lineage;
    if let Some(edge) = inconsistent.first_mut()
        && let Some(entry) = edge.shots.first_mut()
    {
        entry.new = [5, 90];
    }
    let outcome = map_motion_anchor_across_versions(1, 3, &full_maps, &inconsistent, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("lineage_mismatch"));
    Ok(())
}

#[test]
fn declared_hold_clipping_the_anchor_interval_requires_review() -> Result<(), Box<dyn Error>> {
    let v1 = base_scene();
    let mut shortened = base_scene();
    if let Some(shot) = shortened
        .pointer_mut("/scenes/0")
        .and_then(Value::as_object_mut)
    {
        shot.insert("durationFrames".to_owned(), json!(30));
    }
    for index in 0..2 {
        if let Some(layer) = shortened
            .pointer_mut(&format!("/scenes/0/layers/{index}"))
            .and_then(Value::as_object_mut)
        {
            layer.insert("outFrameExclusive".to_owned(), json!(30));
        }
    }
    if let Some(scenes) = shortened.get_mut("scenes").and_then(Value::as_array_mut) {
        scenes.push(json!({
            "id": "tail", "name": "Tail", "startFrame": 30, "durationFrames": 60,
            "layers": [{
                "id": "tail_dot", "type": "shape", "name": "Tail dot", "z": 0,
                "inFrame": 0, "outFrameExclusive": 60, "box": [800, 600, 80, 80],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }));
    }
    let maps = scenes(&[(1, v1.clone()), (2, shortened.clone())])?;
    let mut declared = BTreeSet::new();
    declared.insert("reveal".to_owned());
    let lineage = vec![derive_lineage(
        1,
        2,
        &parse(&v1)?,
        &parse(&shortened)?,
        &declared,
    )];
    let anchor = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 10, "endFrameExclusive": 80,
        "referenceFrame": 10, "sceneOffsetFrames": 10, "fps": 30,
        "target": { "type": "frame" }
    });
    let outcome = map_motion_anchor_across_versions(1, 2, &maps, &lineage, &anchor);
    assert_eq!(outcome.state, MappingState::NeedsReview, "{outcome:?}");
    assert_eq!(outcome.reason, Some("clipped_interval"));
    Ok(())
}
