//! Chain-wide Motion placement mapping: every adjacent saved version and lineage edge is proved
//! before an anchor may be projected onto a later cut (§5). A missing intermediate scene, a
//! changed-and-undone parent/crop, a deleted-and-reused identity, an undeclared retime or an
//! invisible intermediate target all leave the placement in `needs_review`.

use std::collections::BTreeMap;

use agents_motion::schema::{Layer, Scene, Shot};
use agents_motion::{Film, Fonts};
use serde_json::{Value, json};

use crate::motion_lineage::{LINEAGE_SCHEMA, VersionLineage};
use crate::motion_mapping::{
    MappingOutcome, MappingState, ShotTiming, Target, ancestors, asset_of, canonical_json,
    find_layer, image_media, parse_anchor, raw_target_stage, transition_changed,
    validate_layer_target,
};

fn shot_interval(shot: &Shot) -> Option<[i64; 2]> {
    let end = shot.start_frame.checked_add(shot.duration_frames)?;
    Some([shot.start_frame, end])
}

fn layer_survives_edge(
    old_scene: &Scene,
    old_shot: &Shot,
    new_scene: &Scene,
    new_shot: &Shot,
    old_layer: &Layer,
    new_layer: &Layer,
) -> Result<(), &'static str> {
    if old_layer.layer_type != new_layer.layer_type {
        return Err("layer_type_changed");
    }
    if old_layer.crop != new_layer.crop || old_layer.fit != new_layer.fit {
        return Err("crop_changed");
    }
    if old_layer.parent != new_layer.parent {
        return Err("parent_changed");
    }
    let old_ancestors = ancestors(old_shot, old_layer);
    let new_ancestors = ancestors(new_shot, new_layer);
    if old_ancestors.len() != new_ancestors.len() {
        return Err("parent_changed");
    }
    for (old_parent, new_parent) in old_ancestors.iter().zip(new_ancestors.iter()) {
        if old_parent.id != new_parent.id || old_parent.layer_type != new_parent.layer_type {
            return Err("parent_changed");
        }
        if old_parent.clip != new_parent.clip {
            return Err("clip_changed");
        }
        if old_parent.mask != new_parent.mask {
            return Err("mask_changed");
        }
        if old_parent.crop != new_parent.crop || old_parent.fit != new_parent.fit {
            return Err("crop_changed");
        }
    }
    if old_layer.mask != new_layer.mask {
        return Err("mask_changed");
    }
    if old_layer.clip != new_layer.clip {
        return Err("clip_changed");
    }
    if old_layer.layer_type == "image" {
        let old_asset = asset_of(old_scene, old_layer);
        let new_asset = asset_of(new_scene, new_layer);
        if old_asset.is_none() || new_asset.is_none() || old_asset != new_asset {
            return Err("replacement_asset");
        }
    }
    Ok(())
}

/// Maps an anchor across every saved version in `source_version..=target_version`.
///
/// Unlike an endpoint-only projection, this requires the actual stored scene and one explicit
/// adjacent lineage record for every edge, and validates shot/layer/ancestor/crop/media survival
/// and target visibility on every version.
#[must_use]
pub fn map_motion_anchor_across_versions(
    source_version: i32,
    target_version: i32,
    scenes: &BTreeMap<i32, Option<Scene>>,
    lineage: &[VersionLineage],
    source_anchor: &Value,
) -> MappingOutcome {
    if source_version == target_version {
        return MappingOutcome {
            state: MappingState::Exact,
            anchor: source_anchor.clone(),
            reason: None,
        };
    }
    let Some(anchor) = parse_anchor(source_anchor) else {
        return MappingOutcome::needs_review(source_anchor, "invalid_anchor");
    };
    if target_version < source_version {
        return MappingOutcome::needs_review(source_anchor, "missing_lineage");
    }
    let mut ordered: Vec<(i32, &Scene)> = Vec::new();
    let mut version = source_version;
    loop {
        let Some(Some(scene)) = scenes.get(&version) else {
            let reason = if version == source_version {
                "invalid_source_scene"
            } else {
                "missing_scene"
            };
            return MappingOutcome::needs_review(source_anchor, reason);
        };
        if scene.fps != anchor.fps {
            return MappingOutcome::needs_review(source_anchor, "fps_changed");
        }
        ordered.push((version, scene));
        if version == target_version {
            break;
        }
        let Some(next) = version.checked_add(1) else {
            return MappingOutcome::needs_review(source_anchor, "missing_lineage");
        };
        version = next;
    }
    let Some(expected_edges) = usize::try_from(target_version - source_version).ok() else {
        return MappingOutcome::needs_review(source_anchor, "missing_lineage");
    };
    if lineage.len() < expected_edges {
        return MappingOutcome::needs_review(source_anchor, "missing_lineage");
    }
    if lineage.len() > expected_edges {
        return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
    }
    let mut records: Vec<&VersionLineage> = Vec::with_capacity(expected_edges);
    for index in 0..expected_edges {
        let Some(from) = source_version.checked_add(i32::try_from(index).unwrap_or(i32::MAX))
        else {
            return MappingOutcome::needs_review(source_anchor, "missing_lineage");
        };
        let Some(to) = from.checked_add(1) else {
            return MappingOutcome::needs_review(source_anchor, "missing_lineage");
        };
        let mut matching = lineage
            .iter()
            .filter(|record| record.from_version == from && record.to_version == to);
        let Some(record) = matching.next() else {
            return MappingOutcome::needs_review(source_anchor, "missing_lineage");
        };
        if matching.next().is_some() || record.schema != LINEAGE_SCHEMA {
            return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
        }
        records.push(record);
    }
    if records.iter().any(|record| {
        record
            .tombstones
            .iter()
            .any(|tombstone| tombstone.shot_id == anchor.scene_id)
    }) {
        return MappingOutcome::needs_review(source_anchor, "shot_deleted");
    }
    let mut shots: Vec<&Shot> = Vec::with_capacity(ordered.len());
    for (_, scene) in &ordered {
        let matches: Vec<&Shot> = scene
            .scenes
            .iter()
            .filter(|shot| shot.id == anchor.scene_id)
            .collect();
        match matches.as_slice() {
            [] => return MappingOutcome::needs_review(source_anchor, "missing_scene"),
            [shot] => shots.push(*shot),
            _ => return MappingOutcome::needs_review(source_anchor, "ambiguous_scene"),
        }
    }
    let Some(source_shot) = shots.first().copied() else {
        return MappingOutcome::needs_review(source_anchor, "missing_scene");
    };
    let Some([_, source_shot_end]) = shot_interval(source_shot) else {
        return MappingOutcome::needs_review(source_anchor, "invalid_interval");
    };
    let Some(start_local) = anchor.start_frame.checked_sub(source_shot.start_frame) else {
        return MappingOutcome::needs_review(source_anchor, "invalid_interval");
    };
    let Some(end_local) = anchor
        .end_frame_exclusive
        .checked_sub(source_shot.start_frame)
    else {
        return MappingOutcome::needs_review(source_anchor, "invalid_interval");
    };
    let Some(ref_local) = anchor.reference_frame.checked_sub(source_shot.start_frame) else {
        return MappingOutcome::needs_review(source_anchor, "invalid_interval");
    };
    if anchor.start_frame < source_shot.start_frame
        || anchor.end_frame_exclusive > source_shot_end
        || start_local < 0
        || end_local > source_shot.duration_frames
        || ref_local < start_local
        || ref_local >= end_local
        || anchor.scene_offset_frames != anchor.reference_frame - source_shot.start_frame
    {
        return MappingOutcome::needs_review(source_anchor, "invalid_interval");
    }
    for (index, record) in records.iter().enumerate() {
        let Some((_, old_scene)) = ordered.get(index) else {
            return MappingOutcome::needs_review(source_anchor, "missing_scene");
        };
        let Some((_, new_scene)) = ordered.get(index + 1) else {
            return MappingOutcome::needs_review(source_anchor, "missing_scene");
        };
        let Some(old_shot) = shots.get(index).copied() else {
            return MappingOutcome::needs_review(source_anchor, "missing_scene");
        };
        let Some(new_shot) = shots.get(index + 1).copied() else {
            return MappingOutcome::needs_review(source_anchor, "missing_scene");
        };
        let Some(old_interval) = shot_interval(old_shot) else {
            return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
        };
        let Some([new_shot_start, new_shot_end]) = shot_interval(new_shot) else {
            return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
        };
        let new_interval = [new_shot_start, new_shot_end];
        let mut entries = record
            .shots
            .iter()
            .filter(|entry| entry.shot_id == anchor.scene_id);
        let Some(entry) = entries.next() else {
            return MappingOutcome::needs_review(source_anchor, "missing_lineage");
        };
        if entries.next().is_some() || entry.old != old_interval || entry.new != new_interval {
            return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
        }
        let actual_retimed = old_shot.duration_frames != new_shot.duration_frames;
        if entry.retimed != actual_retimed {
            return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
        }
        if actual_retimed && !entry.retimed_by_set_shot_duration {
            return MappingOutcome::needs_review(source_anchor, "retime_undeclared");
        }
        if !actual_retimed && entry.retimed_by_set_shot_duration {
            return MappingOutcome::needs_review(source_anchor, "lineage_mismatch");
        }
        let Some(next_start) = new_shot.start_frame.checked_add(start_local) else {
            return MappingOutcome::needs_review(source_anchor, "clipped_interval");
        };
        let Some(next_end) = new_shot.start_frame.checked_add(end_local) else {
            return MappingOutcome::needs_review(source_anchor, "clipped_interval");
        };
        let Some(next_ref) = new_shot.start_frame.checked_add(ref_local) else {
            return MappingOutcome::needs_review(source_anchor, "clipped_interval");
        };
        if start_local < 0
            || end_local > new_shot.duration_frames
            || next_start < new_shot_start
            || next_end > new_shot_end
            || next_start >= next_end
            || next_ref < next_start
            || next_ref >= next_end
        {
            return MappingOutcome::needs_review(source_anchor, "clipped_interval");
        }
        let Some(old_shot_index) = old_scene
            .scenes
            .iter()
            .position(|shot| shot.id == anchor.scene_id)
        else {
            return MappingOutcome::needs_review(source_anchor, "missing_scene");
        };
        let Some(new_shot_index) = new_scene
            .scenes
            .iter()
            .position(|shot| shot.id == anchor.scene_id)
        else {
            return MappingOutcome::needs_review(source_anchor, "missing_scene");
        };
        let old_timing = ShotTiming {
            scene: old_scene,
            shot: old_shot,
            index: old_shot_index,
            start: start_local,
            end: end_local,
        };
        let new_timing = ShotTiming {
            scene: new_scene,
            shot: new_shot,
            index: new_shot_index,
            start: start_local,
            end: end_local,
        };
        if transition_changed(&old_timing, &new_timing) {
            return MappingOutcome::needs_review(source_anchor, "transition_changed");
        }
        match &anchor.target {
            Target::Layer { layer_id, .. } => {
                let Some(old_layer) = find_layer(old_shot, layer_id) else {
                    return MappingOutcome::needs_review(source_anchor, "missing_layer");
                };
                let Some(new_layer) = find_layer(new_shot, layer_id) else {
                    return MappingOutcome::needs_review(source_anchor, "missing_layer");
                };
                if let Err(reason) = layer_survives_edge(
                    old_scene, old_shot, new_scene, new_shot, old_layer, new_layer,
                ) {
                    return MappingOutcome::needs_review(source_anchor, reason);
                }
            }
            Target::Point { .. } => {
                if image_media(old_scene, old_shot) != image_media(new_scene, new_shot) {
                    return MappingOutcome::needs_review(source_anchor, "changed_image");
                }
            }
            Target::Frame => {}
        }
    }
    let mut final_stage: Option<[f64; 2]> = None;
    if let Target::Layer { layer_id, local } = &anchor.target {
        let fonts = Fonts::packaged();
        for (index, (_, scene)) in ordered.iter().enumerate() {
            let Some(shot) = shots.get(index).copied() else {
                return MappingOutcome::needs_review(source_anchor, "missing_scene");
            };
            let Some(frame) = shot.start_frame.checked_add(ref_local) else {
                return MappingOutcome::needs_review(source_anchor, "clipped_interval");
            };
            let film = match Film::prepare((*scene).clone(), &fonts) {
                Ok(film) => film,
                Err(_) => return MappingOutcome::needs_review(source_anchor, "film_unavailable"),
            };
            match validate_layer_target(&film, &anchor.scene_id, frame, layer_id, *local) {
                Ok(stage) => {
                    if index + 1 == ordered.len() {
                        final_stage = Some(stage);
                    }
                }
                Err(reason) => return MappingOutcome::needs_review(source_anchor, reason),
            }
        }
    }
    let Some(target_shot) = shots.last().copied() else {
        return MappingOutcome::needs_review(source_anchor, "missing_scene");
    };
    let Some(new_start) = target_shot.start_frame.checked_add(start_local) else {
        return MappingOutcome::needs_review(source_anchor, "clipped_interval");
    };
    let Some(new_end) = target_shot.start_frame.checked_add(end_local) else {
        return MappingOutcome::needs_review(source_anchor, "clipped_interval");
    };
    let Some(new_ref) = target_shot.start_frame.checked_add(ref_local) else {
        return MappingOutcome::needs_review(source_anchor, "clipped_interval");
    };
    let target_json = match &anchor.target {
        Target::Frame => json!({ "type": "frame" }),
        Target::Point { stage } => json!({ "type": "point", "stage": stage }),
        Target::Layer { layer_id, local } => {
            let Some(stage) = final_stage else {
                return MappingOutcome::needs_review(source_anchor, "film_unavailable");
            };
            let Some(x) = stage.first().copied() else {
                return MappingOutcome::needs_review(source_anchor, "project_failed");
            };
            let Some(y) = stage.get(1).copied() else {
                return MappingOutcome::needs_review(source_anchor, "project_failed");
            };
            json!({
                "type": "layer",
                "layerId": layer_id,
                "local": local,
                "stage": [x, y],
            })
        }
    };
    let Some(target_scene) = ordered.last().map(|(_, scene)| *scene) else {
        return MappingOutcome::needs_review(source_anchor, "missing_scene");
    };
    let Some(source_scene) = ordered.first().map(|(_, scene)| *scene) else {
        return MappingOutcome::needs_review(source_anchor, "missing_scene");
    };
    let mapped = canonical_json(
        &anchor,
        &anchor.scene_id,
        (new_start, new_end, new_ref, ref_local),
        target_scene.fps,
        target_json,
    );
    let original_target = match &anchor.target {
        Target::Layer { layer_id, local } => {
            let Some(stage) = raw_target_stage(source_anchor) else {
                return MappingOutcome::needs_review(source_anchor, "invalid_anchor");
            };
            json!({
                "type": "layer",
                "layerId": layer_id,
                "local": local,
                "stage": stage,
            })
        }
        Target::Point { stage } => json!({ "type": "point", "stage": stage }),
        Target::Frame => json!({ "type": "frame" }),
    };
    let original_canonical = canonical_json(
        &anchor,
        &anchor.scene_id,
        (
            anchor.start_frame,
            anchor.end_frame_exclusive,
            anchor.reference_frame,
            anchor.scene_offset_frames,
        ),
        source_scene.fps,
        original_target,
    );
    MappingOutcome {
        state: if mapped == original_canonical {
            MappingState::Exact
        } else {
            MappingState::Mapped
        },
        anchor: mapped,
        reason: None,
    }
}
