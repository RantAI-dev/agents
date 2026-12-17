//! Edit-operation allowlist and application (§11.14).

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::fonts::Fonts;
use crate::operation_schema::{REPLACE_KEYS_PROPERTIES, REPLACE_UNIT_PROPERTIES};
use crate::schema::{
    Animate, Asset, Key, Keys, Mask, MotionError, Paint, Radius, Scene, Shadow, Stroke, Transition,
    UnitKeys, ValidateOptions, validate_scene,
};

/// One edit operation as a JSON object (`op` plus allowlisted fields).
#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    pub fields: BTreeMap<String, Value>,
}

impl Operation {
    /// Operation name.
    #[must_use]
    pub fn op(&self) -> &str {
        self.fields.get("op").and_then(Value::as_str).unwrap_or("")
    }

    /// Whether a field is present in the operation object.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.fields.contains_key(key)
    }

    /// Read a raw field.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.get(key)
    }
}

impl Serialize for Operation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.fields.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Operation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = BTreeMap::<String, Value>::deserialize(deserializer)?;
        Ok(Self { fields })
    }
}

/// One operation's declared affected frames and identities.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Affected {
    pub operation: usize,
    pub scene_id: Option<String>,
    pub layer_ids: Vec<String>,
    pub frames: Vec<[i64; 2]>,
}

/// Result of applying an operation list to a scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    pub scene: Scene,
    pub affected: Vec<Affected>,
}

fn checked_frame_add(
    value: i64,
    delta: i64,
    index: usize,
    code: &'static str,
    field: &'static str,
) -> Result<i64, MotionError> {
    value
        .checked_add(delta)
        .ok_or_else(|| err_detail(index, code, field))
}

fn checked_frame_sub(
    value: i64,
    delta: i64,
    index: usize,
    code: &'static str,
    field: &'static str,
) -> Result<i64, MotionError> {
    value
        .checked_sub(delta)
        .ok_or_else(|| err_detail(index, code, field))
}

fn err(index: usize, code: &'static str) -> MotionError {
    MotionError::new(code, format!("/operations/{index}"))
}

fn err_detail(index: usize, code: &'static str, detail: impl Into<String>) -> MotionError {
    let detail = detail.into();
    let safe: String = detail
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        .take(64)
        .collect();
    MotionError::new(code, format!("/operations/{index}")).with_detail(safe)
}

fn require_str(op: &Operation, key: &str, index: usize) -> Result<String, MotionError> {
    op.get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| err_detail(index, "unknown_field", key))
}

fn require_value<'a>(op: &'a Operation, key: &str, index: usize) -> Result<&'a Value, MotionError> {
    op.get(key)
        .ok_or_else(|| err_detail(index, "unknown_field", key))
}

fn parse_value<T: DeserializeOwned>(
    op: &Operation,
    key: &str,
    index: usize,
    code: &'static str,
) -> Result<T, MotionError> {
    let value = require_value(op, key, index)?;
    serde_json::from_value::<T>(value.clone()).map_err(|_| err_detail(index, code, key))
}

fn find_scene_index(scene: &Scene, scene_id: &str, index: usize) -> Result<usize, MotionError> {
    scene
        .scenes
        .iter()
        .position(|shot| shot.id == scene_id)
        .ok_or_else(|| err_detail(index, "invalid_id", "sceneId"))
}

fn find_layer(
    scene: &Scene,
    scene_id: &str,
    layer_id: &str,
    index: usize,
) -> Result<(usize, usize), MotionError> {
    let shot_index = find_scene_index(scene, scene_id, index)?;
    let layer_index = scene
        .scenes
        .get(shot_index)
        .and_then(|shot| shot.layers.iter().position(|layer| layer.id == layer_id))
        .ok_or_else(|| err_detail(index, "invalid_id", "layerId"))?;
    Ok((shot_index, layer_index))
}

fn descendant_indices(shot: &crate::schema::Shot, root_index: usize) -> Vec<usize> {
    let mut out = vec![root_index];
    let mut changed = true;
    while changed {
        changed = false;
        for (index, layer) in shot.layers.iter().enumerate() {
            if out.contains(&index) {
                continue;
            }
            if let Some(parent) = layer.parent.as_deref() {
                let parent_in = out.iter().any(|candidate| {
                    shot.layers
                        .get(*candidate)
                        .is_some_and(|candidate_layer| candidate_layer.id == parent)
                });
                if parent_in {
                    out.push(index);
                    changed = true;
                }
            }
        }
    }
    out.sort_unstable();
    out
}

fn layer_interval(scene: &Scene, shot_index: usize, layer_indices: &[usize]) -> Vec<[i64; 2]> {
    let Some(shot) = scene.scenes.get(shot_index) else {
        return Vec::new();
    };
    let mut frames: Vec<[i64; 2]> = Vec::new();
    for index in layer_indices {
        if let Some(layer) = shot.layers.get(*index) {
            let range = [
                shot.start_frame.saturating_add(layer.in_frame),
                shot.start_frame.saturating_add(layer.out_frame_exclusive),
            ];
            if !frames.contains(&range) {
                frames.push(range);
            }
        }
    }
    frames
}

enum FrameSource {
    Layers(Vec<String>),
    ShotWindow { scene_id: String, length: i64 },
    FromShotToEnd { scene_id: String },
}

/// Recomputes an operation's affected frames on the candidate's FINAL timeline after every
/// `setShotDuration` ripple has been applied.
fn final_frames(scene: &Scene, source: &FrameSource) -> Vec<[i64; 2]> {
    match source {
        FrameSource::Layers(layer_ids) => {
            let mut frames: Vec<[i64; 2]> = Vec::new();
            for shot in &scene.scenes {
                for layer in &shot.layers {
                    if !layer_ids.iter().any(|id| id == &layer.id) {
                        continue;
                    }
                    let range = [
                        shot.start_frame.saturating_add(layer.in_frame),
                        shot.start_frame.saturating_add(layer.out_frame_exclusive),
                    ];
                    if !frames.contains(&range) {
                        frames.push(range);
                    }
                }
            }
            frames
        }
        FrameSource::ShotWindow { scene_id, length } => scene
            .scenes
            .iter()
            .find(|shot| &shot.id == scene_id)
            .map(|shot| {
                let end = shot.start_frame.saturating_add(*length);
                vec![[shot.start_frame, end]]
            })
            .unwrap_or_default(),
        FrameSource::FromShotToEnd { scene_id } => scene
            .scenes
            .iter()
            .find(|shot| &shot.id == scene_id)
            .map(|shot| vec![[shot.start_frame, scene.duration_frames]])
            .unwrap_or_default(),
    }
}

fn layer_ids(scene: &Scene, shot_index: usize, layer_indices: &[usize]) -> Vec<String> {
    let Some(shot) = scene.scenes.get(shot_index) else {
        return Vec::new();
    };
    layer_indices
        .iter()
        .filter_map(|index| shot.layers.get(*index).map(|layer| layer.id.clone()))
        .collect()
}

fn validate_result(scene: &Scene, index: usize) -> Result<(), MotionError> {
    let bytes =
        serde_json::to_vec(scene).map_err(|_| err_detail(index, "unknown_field", "scene"))?;
    validate_scene(&bytes, ValidateOptions { max_schema: 2 })
        .map(|_| ())
        .map_err(|error| {
            let detail = error
                .path()
                .rsplit('/')
                .next()
                .filter(|segment| !segment.is_empty())
                .unwrap_or("scene");
            err_detail(index, error.code(), detail)
        })
}

fn set_style(
    scene: &mut Scene,
    op: &Operation,
    index: usize,
    scene_id: &str,
    layer_id: &str,
) -> Result<(usize, usize), MotionError> {
    let (shot_index, layer_index) = find_layer(scene, scene_id, layer_id, index)?;
    let property = require_str(op, "property", index)?;
    let value = require_value(op, "value", index)?.clone();
    let Some(shot) = scene.scenes.get_mut(shot_index) else {
        return Err(err(index, "invalid_id"));
    };
    let Some(layer) = shot.layers.get_mut(layer_index) else {
        return Err(err(index, "invalid_id"));
    };
    let layer_type = layer.layer_type.as_str();
    match (layer_type, property.as_str()) {
        ("text", "style.font") => {
            let font: String = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "unknown_field", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.font = font;
            Ok((shot_index, layer_index))
        }
        ("text", "style.size") => {
            let size: f64 = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_text", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.size = size;
            Ok((shot_index, layer_index))
        }
        ("text", "style.weight") => {
            let weight: f64 = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_text", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.weight = weight;
            Ok((shot_index, layer_index))
        }
        ("text", "style.fill") => {
            let fill: Paint = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_color", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.fill = fill;
            Ok((shot_index, layer_index))
        }
        ("text", "style.align") => {
            let align: String = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "unknown_field", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.align = Some(align);
            Ok((shot_index, layer_index))
        }
        ("text", "style.lineHeight") => {
            let v: f64 = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_text", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.line_height = Some(v);
            Ok((shot_index, layer_index))
        }
        ("text", "style.letterSpacing") => {
            let v: f64 = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_text", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.letter_spacing = Some(v);
            Ok((shot_index, layer_index))
        }
        ("text", "style.wrapWidth") => {
            let v: f64 = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_text", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.wrap_width = Some(v);
            Ok((shot_index, layer_index))
        }
        ("text", "style.maxLines") => {
            let v: u32 = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_text", "value"))?;
            let style = layer
                .style
                .as_mut()
                .ok_or_else(|| err_detail(index, "unknown_field", "property"))?;
            style.max_lines = Some(v);
            Ok((shot_index, layer_index))
        }
        ("shape", "fill") => {
            let fill: Paint = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_color", "value"))?;
            layer.fill = Some(fill);
            Ok((shot_index, layer_index))
        }
        ("shape", "stroke") => {
            let stroke: Option<Stroke> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_stroke", "value"))?;
            layer.stroke = stroke;
            Ok((shot_index, layer_index))
        }
        ("shape", "radius") => {
            let radius: Option<Radius> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_radius", "value"))?;
            layer.radius = radius;
            Ok((shot_index, layer_index))
        }
        ("image", "fit") => {
            let fit: String = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_image", "value"))?;
            layer.fit = Some(fit);
            Ok((shot_index, layer_index))
        }
        ("image", "crop") => {
            let crop: Option<Vec<i64>> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_image", "value"))?;
            layer.crop = crop;
            Ok((shot_index, layer_index))
        }
        ("image", "radius") => {
            let radius: Option<Radius> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_radius", "value"))?;
            layer.radius = radius;
            Ok((shot_index, layer_index))
        }
        (_, "blend") => {
            let blend: Option<String> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "unknown_blend", "value"))?;
            layer.blend = blend;
            Ok((shot_index, layer_index))
        }
        (_, "shadow") => {
            let shadow: Option<Shadow> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "invalid_effect", "value"))?;
            layer.shadow = shadow;
            Ok((shot_index, layer_index))
        }
        ("group", "clip") => {
            let clip: Option<bool> = serde_json::from_value(value)
                .map_err(|_| err_detail(index, "unknown_field", "value"))?;
            layer.clip = clip;
            Ok((shot_index, layer_index))
        }
        _ => Err(err_detail(index, "unknown_property", property.as_str())),
    }
}

/// Validate and apply operations in order (§11.14).
///
/// # Errors
/// Returns the first failing operation's code with an `/operations/<index>` pointer.
pub fn apply_operations(
    scene: &Scene,
    ops: &[Operation],
    fonts: &Fonts,
) -> Result<Applied, MotionError> {
    let _ = fonts;
    let mut current = scene.clone();
    let mut affected = Vec::with_capacity(ops.len());
    let mut sources = Vec::with_capacity(ops.len());
    for (index, op) in ops.iter().enumerate() {
        let name = op.op();
        let mut transition_span: Option<i64> = None;
        let mut entry = Affected {
            operation: index,
            scene_id: None,
            layer_ids: Vec::new(),
            frames: Vec::new(),
        };
        match name {
            "replaceText" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                let text = require_str(op, "text", index)?;
                let (shot_index, layer_index) = find_layer(&current, &scene_id, &layer_id, index)?;
                let layer = current
                    .scenes
                    .get_mut(shot_index)
                    .and_then(|shot| shot.layers.get_mut(layer_index))
                    .ok_or_else(|| err(index, "invalid_id"))?;
                if layer.layer_type != "text" {
                    return Err(err_detail(index, "unknown_field", "layerId"));
                }
                layer.text = Some(text);
                entry.scene_id = Some(scene_id);
                entry.layer_ids = vec![layer_id];
                entry.frames = layer_interval(&current, shot_index, &[layer_index]);
            }
            "replaceKeys" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                let property = require_str(op, "property", index)?;
                if !REPLACE_KEYS_PROPERTIES.contains(&property.as_str()) {
                    return Err(err_detail(index, "unknown_property", property));
                }
                let keys: Vec<Key> = parse_value(op, "keys", index, "unknown_field")?;
                let (shot_index, layer_index) = find_layer(&current, &scene_id, &layer_id, index)?;
                let layer = current
                    .scenes
                    .get_mut(shot_index)
                    .and_then(|shot| shot.layers.get_mut(layer_index))
                    .ok_or_else(|| err(index, "invalid_id"))?;
                let target = layer.keys.get_or_insert_with(Keys::default);
                match property.as_str() {
                    "translateX" => target.translate_x = Some(keys),
                    "translateY" => target.translate_y = Some(keys),
                    "scaleX" => target.scale_x = Some(keys),
                    "scaleY" => target.scale_y = Some(keys),
                    "rotation" => target.rotation = Some(keys),
                    "opacity" => target.opacity = Some(keys),
                    _ => target.blur = Some(keys),
                }
                let indices = current
                    .scenes
                    .get(shot_index)
                    .map(|shot| descendant_indices(shot, layer_index))
                    .unwrap_or_default();
                entry.scene_id = Some(scene_id);
                entry.layer_ids = layer_ids(&current, shot_index, &indices);
                entry.frames = layer_interval(&current, shot_index, &indices);
            }
            "setStyle" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                let (shot_index, layer_index) =
                    set_style(&mut current, op, index, &scene_id, &layer_id)?;
                let indices = current
                    .scenes
                    .get(shot_index)
                    .map(|shot| {
                        let layer = shot.layers.get(layer_index);
                        if layer.is_some_and(|l| l.layer_type == "group") {
                            descendant_indices(shot, layer_index)
                        } else {
                            vec![layer_index]
                        }
                    })
                    .unwrap_or_default();
                entry.scene_id = Some(scene_id);
                entry.layer_ids = layer_ids(&current, shot_index, &indices);
                entry.frames = layer_interval(&current, shot_index, &indices);
            }
            "replaceUnitKeys" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                let property = require_str(op, "property", index)?;
                if !REPLACE_UNIT_PROPERTIES.contains(&property.as_str()) {
                    return Err(err_detail(index, "unknown_property", property));
                }
                let keys: Vec<Key> = parse_value(op, "keys", index, "unknown_field")?;
                let (shot_index, layer_index) = find_layer(&current, &scene_id, &layer_id, index)?;
                let layer = current
                    .scenes
                    .get_mut(shot_index)
                    .and_then(|shot| shot.layers.get_mut(layer_index))
                    .ok_or_else(|| err(index, "invalid_id"))?;
                if layer.layer_type != "text" {
                    return Err(err_detail(index, "unknown_property", "layerId"));
                }
                let animate = layer.animate.get_or_insert_with(|| Animate {
                    by: "character".to_owned(),
                    stagger: 0,
                    order: None,
                    keys: UnitKeys::default(),
                });
                match property.as_str() {
                    "translateX" => animate.keys.translate_x = Some(keys),
                    "translateY" => animate.keys.translate_y = Some(keys),
                    "scale" => animate.keys.scale = Some(keys),
                    "rotation" => animate.keys.rotation = Some(keys),
                    _ => animate.keys.opacity = Some(keys),
                }
                entry.scene_id = Some(scene_id);
                entry.layer_ids = vec![layer_id];
                entry.frames = layer_interval(&current, shot_index, &[layer_index]);
            }
            "setTextAnimation" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                if !op.has("animate") {
                    return Err(err_detail(index, "unknown_field", "animate"));
                }
                let value = require_value(op, "animate", index)?.clone();
                let (shot_index, layer_index) = find_layer(&current, &scene_id, &layer_id, index)?;
                let layer = current
                    .scenes
                    .get_mut(shot_index)
                    .and_then(|shot| shot.layers.get_mut(layer_index))
                    .ok_or_else(|| err(index, "invalid_id"))?;
                if layer.layer_type != "text" {
                    return Err(err_detail(index, "unknown_field", "layerId"));
                }
                layer.animate = if value.is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value::<Animate>(value)
                            .map_err(|_| err_detail(index, "invalid_text_animation", "animate"))?,
                    )
                };
                entry.scene_id = Some(scene_id);
                entry.layer_ids = vec![layer_id];
                entry.frames = layer_interval(&current, shot_index, &[layer_index]);
            }
            "setMask" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                if !op.has("mask") {
                    return Err(err_detail(index, "unknown_field", "mask"));
                }
                let value = require_value(op, "mask", index)?.clone();
                let (shot_index, layer_index) = find_layer(&current, &scene_id, &layer_id, index)?;
                let layer = current
                    .scenes
                    .get_mut(shot_index)
                    .and_then(|shot| shot.layers.get_mut(layer_index))
                    .ok_or_else(|| err(index, "invalid_id"))?;
                layer.mask = if value.is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value::<Mask>(value)
                            .map_err(|_| err_detail(index, "invalid_mask", "mask"))?,
                    )
                };
                entry.scene_id = Some(scene_id);
                entry.layer_ids = vec![layer_id];
                entry.frames = layer_interval(&current, shot_index, &[layer_index]);
            }
            "setTransition" => {
                let scene_id = require_str(op, "sceneId", index)?;
                if !op.has("transition") {
                    return Err(err_detail(index, "unknown_field", "transition"));
                }
                let value = require_value(op, "transition", index)?.clone();
                let shot_index = find_scene_index(&current, &scene_id, index)?;
                if shot_index == 0 {
                    return Err(err_detail(index, "invalid_transition", "sceneId"));
                }
                let new_transition = if value.is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value::<Transition>(value)
                            .map_err(|_| err_detail(index, "invalid_transition", "transition"))?,
                    )
                };
                let Some(shot) = current.scenes.get_mut(shot_index) else {
                    return Err(err(index, "invalid_id"));
                };
                let shot_duration = shot.duration_frames;
                if let Some(transition) = &new_transition {
                    let max_duration = shot_duration.clamp(1, 60);
                    if !(1..=max_duration).contains(&transition.duration_frames) {
                        return Err(err_detail(index, "invalid_transition", "durationFrames"));
                    }
                }
                let old_duration = shot
                    .transition
                    .as_ref()
                    .map_or(0, |transition| transition.duration_frames);
                let new_duration = new_transition
                    .as_ref()
                    .map_or(0, |transition| transition.duration_frames);
                let start = shot.start_frame;
                let end = checked_frame_add(
                    start,
                    old_duration.max(new_duration),
                    index,
                    "invalid_transition",
                    "durationFrames",
                )?;
                shot.transition = new_transition;
                entry.scene_id = Some(scene_id);
                transition_span = Some(old_duration.max(new_duration));
                entry.frames = vec![[start, end]];
            }
            "setParent" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let layer_id = require_str(op, "layerId", index)?;
                if !op.has("parent") {
                    return Err(err_detail(index, "unknown_field", "parent"));
                }
                let value = require_value(op, "parent", index)?.clone();
                let (shot_index, layer_index) = find_layer(&current, &scene_id, &layer_id, index)?;
                let parent = if value.is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value::<String>(value)
                            .map_err(|_| err_detail(index, "invalid_parent", "parent"))?,
                    )
                };
                let layer = current
                    .scenes
                    .get_mut(shot_index)
                    .and_then(|shot| shot.layers.get_mut(layer_index))
                    .ok_or_else(|| err(index, "invalid_id"))?;
                layer.parent = parent;
                let indices = current
                    .scenes
                    .get(shot_index)
                    .map(|shot| descendant_indices(shot, layer_index))
                    .unwrap_or_default();
                entry.scene_id = Some(scene_id);
                entry.layer_ids = layer_ids(&current, shot_index, &indices);
                entry.frames = layer_interval(&current, shot_index, &indices);
            }
            "replaceApprovedAsset" => {
                let asset_id = require_str(op, "assetId", index)?;
                let file_id = require_str(op, "fileId", index)?;
                let hash = require_str(op, "hash", index)?;
                let mime = require_str(op, "mime", index)?;
                let bytes: u64 = parse_value(op, "bytes", index, "asset_unsupported")?;
                let width: u32 = parse_value(op, "width", index, "asset_unsupported")?;
                let height: u32 = parse_value(op, "height", index, "asset_unsupported")?;
                let Some(asset_index) =
                    current.assets.iter().position(|asset| asset.id == asset_id)
                else {
                    return Err(err_detail(index, "invalid_id", "assetId"));
                };
                if let Some(asset) = current.assets.get_mut(asset_index) {
                    *asset = Asset {
                        id: asset_id.clone(),
                        file_id,
                        hash,
                        mime,
                        bytes,
                        width,
                        height,
                    };
                }
                let mut frames = Vec::new();
                let mut layers = Vec::new();
                for shot in &current.scenes {
                    for layer in &shot.layers {
                        if layer.asset.as_deref() == Some(asset_id.as_str()) {
                            layers.push(layer.id.clone());
                            let start = checked_frame_add(
                                shot.start_frame,
                                layer.in_frame,
                                index,
                                "duration_out_of_range",
                                "assetId",
                            )?;
                            let end = checked_frame_add(
                                shot.start_frame,
                                layer.out_frame_exclusive,
                                index,
                                "duration_out_of_range",
                                "assetId",
                            )?;
                            let range = [start, end];
                            if !frames.contains(&range) {
                                frames.push(range);
                            }
                        }
                    }
                }
                entry.layer_ids = layers;
                entry.frames = frames;
            }
            "setShotDuration" => {
                let scene_id = require_str(op, "sceneId", index)?;
                let duration: i64 =
                    parse_value(op, "durationFrames", index, "duration_out_of_range")?;
                let shot_index = find_scene_index(&current, &scene_id, index)?;
                let Some(old_duration) = current.scenes.get(shot_index).map(|s| s.duration_frames)
                else {
                    return Err(err(index, "invalid_id"));
                };
                let delta = checked_frame_sub(
                    duration,
                    old_duration,
                    index,
                    "duration_out_of_range",
                    "durationFrames",
                )?;
                let mut shifted = Vec::with_capacity(
                    current
                        .scenes
                        .len()
                        .saturating_sub(shot_index.saturating_add(1)),
                );
                for later in current.scenes.iter().skip(shot_index.saturating_add(1)) {
                    shifted.push(checked_frame_add(
                        later.start_frame,
                        delta,
                        index,
                        "duration_out_of_range",
                        "durationFrames",
                    )?);
                }
                let total = checked_frame_add(
                    current.duration_frames,
                    delta,
                    index,
                    "duration_out_of_range",
                    "durationFrames",
                )?;
                if let Some(shot) = current.scenes.get_mut(shot_index) {
                    shot.duration_frames = duration;
                }
                for (later, next) in current
                    .scenes
                    .iter_mut()
                    .skip(shot_index.saturating_add(1))
                    .zip(shifted)
                {
                    later.start_frame = next;
                }
                current.duration_frames = total;
                let start = current
                    .scenes
                    .get(shot_index)
                    .map_or(0, |shot| shot.start_frame);
                entry.scene_id = Some(scene_id);
                entry.frames = vec![[start, current.duration_frames]];
            }
            _ => return Err(err_detail(index, "unknown_operation", name)),
        }
        validate_result(&current, index)?;
        let scene_id = entry.scene_id.clone().unwrap_or_default();
        let source = match name {
            "setTransition" => FrameSource::ShotWindow {
                scene_id,
                length: transition_span.unwrap_or(0),
            },
            "setShotDuration" => FrameSource::FromShotToEnd { scene_id },
            _ => FrameSource::Layers(entry.layer_ids.clone()),
        };
        sources.push(source);
        affected.push(entry);
    }
    for (entry, source) in affected.iter_mut().zip(sources.iter()) {
        entry.frames = final_frames(&current, source);
    }
    Ok(Applied {
        scene: current,
        affected,
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "unit tests assert fixed checked-arithmetic bounds"
    )]
    use super::*;

    #[test]
    fn checked_frame_operands_reject_overflow_before_arithmetic() {
        let err = checked_frame_add(i64::MAX, 1, 0, "duration_out_of_range", "durationFrames")
            .expect_err("overflow must fail");
        assert_eq!(err.code(), "duration_out_of_range");
        assert_eq!(err.detail(), Some("durationFrames"));
        let err = checked_frame_sub(i64::MIN, 1, 0, "duration_out_of_range", "durationFrames")
            .expect_err("underflow must fail");
        assert_eq!(err.code(), "duration_out_of_range");
        assert_eq!(
            checked_frame_add(10, 5, 0, "invalid_transition", "x"),
            Ok(15)
        );
        assert_eq!(
            checked_frame_sub(10, 5, 0, "invalid_transition", "x"),
            Ok(5)
        );
    }
}
