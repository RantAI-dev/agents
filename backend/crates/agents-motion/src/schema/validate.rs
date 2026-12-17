//! Structural and semantic validation for Motion scene schema 1 and 2.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde_json::{Map, Value};

use super::types::*;
use super::validate_fields::{
    is_color, validate_blend, validate_image, validate_mask_shape, validate_shadow, validate_shape,
};
use super::validate_text::{validate_ease, validate_keys, validate_text};

pub const MAX_SCENE_BYTES: usize = 512 * 1024;
const MAX_SCENES: usize = 24;
const MAX_LAYERS: usize = 200;
pub(super) const MAX_KEYS_PER_PROPERTY: usize = 128;
pub(super) const MAX_PATH_BYTES: usize = 8 * 1024;
const MAX_COMPRESSED_ASSET_BYTES: u64 = 50 * 1024 * 1024;
const MAX_DECODED_STILL_PIXELS: u64 = 16_000_000;
/// Aggregate decoded still budget (4 x 16 MP = 256 MiB RGBA8) checked before fetching or rendering.
const MAX_TOTAL_DECODED_PIXELS: u64 = 64_000_000;
const MIN_DURATION_FRAMES: i64 = 90;
const MAX_DURATION_FRAMES: i64 = 1_800;
const SUPPORTED_FPS: i64 = 30;
pub(super) const PATH_CHARS: &str = "MLHVCSQTAZmlhvcsqtaz";
pub(super) const BLEND_MODES: &[&str] = &[
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "colorDodge",
    "colorBurn",
    "hardLight",
    "softLight",
    "difference",
    "exclusion",
];

/// Validation options; the server passes `MOTION_MAX_SCHEMA` (default 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidateOptions {
    pub max_schema: u8,
}

impl Default for ValidateOptions {
    fn default() -> Self {
        Self { max_schema: 1 }
    }
}

/// One scene validation failure with its stable code and JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionError {
    code: &'static str,
    path: String,
    detail: Option<String>,
}

impl MotionError {
    pub(crate) fn new(code: &'static str, path: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            detail: None,
        }
    }

    pub(crate) fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Stable lower_snake_case code from `docs/specs/prism-motion.md` §12.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    /// RFC 6901 JSON Pointer to the rejected value.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Optional caller-safe field or value name for actionable diagnostics.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }
}

impl fmt::Display for MotionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(detail) = &self.detail {
            write!(f, "{} \"{}\" at {}", self.code, detail, self.path)
        } else {
            write!(f, "{} at {}", self.code, self.path)
        }
    }
}

impl std::error::Error for MotionError {}

pub(super) type Obj = Map<String, Value>;
pub(super) type VResult<T> = Result<T, MotionError>;

pub(super) struct Context<'a> {
    pub(super) schema: i64,
    pub(super) assets: HashMap<&'a str, (u32, u32)>,
}

struct LayerInfo {
    id: String,
    layer_type: String,
    parent: Option<String>,
    mask: Option<Mask>,
    depth: u32,
}

/// Validates a Motion scene JSON body under `options`.
///
/// # Errors
/// Returns the first structural or semantic failure with its stable code and JSON Pointer.
pub fn validate_scene(bytes: &[u8], options: ValidateOptions) -> Result<Scene, MotionError> {
    if bytes.len() > MAX_SCENE_BYTES {
        return Err(MotionError::new("scene_too_large", ""));
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| MotionError::new("invalid_json", ""))?;
    let root = as_object(&value, "")?;
    let _schema = validate_root(root, options)?;
    let scene: Scene =
        serde_json::from_value(value).map_err(|_| MotionError::new("unknown_field", ""))?;
    Ok(scene)
}

fn validate_root(root: &Obj, options: ValidateOptions) -> VResult<i64> {
    let schema = match root.get("schema") {
        Some(Value::Number(number)) => number
            .as_i64()
            .ok_or_else(|| MotionError::new("unknown_field", "/schema"))?,
        _ => return Err(MotionError::new("unknown_field", "/schema")),
    };
    if !matches!(schema, 1 | 2) || schema > i64::from(options.max_schema) {
        return Err(MotionError::new("schema_unsupported", "/schema"));
    }
    check_allowed(
        root,
        &[
            "schema",
            "width",
            "height",
            "fps",
            "durationFrames",
            "background",
            "seed",
            "assets",
            "scenes",
        ],
        "",
    )?;
    let width = require_i64(root, "width", "")?;
    let height = require_i64(root, "height", "")?;
    let fps = require_i64(root, "fps", "")?;
    let duration = require_i64(root, "durationFrames", "")?;
    let background = require_str(root, "background", "")?;
    let _seed = require_i64(root, "seed", "")?;
    if fps != SUPPORTED_FPS {
        return Err(MotionError::new("fps_unsupported", "/fps"));
    }
    if !(MIN_DURATION_FRAMES..=MAX_DURATION_FRAMES).contains(&duration) {
        return Err(MotionError::new("duration_out_of_range", "/durationFrames"));
    }
    if !matches!((width, height), (1920, 1080) | (1080, 1920) | (1080, 1080)) {
        return Err(MotionError::new(
            "size_unsupported",
            if width != 1080 && width != 1920 {
                "/width"
            } else {
                "/height"
            },
        ));
    }
    if !is_color(background, false) {
        return Err(MotionError::new("invalid_color", "/background"));
    }
    let assets_value = require_value(root, "assets", "")?;
    let assets_array = assets_value
        .as_array()
        .ok_or_else(|| MotionError::new("unknown_field", "/assets"))?;
    let assets = validate_assets(assets_array)?;
    let scenes_value = require_value(root, "scenes", "")?;
    let scenes_array = scenes_value
        .as_array()
        .ok_or_else(|| MotionError::new("unknown_field", "/scenes"))?;
    validate_scenes(scenes_array, schema, duration, &assets)?;
    Ok(schema)
}

fn validate_assets(assets: &[Value]) -> VResult<HashMap<&str, (u32, u32)>> {
    let mut ids: HashSet<&str> = HashSet::new();
    let mut dims: HashMap<&str, (u32, u32)> = HashMap::new();
    let mut total_bytes = 0_u64;
    let mut total_pixels = 0_u64;
    for (index, value) in assets.iter().enumerate() {
        let base = format!("/assets/{index}");
        let asset = as_object(value, &base)?;
        check_allowed(
            asset,
            &["id", "fileId", "hash", "mime", "bytes", "width", "height"],
            &base,
        )?;
        let id = require_str(asset, "id", &base)?;
        if !is_valid_id(id) {
            return Err(MotionError::new("invalid_id", format!("{base}/id")));
        }
        if !ids.insert(id) {
            return Err(MotionError::new("duplicate_id", format!("{base}/id")));
        }
        let mime = require_str(asset, "mime", &base)?;
        if !matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/mime"),
            ));
        }
        let file_id = require_str(asset, "fileId", &base)?;
        let hash = require_str(asset, "hash", &base)?;
        if file_id.trim().is_empty() {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/fileId"),
            ));
        }
        if hash.trim().is_empty() {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/hash"),
            ));
        }
        let bytes = require_i64(asset, "bytes", &base)?;
        if bytes < 0 {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/bytes"),
            ));
        }
        let width = require_i64(asset, "width", &base)?;
        let height = require_i64(asset, "height", &base)?;
        if width <= 0 || height <= 0 || width > i64::from(u32::MAX) || height > i64::from(u32::MAX)
        {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/width"),
            ));
        }
        let pixels = width.unsigned_abs().saturating_mul(height.unsigned_abs());
        if pixels > MAX_DECODED_STILL_PIXELS {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/width"),
            ));
        }
        total_pixels = total_pixels.saturating_add(pixels);
        if total_pixels > MAX_TOTAL_DECODED_PIXELS {
            return Err(MotionError::new("scene_too_large", "/assets"));
        }
        total_bytes = total_bytes.saturating_add(bytes.unsigned_abs());
        if total_bytes > MAX_COMPRESSED_ASSET_BYTES {
            return Err(MotionError::new("scene_too_large", "/assets"));
        }
        dims.insert(id, (width as u32, height as u32));
    }
    Ok(dims)
}

fn validate_scenes(
    scenes: &[Value],
    schema: i64,
    duration: i64,
    assets: &HashMap<&str, (u32, u32)>,
) -> VResult<()> {
    if scenes.len() > MAX_SCENES {
        return Err(MotionError::new("too_many_scenes", "/scenes"));
    }
    let mut layer_count = 0usize;
    for shot in scenes {
        let obj = as_object(shot, "/scenes")?;
        let layers = obj
            .get("layers")
            .and_then(Value::as_array)
            .ok_or_else(|| MotionError::new("unknown_field", "/scenes"))?;
        layer_count = layer_count.saturating_add(layers.len());
    }
    if layer_count > MAX_LAYERS {
        return Err(MotionError::new("too_many_layers", "/scenes"));
    }
    let mut scene_ids: HashSet<&str> = HashSet::new();
    let mut layer_ids: HashSet<String> = HashSet::new();
    let mut expected_start = 0_i64;
    let mut shot_layouts: Vec<(&Obj, String, i64)> = Vec::with_capacity(scenes.len());
    for (scene_index, value) in scenes.iter().enumerate() {
        let base = format!("/scenes/{scene_index}");
        let shot = as_object(value, &base)?;
        let mut allowed = vec!["id", "name", "startFrame", "durationFrames", "layers"];
        if schema == 2 {
            allowed.push("transition");
        }
        check_allowed(shot, &allowed, &base)?;
        let id = require_str(shot, "id", &base)?;
        if !is_valid_id(id) {
            return Err(MotionError::new("invalid_id", format!("{base}/id")));
        }
        if !scene_ids.insert(id) {
            return Err(MotionError::new("duplicate_id", format!("{base}/id")));
        }
        let _name = require_str(shot, "name", &base)?;
        let start = require_i64(shot, "startFrame", &base)?;
        if start != expected_start {
            return Err(MotionError::new(
                "scenes_not_contiguous",
                format!("{base}/startFrame"),
            ));
        }
        let shot_duration = require_i64(shot, "durationFrames", &base)?;
        if shot_duration <= 0 {
            return Err(MotionError::new(
                "scenes_not_contiguous",
                format!("{base}/durationFrames"),
            ));
        }
        expected_start = expected_start
            .checked_add(shot_duration)
            .ok_or_else(|| MotionError::new("scenes_not_contiguous", "/scenes"))?;
        shot_layouts.push((shot, id.to_owned(), shot_duration));
    }
    if expected_start != duration {
        return Err(MotionError::new("scenes_not_contiguous", "/scenes"));
    }
    let context = Context {
        schema,
        assets: assets.clone(),
    };
    for (scene_index, (shot, _scene_id, shot_duration)) in shot_layouts.iter().enumerate() {
        let base = format!("/scenes/{scene_index}");
        validate_transition(shot, scene_index, *shot_duration, schema, &base)?;
        let layers = shot
            .get("layers")
            .and_then(Value::as_array)
            .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/layers")))?;
        let mut infos: Vec<LayerInfo> = Vec::with_capacity(layers.len());
        let mut effect_layers = 0usize;
        for (layer_index, layer_value) in layers.iter().enumerate() {
            let layer_base = format!("{base}/layers/{layer_index}");
            let info = validate_layer(
                layer_value,
                &layer_base,
                *shot_duration,
                &context,
                &mut layer_ids,
                &infos,
            )?;
            if info.1 {
                effect_layers = effect_layers.saturating_add(1);
            }
            infos.push(info.0);
        }
        if effect_layers > 8 {
            return Err(MotionError::new(
                "too_many_effects",
                format!("{base}/layers"),
            ));
        }
        validate_masks(&infos, &base)?;
    }
    Ok(())
}

fn validate_transition(
    shot: &Obj,
    scene_index: usize,
    shot_duration: i64,
    schema: i64,
    base: &str,
) -> VResult<()> {
    let Some(value) = shot.get("transition") else {
        return Ok(());
    };
    if schema != 2 {
        return Err(MotionError::new(
            "unknown_field",
            format!("{base}/transition"),
        ));
    }
    if scene_index == 0 {
        return Err(MotionError::new(
            "invalid_transition",
            format!("{base}/transition"),
        ));
    }
    let path = format!("{base}/transition");
    let obj = as_object(value, &path)?;
    check_allowed(obj, &["type", "direction", "durationFrames", "ease"], &path)?;
    let kind = require_str(obj, "type", &path)?;
    if !matches!(kind, "fade" | "slide" | "wipe" | "push") {
        return Err(MotionError::new(
            "invalid_transition",
            format!("{path}/type"),
        ));
    }
    let direction = obj.get("direction");
    match kind {
        "fade" => {
            if direction.is_some() {
                return Err(MotionError::new(
                    "invalid_transition",
                    format!("{path}/direction"),
                ));
            }
        }
        _ => {
            let dir = direction.and_then(Value::as_str).ok_or_else(|| {
                MotionError::new("invalid_transition", format!("{path}/direction"))
            })?;
            if !matches!(dir, "left" | "right" | "up" | "down") {
                return Err(MotionError::new(
                    "invalid_transition",
                    format!("{path}/direction"),
                ));
            }
        }
    }
    let duration = int_with_code(
        obj.get("durationFrames")
            .ok_or_else(|| MotionError::new("unknown_field", format!("{path}/durationFrames")))?,
        "invalid_transition",
        &format!("{path}/durationFrames"),
    )?;
    let max_duration = shot_duration.min(60);
    if !(1..=max_duration).contains(&duration) {
        return Err(MotionError::new(
            "invalid_transition",
            format!("{path}/durationFrames"),
        ));
    }
    if let Some(ease) = obj.get("ease") {
        let ease_path = format!("{path}/ease");
        validate_ease(ease, 2, &ease_path)
            .map_err(|_| MotionError::new("invalid_transition", ease_path.clone()))?;
        if ease_is_hold(ease) {
            return Err(MotionError::new("invalid_transition", ease_path));
        }
    }
    Ok(())
}

fn ease_is_hold(value: &Value) -> bool {
    value.as_str() == Some("hold")
}

fn validate_layer(
    value: &Value,
    base: &str,
    scene_duration: i64,
    context: &Context<'_>,
    layer_ids: &mut HashSet<String>,
    previous: &[LayerInfo],
) -> VResult<(LayerInfo, bool)> {
    let layer = as_object(value, base)?;
    let layer_type = layer
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/type")))?;
    let schema2 = context.schema == 2;
    if !match layer_type {
        "text" | "image" | "shape" => true,
        "group" => schema2,
        _ => false,
    } {
        return Err(MotionError::new(
            "unknown_layer_type",
            format!("{base}/type"),
        ));
    }
    let mut allowed: Vec<&str> = vec![
        "id",
        "type",
        "name",
        "z",
        "inFrame",
        "outFrameExclusive",
        "box",
        "keys",
    ];
    if schema2 {
        allowed.extend(["parent", "selectable", "blend", "shadow", "mask"]);
    }
    match layer_type {
        "text" => {
            allowed.extend(["text", "style"]);
            if schema2 {
                allowed.push("animate");
            }
        }
        "image" => {
            allowed.push("asset");
            if schema2 {
                allowed.extend(["fit", "crop", "radius"]);
            }
        }
        "shape" => {
            allowed.extend(["shape", "fill", "path"]);
            if schema2 {
                allowed.extend(["stroke", "radius"]);
            }
        }
        "group" => {
            allowed.extend(["clip", "select"]);
        }
        _ => {}
    }
    check_allowed(layer, &allowed, base)?;
    let id = require_str(layer, "id", base)?;
    if !is_valid_id(id) {
        return Err(MotionError::new("invalid_id", format!("{base}/id")));
    }
    if !layer_ids.insert(id.to_owned()) {
        return Err(MotionError::new("duplicate_id", format!("{base}/id")));
    }
    let _name = require_str(layer, "name", base)?;
    let _z = require_i64(layer, "z", base)?;
    let in_frame = require_i64(layer, "inFrame", base)?;
    let out_frame = require_i64(layer, "outFrameExclusive", base)?;
    if in_frame < 0 || out_frame <= in_frame || out_frame > scene_duration {
        return Err(MotionError::new(
            "layer_outside_scene",
            format!("{base}/outFrameExclusive"),
        ));
    }
    let box_rect = validate_box(layer, base)?;
    let selectable = match layer.get("selectable") {
        None => true,
        Some(Value::Bool(value)) if schema2 => *value,
        Some(_) if schema2 => {
            return Err(MotionError::new(
                "unknown_field",
                format!("{base}/selectable"),
            ));
        }
        Some(_) => {
            return Err(MotionError::new(
                "unknown_field",
                format!("{base}/selectable"),
            ));
        }
    };
    match layer_type {
        "text" => validate_text(layer, base, context, scene_duration)?,
        "image" => validate_image(layer, base, context, box_rect)?,
        "shape" => validate_shape(layer, base, context, box_rect)?,
        "group" => validate_group(layer, base)?,
        _ => {}
    }
    let mut effect_bearing = false;
    if let Some(keys) = layer.get("keys") {
        effect_bearing = validate_keys(
            keys,
            &format!("{base}/keys"),
            context.schema,
            scene_duration,
            selectable,
        )?;
    }
    if let Some(shadow) = layer.get("shadow") {
        if !schema2 {
            return Err(MotionError::new("unknown_field", format!("{base}/shadow")));
        }
        validate_shadow(shadow, &format!("{base}/shadow"))?;
        effect_bearing = true;
    }
    if let Some(blend) = layer.get("blend") {
        validate_blend(blend, &format!("{base}/blend"))?;
    }
    let parent = match layer.get("parent") {
        None => None,
        Some(Value::String(parent)) => Some(parent.clone()),
        Some(_) => return Err(MotionError::new("unknown_field", format!("{base}/parent"))),
    };
    let mut depth = 0_u32;
    if let Some(parent_id) = &parent {
        let Some(parent_info) = previous.iter().find(|info| &info.id == parent_id) else {
            return Err(MotionError::new("invalid_parent", format!("{base}/parent")));
        };
        if parent_info.layer_type != "group" {
            return Err(MotionError::new("invalid_parent", format!("{base}/parent")));
        }
        depth = parent_info.depth.saturating_add(1);
        if depth > 8 {
            return Err(MotionError::new("group_too_deep", format!("{base}/parent")));
        }
    }
    let mask = match layer.get("mask") {
        None => None,
        Some(mask) if schema2 => Some(validate_mask_shape(mask, &format!("{base}/mask"))?),
        Some(_) => return Err(MotionError::new("unknown_field", format!("{base}/mask"))),
    };
    Ok((
        LayerInfo {
            id: id.to_owned(),
            layer_type: layer_type.to_owned(),
            parent,
            mask,
            depth,
        },
        effect_bearing,
    ))
}

fn validate_group(layer: &Obj, base: &str) -> VResult<()> {
    if let Some(clip) = layer.get("clip")
        && !clip.is_boolean()
    {
        return Err(MotionError::new("unknown_field", format!("{base}/clip")));
    }
    if let Some(select) = layer.get("select") {
        let value = select
            .as_str()
            .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/select")))?;
        if !matches!(value, "children" | "group") {
            return Err(MotionError::new("unknown_field", format!("{base}/select")));
        }
    }
    Ok(())
}

fn validate_box(layer: &Obj, base: &str) -> VResult<[f64; 4]> {
    let value = layer
        .get("box")
        .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/box")))?;
    let items = value
        .as_array()
        .ok_or_else(|| MotionError::new("invalid_box", format!("{base}/box")))?;
    if items.len() != 4 {
        return Err(MotionError::new("invalid_box", format!("{base}/box")));
    }
    let mut out = [0.0_f64; 4];
    for (slot, item) in out.iter_mut().zip(items.iter()) {
        *slot = item
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| MotionError::new("invalid_box", format!("{base}/box")))?;
    }
    let width = out.get(2).copied().unwrap_or(0.0);
    let height = out.get(3).copied().unwrap_or(0.0);
    if width <= 0.0 || height <= 0.0 {
        return Err(MotionError::new("invalid_box", format!("{base}/box")));
    }
    Ok(out)
}

fn validate_masks(infos: &[LayerInfo], base: &str) -> VResult<()> {
    for (index, info) in infos.iter().enumerate() {
        let Some(mask) = &info.mask else {
            continue;
        };
        let path = format!("{base}/layers/{index}/mask");
        let Some(source) = infos.iter().find(|other| other.id == mask.layer) else {
            return Err(MotionError::new("invalid_mask", &path));
        };
        if source.id == info.id || source.layer_type == "group" || source.mask.is_some() {
            return Err(MotionError::new("invalid_mask", &path));
        }
        if is_ancestor(infos, &info.id, &source.id) || is_ancestor(infos, &source.id, &info.id) {
            return Err(MotionError::new("invalid_mask", &path));
        }
    }
    Ok(())
}

fn is_ancestor(infos: &[LayerInfo], candidate: &str, layer_id: &str) -> bool {
    let mut current = layer_id;
    let mut guard = 0;
    while let Some(info) = infos.iter().find(|info| info.id == current) {
        let Some(parent) = &info.parent else {
            return false;
        };
        if parent == candidate {
            return true;
        }
        current = parent;
        guard += 1;
        if guard > 16 {
            return false;
        }
    }
    false
}

pub(super) fn check_allowed(obj: &Obj, allowed: &[&str], base: &str) -> VResult<()> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            let path = if base.is_empty() {
                format!("/{key}")
            } else {
                format!("{base}/{key}")
            };
            return Err(MotionError::new("unknown_field", path));
        }
    }
    Ok(())
}

pub(super) fn as_object<'a>(value: &'a Value, path: &str) -> VResult<&'a Obj> {
    value
        .as_object()
        .ok_or_else(|| MotionError::new("unknown_field", path))
}

pub(super) fn require_value<'a>(obj: &'a Obj, key: &str, base: &str) -> VResult<&'a Value> {
    obj.get(key).ok_or_else(|| {
        MotionError::new(
            "unknown_field",
            if base.is_empty() {
                format!("/{key}")
            } else {
                format!("{base}/{key}")
            },
        )
    })
}

pub(super) fn require_str<'a>(obj: &'a Obj, key: &str, base: &str) -> VResult<&'a str> {
    require_value(obj, key, base)?.as_str().ok_or_else(|| {
        MotionError::new(
            "unknown_field",
            if base.is_empty() {
                format!("/{key}")
            } else {
                format!("{base}/{key}")
            },
        )
    })
}

pub(super) fn require_f64(obj: &Obj, key: &str, base: &str) -> VResult<f64> {
    let path = if base.is_empty() {
        format!("/{key}")
    } else {
        format!("{base}/{key}")
    };
    number_value(require_value(obj, key, base)?, &path)
}

pub(super) fn number_value(value: &Value, path: &str) -> VResult<f64> {
    value
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| MotionError::new("unknown_field", path))
}

pub(super) fn require_i64(obj: &Obj, key: &str, base: &str) -> VResult<i64> {
    let path = if base.is_empty() {
        format!("/{key}")
    } else {
        format!("{base}/{key}")
    };
    let value = require_value(obj, key, base)?;
    match value {
        Value::Number(number) => number
            .as_i64()
            .ok_or_else(|| MotionError::new("unknown_field", &path)),
        _ => Err(MotionError::new("unknown_field", &path)),
    }
}

pub(super) fn int_with_code(value: &Value, code: &'static str, path: &str) -> VResult<i64> {
    match value {
        Value::Number(number) => {
            if let Some(v) = number.as_i64() {
                return Ok(v);
            }
            if number.as_f64().is_some_and(f64::is_finite) {
                return Err(MotionError::new(code, path));
            }
            Err(MotionError::new("unknown_field", path))
        }
        _ => Err(MotionError::new("unknown_field", path)),
    }
}

pub(super) fn is_valid_id(value: &str) -> bool {
    if value.len() > 64 {
        return false;
    }
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn schema_1_fixture_cases_report_their_exact_codes() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/motion-scenes.json");
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let cases = doc
            .get("validation")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for case in &cases {
            let name = case.get("name").and_then(Value::as_str).unwrap_or_default();
            let scene = case.get("scene").cloned().unwrap_or(Value::Null);
            let bytes = serde_json::to_vec(&scene).unwrap_or_default();
            let valid = case.get("valid").and_then(Value::as_bool).unwrap_or(false);
            let result = validate_scene(&bytes, ValidateOptions { max_schema: 1 });
            if valid {
                assert!(result.is_ok(), "case {name}: {result:?}");
            } else {
                let code = case
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let path = result.as_ref().err().map(|err| err.path().to_owned());
                assert_eq!(
                    result.map(|_| ()).map_err(|err| err.code()),
                    Err(code),
                    "case {name}: path {path:?}"
                );
            }
        }
    }

    #[test]
    fn schema_2_fixture_cases_report_their_exact_codes() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/motion-scenes-v2.json");
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let cases = doc
            .get("validation")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!cases.is_empty());
        for case in &cases {
            let name = case.get("name").and_then(Value::as_str).unwrap_or_default();
            let scene = case.get("scene").cloned().unwrap_or(Value::Null);
            let bytes = serde_json::to_vec(&scene).unwrap_or_default();
            let valid = case.get("valid").and_then(Value::as_bool).unwrap_or(false);
            let result = validate_scene(&bytes, ValidateOptions { max_schema: 2 });
            if valid {
                assert!(result.is_ok(), "case {name}: {result:?}");
            } else {
                let code = case
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let path = result.as_ref().err().map(|err| err.path().to_owned());
                assert_eq!(
                    result.map(|_| ()).map_err(|err| err.code()),
                    Err(code),
                    "case {name}: path {path:?}"
                );
            }
        }
    }

    #[test]
    fn sola_fixture_validates_under_schema_2() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixtures/motion-sola.json");
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let scene = doc.get("scene").cloned().unwrap_or(Value::Null);
        let bytes = serde_json::to_vec(&scene).unwrap_or_default();
        assert!(validate_scene(&bytes, ValidateOptions { max_schema: 2 }).is_ok());
    }

    #[test]
    fn non_json_and_oversize_inputs_fail() {
        assert_eq!(
            validate_scene(b"{", ValidateOptions::default())
                .map(|_| ())
                .map_err(|e| e.code()),
            Err("invalid_json")
        );
        let too_large = vec![b' '; MAX_SCENE_BYTES + 1];
        assert_eq!(
            validate_scene(&too_large, ValidateOptions::default())
                .map(|_| ())
                .map_err(|e| e.code()),
            Err("scene_too_large")
        );
    }
}
