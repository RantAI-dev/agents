//! Pure Motion review-anchor projection between saved versions (§5 version mapping).
//!
//! The original anchor is never mutated. A destination version receives one projection with a
//! state of `exact`, `mapped` or `needs_review` (manual re-pinning is stored by the server).

use std::collections::BTreeMap;

use agents_motion::schema::{Asset, Layer, Scene, Shot, Transition};
use agents_motion::validate_scene;
use agents_motion::{Film, Fonts, ValidateOptions};

use crate::motion_lineage::{VersionLineage, map_shot_interval};
use serde::Deserialize;
use serde_json::{Value, json};

/// Projection state stored with a placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingState {
    Exact,
    Mapped,
    NeedsReview,
    ManuallyPinned,
}

impl MappingState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Mapped => "mapped",
            Self::NeedsReview => "needs_review",
            Self::ManuallyPinned => "manually_pinned",
        }
    }
}

/// Result of mapping one root anchor onto a later version.
#[derive(Debug, Clone, PartialEq)]
pub struct MappingOutcome {
    pub state: MappingState,
    pub anchor: Value,
    pub reason: Option<&'static str>,
}

impl MappingOutcome {
    /// Builds a `needs_review` projection preserving the source anchor.
    #[must_use]
    pub fn needs_review(original: &Value, reason: &'static str) -> Self {
        Self {
            state: MappingState::NeedsReview,
            anchor: original.clone(),
            reason: Some(reason),
        }
    }

    fn review(original: &Value, reason: &'static str) -> Self {
        Self::needs_review(original, reason)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AnchorInput {
    schema: i64,
    scene_id: String,
    start_frame: i64,
    end_frame_exclusive: i64,
    #[serde(default)]
    reference_frame: Option<i64>,
    scene_offset_frames: i64,
    fps: i64,
    target: TargetInput,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TargetInput {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    layer_id: Option<String>,
    #[serde(default)]
    local: Option<[f64; 2]>,
    #[serde(default)]
    stage: Option<[f64; 2]>,
}

#[derive(Debug, Clone)]
pub(crate) enum Target {
    Layer { layer_id: String, local: [f64; 2] },
    Point { stage: [f64; 2] },
    Frame,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedAnchor {
    pub(crate) schema: i64,
    pub(crate) scene_id: String,
    pub(crate) start_frame: i64,
    pub(crate) end_frame_exclusive: i64,
    pub(crate) reference_frame: i64,
    pub(crate) scene_offset_frames: i64,
    pub(crate) fps: i64,
    pub(crate) target: Target,
}

fn finite_pair(pair: [f64; 2]) -> bool {
    pair.iter().all(|value| value.is_finite())
}

fn valid_stage(pair: [f64; 2]) -> bool {
    finite_pair(pair) && pair.iter().all(|value| (0.0..=1.0).contains(value))
}

pub(crate) fn parse_anchor(raw: &Value) -> Option<ParsedAnchor> {
    let input: AnchorInput = serde_json::from_value(raw.clone()).ok()?;
    if input.schema != 1 {
        return None;
    }
    let start = input.start_frame;
    let reference = input.reference_frame.unwrap_or(start);
    if start < 0 || reference < start || input.end_frame_exclusive <= reference {
        return None;
    }
    let target = match input.target.kind.as_str() {
        "layer" => {
            let layer_id = input.target.layer_id.filter(|id| !id.is_empty())?;
            let local = input.target.local?;
            let stage = input.target.stage?;
            if !finite_pair(local) || !valid_stage(stage) {
                return None;
            }
            Target::Layer { layer_id, local }
        }
        "point" => {
            if input.target.layer_id.is_some() || input.target.local.is_some() {
                return None;
            }
            let stage = input.target.stage?;
            if !valid_stage(stage) {
                return None;
            }
            Target::Point { stage }
        }
        "frame" => {
            if input.target.layer_id.is_some()
                || input.target.local.is_some()
                || input.target.stage.is_some()
            {
                return None;
            }
            Target::Frame
        }
        _ => return None,
    };
    Some(ParsedAnchor {
        schema: input.schema,
        scene_id: input.scene_id,
        start_frame: start,
        end_frame_exclusive: input.end_frame_exclusive,
        reference_frame: reference,
        scene_offset_frames: input.scene_offset_frames,
        fps: input.fps,
        target,
    })
}

pub(crate) fn canonical_json(
    anchor: &ParsedAnchor,
    scene_id: &str,
    frames: (i64, i64, i64, i64),
    fps: i64,
    target: Value,
) -> Value {
    let (start, end, reference, scene_offset) = frames;
    json!({
        "schema": anchor.schema,
        "sceneId": scene_id,
        "startFrame": start,
        "endFrameExclusive": end,
        "referenceFrame": reference,
        "sceneOffsetFrames": scene_offset,
        "fps": fps,
        "target": target,
    })
}

pub(crate) fn find_shot<'a>(scene: &'a Scene, id: &str) -> Option<&'a Shot> {
    scene.scenes.iter().find(|shot| shot.id == id)
}

pub(crate) fn find_layer<'a>(shot: &'a Shot, id: &str) -> Option<&'a Layer> {
    shot.layers.iter().find(|layer| layer.id == id)
}

pub(crate) fn ancestors<'a>(shot: &'a Shot, layer: &Layer) -> Vec<&'a Layer> {
    let mut out = Vec::new();
    let mut current = layer.parent.as_deref();
    let mut guard = 0;
    while let Some(parent_id) = current {
        guard += 1;
        if guard > 16 {
            break;
        }
        let Some(parent) = find_layer(shot, parent_id) else {
            break;
        };
        out.push(parent);
        current = parent.parent.as_deref();
    }
    out
}

fn effective_target_id<'a>(shot: &'a Shot, layer: &'a Layer) -> &'a str {
    let mut reported = layer.id.as_str();
    for ancestor in ancestors(shot, layer) {
        if ancestor.layer_type == "group" && ancestor.selects_group() {
            reported = ancestor.id.as_str();
        }
    }
    reported
}

fn layer_is_target(shot: &Shot, layer: &Layer) -> bool {
    if layer.layer_type == "group" {
        if !layer.selects_group() {
            return false;
        }
    } else if !layer.is_selectable() {
        return false;
    }
    effective_target_id(shot, layer) == layer.id
}

fn transition_descriptor(
    scene: &Scene,
    shot_index: usize,
    transition: &Transition,
) -> (String, String, Option<String>, i64) {
    let outgoing = shot_index
        .checked_sub(1)
        .and_then(|index| scene.scenes.get(index))
        .map_or_else(String::new, |shot| shot.id.clone());
    (
        outgoing,
        transition.kind.clone(),
        transition.direction.clone(),
        transition.duration_frames,
    )
}

pub(crate) struct ShotTiming<'a> {
    pub(crate) scene: &'a Scene,
    pub(crate) shot: &'a Shot,
    pub(crate) index: usize,
    pub(crate) start: i64,
    pub(crate) end: i64,
}

pub(crate) fn transition_changed(old: &ShotTiming<'_>, new: &ShotTiming<'_>) -> bool {
    let old_transition = old.shot.transition.as_ref();
    let new_transition = new.shot.transition.as_ref();
    if old_transition.is_none() && new_transition.is_none() {
        return false;
    }
    let old_window = old_transition
        .is_some_and(|transition| old.start < transition.duration_frames && old.end > 0);
    let new_window = new_transition
        .is_some_and(|transition| new.start < transition.duration_frames && new.end > 0);
    if !old_window && !new_window {
        return false;
    }
    let old_desc =
        old_transition.map(|transition| transition_descriptor(old.scene, old.index, transition));
    let new_desc =
        new_transition.map(|transition| transition_descriptor(new.scene, new.index, transition));
    old_desc != new_desc || old_window != new_window
}

pub(crate) fn asset_of<'a>(scene: &'a Scene, layer: &Layer) -> Option<&'a Asset> {
    let id = layer.asset.as_deref()?;
    scene.assets.iter().find(|asset| asset.id == id)
}

pub(crate) type ImageMedia<'a> = (Option<&'a Asset>, Option<&'a [i64]>, Option<&'a str>);

/// Image identity plus the crop/fit that decides what a stage point sees under it.
pub(crate) fn image_media<'a>(
    scene: &'a Scene,
    shot: &'a Shot,
) -> BTreeMap<&'a str, ImageMedia<'a>> {
    shot.layers
        .iter()
        .filter(|layer| layer.layer_type == "image")
        .map(|layer| {
            (
                layer.id.as_str(),
                (
                    asset_of(scene, layer),
                    layer.crop.as_deref(),
                    layer.fit.as_deref(),
                ),
            )
        })
        .collect()
}

pub(crate) fn validate_layer_target(
    film: &Film,
    shot_id: &str,
    frame: i64,
    layer_id: &str,
    local: [f64; 2],
) -> Result<[f64; 2], &'static str> {
    let frame_u32 = u32::try_from(frame).map_err(|_| "frame_invalid")?;
    let scene = film.scene();
    let shot = find_shot(scene, shot_id).ok_or("missing_scene")?;
    if frame < shot.start_frame || frame >= shot.start_frame + shot.duration_frames {
        return Err("frame_outside_shot");
    }
    let layer = find_layer(shot, layer_id).ok_or("missing_layer")?;
    if !layer_is_target(shot, layer) {
        return Err("target_not_selectable");
    }
    if film.transition_at(frame_u32).is_some() {
        return Err("transition_window");
    }
    let pose = film.pose(frame_u32, layer_id).ok_or("missing_layer")?;
    if !pose.visible || pose.effective_opacity <= 0.0 {
        return Err("target_not_visible");
    }
    let computed = film
        .project(frame_u32, layer_id, local)
        .ok_or("project_failed")?;
    if !finite_pair(computed) || !valid_stage(computed) {
        return Err("target_out_of_bounds");
    }
    let expected = effective_target_id(shot, layer);
    let hits = film.hit_test(frame_u32, computed);
    if let Some(first) = hits.first()
        && first.layer_id != expected
    {
        return Err("target_occluded");
    }
    if hits.is_empty() && layer.layer_type != "group" {
        return Err("target_not_hittable");
    }
    Ok(computed)
}

/// Maps a stored anchor from `source_version` to `target_version` using only the durable
/// [`VersionLineage`] chain for those versions. Version equality returns the stored anchor as
/// `exact`; a missing record, deleted shot, undeclared retime or any unprovable projection returns
/// `needs_review` with the source anchor.
#[must_use]
pub fn map_motion_anchor(
    source_version: i32,
    target_version: i32,
    source_scene: &Scene,
    target_scene: &Scene,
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
        return MappingOutcome::review(source_anchor, "invalid_anchor");
    };
    if anchor.fps != source_scene.fps || anchor.fps != target_scene.fps {
        return MappingOutcome::review(source_anchor, "fps_changed");
    }
    let old_matches: Vec<&Shot> = source_scene
        .scenes
        .iter()
        .filter(|shot| shot.id == anchor.scene_id)
        .collect();
    let new_matches: Vec<&Shot> = target_scene
        .scenes
        .iter()
        .filter(|shot| shot.id == anchor.scene_id)
        .collect();
    if old_matches.is_empty() {
        return MappingOutcome::review(source_anchor, "missing_scene");
    }
    if new_matches.is_empty() {
        let deleted = lineage.iter().any(|record| {
            record
                .tombstones
                .iter()
                .any(|tombstone| tombstone.shot_id == anchor.scene_id)
        });
        return MappingOutcome::review(
            source_anchor,
            if deleted {
                "shot_deleted"
            } else {
                "missing_scene"
            },
        );
    }
    if old_matches.len() != 1 || new_matches.len() != 1 {
        return MappingOutcome::review(source_anchor, "ambiguous_scene");
    }
    let Some(old_shot) = old_matches.first().copied() else {
        return MappingOutcome::review(source_anchor, "missing_scene");
    };
    let Some(new_shot) = new_matches.first().copied() else {
        return MappingOutcome::review(source_anchor, "missing_scene");
    };
    if anchor.scene_offset_frames != anchor.reference_frame - old_shot.start_frame {
        return MappingOutcome::review(source_anchor, "invalid_anchor");
    }
    let Some(old_shot_index) = source_scene
        .scenes
        .iter()
        .position(|shot| shot.id == anchor.scene_id)
    else {
        return MappingOutcome::review(source_anchor, "missing_scene");
    };
    let Some(new_shot_index) = target_scene
        .scenes
        .iter()
        .position(|shot| shot.id == anchor.scene_id)
    else {
        return MappingOutcome::review(source_anchor, "missing_scene");
    };
    let old_shot_start = old_shot.start_frame;
    let old_shot_end = old_shot_start.saturating_add(old_shot.duration_frames);
    let old_start_local = anchor.start_frame - old_shot_start;
    let old_end_local = anchor.end_frame_exclusive - old_shot_start;
    let old_ref_local = anchor.reference_frame - old_shot_start;
    if anchor.start_frame < old_shot_start
        || anchor.end_frame_exclusive > old_shot_end
        || old_start_local < 0
        || old_end_local > old_shot.duration_frames
        || old_ref_local < old_start_local
        || old_ref_local >= old_end_local
    {
        return MappingOutcome::review(source_anchor, "invalid_interval");
    }
    let source_interval = [anchor.start_frame, anchor.end_frame_exclusive];
    let mapped_interval = match map_shot_interval(
        source_version,
        target_version,
        source_scene,
        target_scene,
        &anchor.scene_id,
        source_interval,
        lineage,
    ) {
        Ok(interval) => interval,
        Err(reason) => return MappingOutcome::review(source_anchor, reason),
    };
    let [new_start, new_end] = mapped_interval;
    let new_ref = new_start + (anchor.reference_frame - anchor.start_frame);
    let new_start_local = new_start - new_shot.start_frame;
    let new_end_local = new_end - new_shot.start_frame;
    let new_ref_local = new_ref - new_shot.start_frame;
    if new_start_local < 0
        || new_end_local > new_shot.duration_frames
        || new_ref < new_start
        || new_ref >= new_end
        || new_start >= new_end
    {
        return MappingOutcome::review(source_anchor, "clipped_interval");
    }
    let old_timing = ShotTiming {
        scene: source_scene,
        shot: old_shot,
        index: old_shot_index,
        start: old_start_local,
        end: old_end_local,
    };
    let new_timing = ShotTiming {
        scene: target_scene,
        shot: new_shot,
        index: new_shot_index,
        start: new_start_local,
        end: new_end_local,
    };
    if transition_changed(&old_timing, &new_timing) {
        return MappingOutcome::review(source_anchor, "transition_changed");
    }

    let target_json = match &anchor.target {
        Target::Frame => {
            if new_ref < new_start || new_ref >= new_end {
                return MappingOutcome::review(source_anchor, "clipped_interval");
            }
            json!({ "type": "frame" })
        }
        Target::Point { stage } => {
            let old_images = image_media(source_scene, old_shot);
            let new_images = image_media(target_scene, new_shot);
            if old_images != new_images {
                return MappingOutcome::review(source_anchor, "changed_image");
            }
            json!({ "type": "point", "stage": stage })
        }
        Target::Layer { layer_id, local } => {
            let Some(old_layer) = find_layer(old_shot, layer_id) else {
                return MappingOutcome::review(source_anchor, "missing_layer");
            };
            let Some(new_layer) = find_layer(new_shot, layer_id) else {
                return MappingOutcome::review(source_anchor, "missing_layer");
            };
            if old_layer.layer_type != new_layer.layer_type {
                return MappingOutcome::review(source_anchor, "layer_type_changed");
            }
            if old_layer.crop != new_layer.crop || old_layer.fit != new_layer.fit {
                return MappingOutcome::review(source_anchor, "crop_changed");
            }
            if old_layer.parent != new_layer.parent {
                return MappingOutcome::review(source_anchor, "parent_changed");
            }
            let old_ancestors = ancestors(old_shot, old_layer);
            let new_ancestors = ancestors(new_shot, new_layer);
            if old_ancestors.len() != new_ancestors.len() {
                return MappingOutcome::review(source_anchor, "parent_changed");
            }
            for (old_parent, new_parent) in old_ancestors.iter().zip(new_ancestors.iter()) {
                if old_parent.id != new_parent.id {
                    return MappingOutcome::review(source_anchor, "parent_changed");
                }
                if old_parent.clip != new_parent.clip {
                    return MappingOutcome::review(source_anchor, "clip_changed");
                }
                if old_parent.mask != new_parent.mask {
                    return MappingOutcome::review(source_anchor, "mask_changed");
                }
                if old_parent.crop != new_parent.crop || old_parent.fit != new_parent.fit {
                    return MappingOutcome::review(source_anchor, "crop_changed");
                }
            }
            if old_layer.mask != new_layer.mask {
                return MappingOutcome::review(source_anchor, "mask_changed");
            }
            if old_layer.layer_type == "group" && old_layer.clip != new_layer.clip {
                return MappingOutcome::review(source_anchor, "clip_changed");
            }
            if old_layer.layer_type == "image" {
                let old_asset = asset_of(source_scene, old_layer);
                let new_asset = asset_of(target_scene, new_layer);
                if old_asset.is_none() || new_asset.is_none() || old_asset != new_asset {
                    return MappingOutcome::review(source_anchor, "replacement_asset");
                }
            }
            let fonts = Fonts::packaged();
            let target_film =
                Film::prepare(target_scene.clone(), &fonts).map_err(|_| "film_unavailable");
            let Ok(film) = target_film else {
                return MappingOutcome::review(source_anchor, "film_unavailable");
            };
            let computed_stage =
                match validate_layer_target(&film, &anchor.scene_id, new_ref, layer_id, *local) {
                    Ok(stage) => stage,
                    Err(reason) => return MappingOutcome::review(source_anchor, reason),
                };
            json!({
                "type": "layer",
                "layerId": layer_id,
                "local": local,
                "stage": [computed_stage.first().copied().unwrap_or(0.0),
                          computed_stage.get(1).copied().unwrap_or(0.0)],
            })
        }
    };

    let mapped = canonical_json(
        &anchor,
        &anchor.scene_id,
        (new_start, new_end, new_ref, new_ref_local),
        target_scene.fps,
        target_json,
    );
    let original_canonical = {
        let target = match &anchor.target {
            Target::Layer { layer_id, local } => {
                let Some(stage) = raw_target_stage(source_anchor) else {
                    return MappingOutcome::review(source_anchor, "invalid_anchor");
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
        canonical_json(
            &anchor,
            &anchor.scene_id,
            (
                anchor.start_frame,
                anchor.end_frame_exclusive,
                anchor.reference_frame,
                anchor.scene_offset_frames,
            ),
            source_scene.fps,
            target,
        )
    };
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

pub(crate) fn raw_target_stage(raw: &Value) -> Option<[f64; 2]> {
    let input: TargetInput = serde_json::from_value(raw.get("target")?.clone()).ok()?;
    matches!(input.kind.as_str(), "layer" | "point")
        .then_some(input.stage)
        .flatten()
}

/// Validates both scenes then maps the anchor with its lineage chain.
pub fn map_motion_anchor_bytes(
    source_bytes: &[u8],
    target_bytes: &[u8],
    source_version: i32,
    target_version: i32,
    lineage: &[VersionLineage],
    source_anchor: &Value,
) -> Option<MappingOutcome> {
    let options = ValidateOptions { max_schema: 2 };
    let source_scene = validate_scene(source_bytes, options).ok()?;
    let target_scene = validate_scene(target_bytes, options).ok()?;
    Some(map_motion_anchor(
        source_version,
        target_version,
        &source_scene,
        &target_scene,
        lineage,
        source_anchor,
    ))
}
