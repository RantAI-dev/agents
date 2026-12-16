//! Typed schema-1 Motion scene validation.
//!
//! The executable contract is `tests/fixtures/motion-scenes.json`; every invalid case reports one
//! stable code with a JSON Pointer into the scene body.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum serialized Motion scene size (512 KiB).
pub const MAX_SCENE_BYTES: usize = 512 * 1024;
const MAX_SCENES: usize = 24;
const MAX_LAYERS: usize = 200;
const MAX_KEYS_PER_PROPERTY: usize = 128;
const MAX_PATH_BYTES: usize = 8 * 1024;
const MAX_COMPRESSED_ASSET_BYTES: u64 = 50 * 1024 * 1024;
const MAX_DECODED_STILL_PIXELS: u64 = 16_000_000;
const MIN_DURATION_FRAMES: i64 = 90;
const MAX_DURATION_FRAMES: i64 = 1_800;
const SUPPORTED_FPS: i64 = 30;
const PATH_COMMANDS: &str = "MLHVCSQTAZmlhvcsqtaz";

/// One Motion scene validation failure with its stable code and JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionError {
    code: &'static str,
    path: String,
}

impl MotionError {
    fn new(code: &'static str, path: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
        }
    }

    /// Stable lower_snake_case code from `docs/specs/prism-motion.md` §11.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    /// RFC 6901 JSON Pointer to the rejected value.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for MotionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {}", self.code, self.path)
    }
}

impl std::error::Error for MotionError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scene {
    pub schema: i64,
    pub width: i64,
    pub height: i64,
    pub fps: i64,
    pub duration_frames: i64,
    pub background: String,
    pub seed: i64,
    pub assets: Vec<Asset>,
    pub scenes: Vec<Shot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Asset {
    pub id: String,
    pub file_id: String,
    pub hash: String,
    pub mime: String,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Shot {
    pub id: String,
    pub name: String,
    pub start_frame: i64,
    pub duration_frames: i64,
    pub layers: Vec<Layer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Layer {
    pub id: String,
    #[serde(rename = "type")]
    pub layer_type: String,
    pub name: String,
    pub z: i64,
    pub in_frame: i64,
    pub out_frame_exclusive: i64,
    #[serde(rename = "box")]
    pub box_rect: Vec<f64>,
    #[serde(default)]
    pub keys: Option<Keys>,
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub style: Option<Style>,
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub fill: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Style {
    pub font: String,
    pub size: f64,
    pub weight: f64,
    pub fill: String,
    #[serde(default)]
    pub align: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Keys {
    #[serde(default)]
    pub translate_x: Option<Vec<Key>>,
    #[serde(default)]
    pub translate_y: Option<Vec<Key>>,
    #[serde(default)]
    pub scale_x: Option<Vec<Key>>,
    #[serde(default)]
    pub scale_y: Option<Vec<Key>>,
    #[serde(default)]
    pub rotation: Option<Vec<Key>>,
    #[serde(default)]
    pub opacity: Option<Vec<Key>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Key {
    pub frame: i64,
    pub value: f64,
    pub ease: String,
}

/// One layer's evaluated transform at a frame. Matches `frontend/.../motion/evaluate.ts`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub translate_x: f64,
    pub translate_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    /// Clockwise degrees.
    pub rotation: f64,
    pub opacity: f64,
    /// Inside the layer's `[inFrame, outFrameExclusive)` within its shot.
    pub visible: bool,
}

/// A 2D affine matrix in canvas order: x' = a*x + c*y + e, y' = b*x + d*y + f.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

const POSE_DEFAULTS: [(&str, f64); 6] = [
    ("translateX", 0.0),
    ("translateY", 0.0),
    ("scaleX", 1.0),
    ("scaleY", 1.0),
    ("rotation", 0.0),
    ("opacity", 1.0),
];

fn ease(kind: &str, t: f64) -> f64 {
    match kind {
        "linear" => t,
        "hold" => 0.0,
        "outCubic" => 1.0 - (1.0 - t).powi(3),
        "inOutCubic" => {
            if t < 0.5 {
                4.0 * t.powi(3)
            } else {
                1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
            }
        }
        _ => t,
    }
}

/// The value of one property at a shot-local frame; endpoints hold outside the keyed interval.
fn value_at(keys: Option<&[Key]>, frame: i64, fallback: f64) -> f64 {
    let Some(keys) = keys else {
        return fallback;
    };
    let Some(first) = keys.first() else {
        return fallback;
    };
    if frame <= first.frame {
        return first.value;
    }
    for pair in keys.windows(2) {
        let Some(from) = pair.first() else {
            continue;
        };
        let Some(to) = pair.get(1) else {
            continue;
        };
        if frame < to.frame {
            let span = (to.frame - from.frame) as f64;
            let t = if span == 0.0 {
                0.0
            } else {
                (frame - from.frame) as f64 / span
            };
            return from.value + (to.value - from.value) * ease(&from.ease, t);
        }
    }
    keys.last().map_or(fallback, |key| key.value)
}

fn key_value(keys: Option<&Keys>, property: &str, local_frame: i64, fallback: f64) -> f64 {
    let Some(keys) = keys else {
        return fallback;
    };
    let values = match property {
        "translateX" => keys.translate_x.as_deref(),
        "translateY" => keys.translate_y.as_deref(),
        "scaleX" => keys.scale_x.as_deref(),
        "scaleY" => keys.scale_y.as_deref(),
        "rotation" => keys.rotation.as_deref(),
        "opacity" => keys.opacity.as_deref(),
        _ => None,
    };
    value_at(values, local_frame, fallback)
}

fn pose_at(layer: &Layer, local_frame: i64) -> Pose {
    let keys = layer.keys.as_ref();
    let mut values = [0.0_f64; 6];
    for (slot, (property, fallback)) in values.iter_mut().zip(POSE_DEFAULTS) {
        *slot = key_value(keys, property, local_frame, fallback);
    }
    let [
        translate_x,
        translate_y,
        scale_x,
        scale_y,
        rotation,
        opacity,
    ] = values;
    Pose {
        translate_x,
        translate_y,
        scale_x,
        scale_y,
        rotation,
        opacity: opacity.clamp(0.0, 1.0),
        visible: local_frame >= layer.in_frame && local_frame < layer.out_frame_exclusive,
    }
}

fn layer_matrix(layer: &Layer, pose: Pose) -> Option<Matrix> {
    let [left, top, width, height] = layer.box_rect.as_slice() else {
        return None;
    };
    let cx = left + width / 2.0;
    let cy = top + height / 2.0;
    let radians = pose.rotation * std::f64::consts::PI / 180.0;
    let cos = radians.cos();
    let sin = radians.sin();
    let a = cos * pose.scale_x;
    let b = sin * pose.scale_x;
    let c = -sin * pose.scale_y;
    let d = cos * pose.scale_y;
    Some(Matrix {
        a,
        b,
        c,
        d,
        e: cx + pose.translate_x - (a * cx + c * cy),
        f: cy + pose.translate_y - (b * cx + d * cy),
    })
}

fn apply(m: Matrix, p: Point) -> Point {
    Point {
        x: m.a * p.x + m.c * p.y + m.e,
        y: m.b * p.x + m.d * p.y + m.f,
    }
}

fn find_layer<'a>(scene: &'a Scene, layer_id: &str) -> Option<(&'a Shot, &'a Layer)> {
    for shot in &scene.scenes {
        if let Some(layer) = shot.layers.iter().find(|layer| layer.id == layer_id) {
            return Some((shot, layer));
        }
    }
    None
}

/// Pose of a layer at a film frame; not visible when its shot is not on screen.
#[must_use]
pub fn evaluate_layer(scene: &Scene, frame: i64, layer_id: &str) -> Option<Pose> {
    let (shot, layer) = find_layer(scene, layer_id)?;
    let local = frame - shot.start_frame;
    let mut pose = pose_at(layer, local);
    let on_screen = local >= 0 && local < shot.duration_frames;
    pose.visible = pose.visible && on_screen;
    Some(pose)
}

/// Maps a point in the layer's untransformed box (`0..=1` per axis) to normalized stage pixels.
#[must_use]
pub fn local_to_stage(
    scene: &Scene,
    frame: i64,
    layer_id: &str,
    local: [f64; 2],
) -> Option<[f64; 2]> {
    let (shot, layer) = find_layer(scene, layer_id)?;
    let pose = pose_at(layer, frame - shot.start_frame);
    let matrix = layer_matrix(layer, pose)?;
    let [left, top, width, height] = layer.box_rect.as_slice() else {
        return None;
    };
    let point = apply(
        matrix,
        Point {
            x: left + local[0] * width,
            y: top + local[1] * height,
        },
    );
    let stage_width = scene.width as f64;
    let stage_height = scene.height as f64;
    if stage_width <= 0.0 || stage_height <= 0.0 {
        return None;
    }
    Some([point.x / stage_width, point.y / stage_height])
}

/// Validates a Motion schema-1 scene JSON body.
///
/// # Errors
/// Returns the first structural or semantic failure with its stable code and JSON Pointer.
pub fn validate_scene(bytes: &[u8]) -> Result<Scene, MotionError> {
    if bytes.len() > MAX_SCENE_BYTES {
        return Err(MotionError::new("scene_too_large", ""));
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| MotionError::new("invalid_json", ""))?;
    let scene: Scene =
        serde_json::from_value(value.clone()).map_err(|err| map_serde_error(&value, &err))?;
    validate(&scene)?;
    Ok(scene)
}

fn validate(scene: &Scene) -> Result<(), MotionError> {
    if scene.schema != 1 {
        return Err(MotionError::new("schema_unsupported", "/schema"));
    }
    if scene.fps != SUPPORTED_FPS {
        return Err(MotionError::new("fps_unsupported", "/fps"));
    }
    if !(MIN_DURATION_FRAMES..=MAX_DURATION_FRAMES).contains(&scene.duration_frames) {
        return Err(MotionError::new("duration_out_of_range", "/durationFrames"));
    }
    if !matches!(
        (scene.width, scene.height),
        (1920, 1080) | (1080, 1920) | (1080, 1080)
    ) {
        return Err(MotionError::new(
            "size_unsupported",
            if scene.width != 1080 && scene.width != 1920 {
                "/width"
            } else {
                "/height"
            },
        ));
    }
    if !is_hex_color(&scene.background) {
        return Err(MotionError::new("invalid_color", "/background"));
    }

    let asset_ids = validate_assets(&scene.assets)?;
    validate_scene_timeline(scene, &asset_ids)
}

fn validate_assets(assets: &[Asset]) -> Result<HashSet<&str>, MotionError> {
    let mut ids: HashSet<&str> = HashSet::new();
    let mut total_bytes = 0_u64;
    for (index, asset) in assets.iter().enumerate() {
        let base = format!("/assets/{index}");
        if !is_valid_id(&asset.id) {
            return Err(MotionError::new("invalid_id", format!("{base}/id")));
        }
        if !ids.insert(asset.id.as_str()) {
            return Err(MotionError::new("duplicate_id", format!("{base}/id")));
        }
        if !matches!(
            asset.mime.as_str(),
            "image/png" | "image/jpeg" | "image/webp"
        ) {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/mime"),
            ));
        }
        if asset.file_id.trim().is_empty() || asset.hash.trim().is_empty() {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/fileId"),
            ));
        }
        if asset.width == 0 || asset.height == 0 {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/width"),
            ));
        }
        let pixels = u64::from(asset.width).saturating_mul(u64::from(asset.height));
        if pixels > MAX_DECODED_STILL_PIXELS {
            return Err(MotionError::new(
                "asset_unsupported",
                format!("{base}/width"),
            ));
        }
        total_bytes = total_bytes.saturating_add(asset.bytes);
        if total_bytes > MAX_COMPRESSED_ASSET_BYTES {
            return Err(MotionError::new("scene_too_large", "/assets"));
        }
    }
    Ok(ids)
}

fn validate_scene_timeline(scene: &Scene, asset_ids: &HashSet<&str>) -> Result<(), MotionError> {
    if scene.scenes.len() > MAX_SCENES {
        return Err(MotionError::new("too_many_scenes", "/scenes"));
    }
    let layer_count: usize = scene.scenes.iter().map(|shot| shot.layers.len()).sum();
    if layer_count > MAX_LAYERS {
        return Err(MotionError::new("too_many_layers", "/scenes"));
    }
    let mut scene_ids: HashSet<&str> = HashSet::new();
    let mut layer_ids: HashSet<&str> = HashSet::new();
    let mut expected_start = 0_i64;
    for (scene_index, shot) in scene.scenes.iter().enumerate() {
        let shot_base = format!("/scenes/{scene_index}");
        if !is_valid_id(&shot.id) {
            return Err(MotionError::new("invalid_id", format!("{shot_base}/id")));
        }
        if !scene_ids.insert(shot.id.as_str()) {
            return Err(MotionError::new("duplicate_id", format!("{shot_base}/id")));
        }
        if shot.start_frame != expected_start {
            return Err(MotionError::new(
                "scenes_not_contiguous",
                format!("{shot_base}/startFrame"),
            ));
        }
        if shot.duration_frames <= 0 {
            return Err(MotionError::new(
                "scenes_not_contiguous",
                format!("{shot_base}/durationFrames"),
            ));
        }
        expected_start = expected_start
            .checked_add(shot.duration_frames)
            .ok_or_else(|| MotionError::new("scenes_not_contiguous", "/scenes"))?;
    }
    if expected_start != scene.duration_frames {
        return Err(MotionError::new("scenes_not_contiguous", "/scenes"));
    }

    for (scene_index, shot) in scene.scenes.iter().enumerate() {
        for (layer_index, layer) in shot.layers.iter().enumerate() {
            let base = format!("/scenes/{scene_index}/layers/{layer_index}");
            validate_layer(
                layer,
                &base,
                shot.duration_frames,
                asset_ids,
                &mut layer_ids,
            )?;
        }
    }
    Ok(())
}

fn validate_layer<'a>(
    layer: &'a Layer,
    base: &str,
    scene_duration: i64,
    asset_ids: &HashSet<&str>,
    layer_ids: &mut HashSet<&'a str>,
) -> Result<(), MotionError> {
    if !is_valid_id(&layer.id) {
        return Err(MotionError::new("invalid_id", format!("{base}/id")));
    }
    if !layer_ids.insert(layer.id.as_str()) {
        return Err(MotionError::new("duplicate_id", format!("{base}/id")));
    }
    if layer.in_frame < 0 {
        return Err(MotionError::new(
            "layer_outside_scene",
            format!("{base}/inFrame"),
        ));
    }
    if layer.in_frame >= layer.out_frame_exclusive || layer.out_frame_exclusive > scene_duration {
        return Err(MotionError::new(
            "layer_outside_scene",
            format!("{base}/outFrameExclusive"),
        ));
    }
    if !valid_box(&layer.box_rect) {
        return Err(MotionError::new("invalid_box", format!("{base}/box")));
    }
    match layer.layer_type.as_str() {
        "text" => validate_text_layer(layer, base)?,
        "image" => validate_image_layer(layer, base, asset_ids)?,
        "shape" => validate_shape_layer(layer, base)?,
        _ => {
            return Err(MotionError::new(
                "unknown_layer_type",
                format!("{base}/type"),
            ));
        }
    }
    if let Some(keys) = &layer.keys {
        validate_keys(keys, &format!("{base}/keys"), scene_duration)?;
    }
    Ok(())
}

fn validate_text_layer(layer: &Layer, base: &str) -> Result<(), MotionError> {
    for (field, present) in [
        ("asset", layer.asset.is_some()),
        ("shape", layer.shape.is_some()),
        ("fill", layer.fill.is_some()),
        ("path", layer.path.is_some()),
    ] {
        if present {
            return Err(MotionError::new("unknown_field", format!("{base}/{field}")));
        }
    }
    if layer.text.is_none() {
        return Err(MotionError::new("unknown_field", format!("{base}/text")));
    }
    let Some(style) = &layer.style else {
        return Err(MotionError::new("unknown_field", format!("{base}/style")));
    };
    if !style.size.is_finite() || style.size <= 0.0 {
        return Err(MotionError::new(
            "unknown_field",
            format!("{base}/style/size"),
        ));
    }
    if !style.weight.is_finite() || style.weight <= 0.0 {
        return Err(MotionError::new(
            "unknown_field",
            format!("{base}/style/weight"),
        ));
    }
    if !is_hex_color(&style.fill) {
        return Err(MotionError::new(
            "invalid_color",
            format!("{base}/style/fill"),
        ));
    }
    if let Some(align) = &style.align
        && !matches!(align.as_str(), "left" | "center" | "right")
    {
        return Err(MotionError::new(
            "unknown_field",
            format!("{base}/style/align"),
        ));
    }
    Ok(())
}

fn validate_image_layer(
    layer: &Layer,
    base: &str,
    asset_ids: &HashSet<&str>,
) -> Result<(), MotionError> {
    for (field, present) in [
        ("text", layer.text.is_some()),
        ("style", layer.style.is_some()),
        ("shape", layer.shape.is_some()),
        ("fill", layer.fill.is_some()),
        ("path", layer.path.is_some()),
    ] {
        if present {
            return Err(MotionError::new("unknown_field", format!("{base}/{field}")));
        }
    }
    let Some(asset) = &layer.asset else {
        return Err(MotionError::new("asset_not_found", format!("{base}/asset")));
    };
    if !asset_ids.contains(asset.as_str()) {
        return Err(MotionError::new("asset_not_found", format!("{base}/asset")));
    }
    Ok(())
}

fn validate_shape_layer(layer: &Layer, base: &str) -> Result<(), MotionError> {
    for (field, present) in [
        ("text", layer.text.is_some()),
        ("style", layer.style.is_some()),
        ("asset", layer.asset.is_some()),
    ] {
        if present {
            return Err(MotionError::new("unknown_field", format!("{base}/{field}")));
        }
    }
    let Some(shape) = &layer.shape else {
        return Err(MotionError::new("unknown_shape", format!("{base}/shape")));
    };
    if !matches!(shape.as_str(), "rect" | "ellipse" | "path") {
        return Err(MotionError::new("unknown_shape", format!("{base}/shape")));
    }
    let Some(fill) = &layer.fill else {
        return Err(MotionError::new("invalid_color", format!("{base}/fill")));
    };
    if !is_hex_color(fill) {
        return Err(MotionError::new("invalid_color", format!("{base}/fill")));
    }
    if shape == "path" {
        let Some(path) = &layer.path else {
            return Err(MotionError::new("invalid_path", format!("{base}/path")));
        };
        if !is_valid_svg_path(path) {
            return Err(MotionError::new("invalid_path", format!("{base}/path")));
        }
    } else if layer.path.is_some() {
        return Err(MotionError::new("unknown_field", format!("{base}/path")));
    }
    Ok(())
}

fn validate_keys(keys: &Keys, base: &str, scene_duration: i64) -> Result<(), MotionError> {
    let properties: [(&str, Option<&Vec<Key>>); 6] = [
        ("translateX", keys.translate_x.as_ref()),
        ("translateY", keys.translate_y.as_ref()),
        ("scaleX", keys.scale_x.as_ref()),
        ("scaleY", keys.scale_y.as_ref()),
        ("rotation", keys.rotation.as_ref()),
        ("opacity", keys.opacity.as_ref()),
    ];
    for (property, values) in properties {
        let Some(values) = values else {
            continue;
        };
        let property_path = format!("{base}/{property}");
        if values.len() > MAX_KEYS_PER_PROPERTY {
            return Err(MotionError::new("too_many_keys", property_path));
        }
        let mut previous_frame: Option<i64> = None;
        for (index, key) in values.iter().enumerate() {
            let key_base = format!("{property_path}/{index}");
            if !matches!(
                key.ease.as_str(),
                "linear" | "hold" | "outCubic" | "inOutCubic"
            ) {
                return Err(MotionError::new("unknown_ease", format!("{key_base}/ease")));
            }
            if key.frame < 0 || key.frame >= scene_duration {
                return Err(MotionError::new(
                    "layer_outside_scene",
                    format!("{key_base}/frame"),
                ));
            }
            if previous_frame.is_some_and(|previous| key.frame <= previous) {
                return Err(MotionError::new(
                    "keys_not_increasing",
                    format!("{key_base}/frame"),
                ));
            }
            previous_frame = Some(key.frame);
            if !key.value.is_finite() {
                let code = if property == "opacity" {
                    "opacity_out_of_range"
                } else {
                    "invalid_transform"
                };
                return Err(MotionError::new(code, format!("{key_base}/value")));
            }
            if property == "opacity" && !(0.0..=1.0).contains(&key.value) {
                return Err(MotionError::new(
                    "opacity_out_of_range",
                    format!("{key_base}/value"),
                ));
            }
            if matches!(property, "scaleX" | "scaleY") && key.value == 0.0 {
                return Err(MotionError::new(
                    "invalid_transform",
                    format!("{key_base}/value"),
                ));
            }
        }
    }
    Ok(())
}

fn valid_box(rect: &[f64]) -> bool {
    let [_, _, width, height] = rect else {
        return false;
    };
    rect.iter().all(|value| value.is_finite()) && *width > 0.0 && *height > 0.0
}

fn is_valid_id(value: &str) -> bool {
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

fn is_hex_color(value: &str) -> bool {
    let Some(hex) = value.strip_prefix('#') else {
        return false;
    };
    hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_valid_svg_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PATH_BYTES
        && value.chars().all(|ch| {
            ch.is_ascii_digit()
                || matches!(ch, ' ' | ',' | '.' | '-' | 'e' | 'E')
                || PATH_COMMANDS.contains(ch)
        })
}

fn map_serde_error(root: &Value, err: &serde_json::Error) -> MotionError {
    let message = err.to_string();
    if let Some(field) = tagged_name(&message, "unknown field `") {
        let path = find_field_path(root, field).unwrap_or_else(|| format!("/{field}"));
        let code = if path_under_keys(&path) {
            "unknown_property"
        } else {
            "unknown_field"
        };
        return MotionError::new(code, path);
    }
    if let Some(field) = tagged_name(&message, "missing field `") {
        return MotionError::new("unknown_field", format!("/{field}"));
    }
    if message.contains("invalid length") {
        return MotionError::new("invalid_box", "/box");
    }
    MotionError::new("unknown_field", "")
}

fn tagged_name<'a>(message: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = message.strip_prefix(prefix)?;
    let end = rest.find('`')?;
    rest.get(..end)
}

fn path_under_keys(path: &str) -> bool {
    let mut parts = path.rsplit('/');
    let _field = parts.next();
    parts.next().is_some_and(|parent| parent == "keys")
}

fn pointer_escape(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn find_field_path(value: &Value, field: &str) -> Option<String> {
    match value {
        Value::Object(map) => {
            if map.contains_key(field) {
                return Some(format!("/{}", pointer_escape(field)));
            }
            for (key, child) in map {
                if let Some(rest) = find_field_path(child, field) {
                    return Some(format!("/{}{}", pointer_escape(key), rest));
                }
            }
            None
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                if let Some(rest) = find_field_path(child, field) {
                    return Some(format!("/{index}{rest}"));
                }
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn motion_fixture_cases_pass_or_fail_with_their_exact_code() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/motion-scenes.json");
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!raw.is_empty(), "fixture missing at {path:?}");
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
            let expected_valid = case.get("valid").and_then(Value::as_bool).unwrap_or(false);
            let result = validate_scene(&bytes);
            if expected_valid {
                assert!(
                    result.is_ok(),
                    "case {name}: expected valid, got {result:?}"
                );
            } else {
                let expected_code = case
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                assert!(
                    result.is_err(),
                    "case {name}: expected {expected_code}, got Ok"
                );
                if let Err(err) = &result {
                    assert_eq!(
                        err.code(),
                        expected_code,
                        "case {name}: path {}",
                        err.path()
                    );
                }
            }
        }
    }

    #[test]
    fn motion_fixture_evaluate_cases_match_the_web_evaluator() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/motion-scenes.json");
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let scene_value = doc
            .pointer("/validation/0/scene")
            .cloned()
            .unwrap_or(Value::Null);
        let scene: Scene = serde_json::from_value(scene_value).unwrap_or_else(|_| Scene {
            schema: 1,
            width: 1920,
            height: 1080,
            fps: 30,
            duration_frames: 90,
            background: String::new(),
            seed: 0,
            assets: Vec::new(),
            scenes: Vec::new(),
        });
        let cases = doc
            .get("evaluate")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!cases.is_empty());
        for case in &cases {
            let layer = case.get("layer").and_then(Value::as_str).unwrap_or("");
            let frame = case.get("frame").and_then(Value::as_i64).unwrap_or(-1);
            let pose = evaluate_layer(&scene, frame, layer);
            assert!(pose.is_some(), "case {layer}@{frame}: layer missing");
            let Some(pose) = pose else {
                continue;
            };
            let expect = case.get("expect").and_then(Value::as_object);
            assert!(expect.is_some(), "case {layer}@{frame}: missing expect");
            let Some(expect) = expect else {
                continue;
            };
            for (field, expected) in expect {
                match field.as_str() {
                    "translateX" => assert_close(pose.translate_x, expected, layer, frame),
                    "translateY" => assert_close(pose.translate_y, expected, layer, frame),
                    "scaleX" => assert_close(pose.scale_x, expected, layer, frame),
                    "scaleY" => assert_close(pose.scale_y, expected, layer, frame),
                    "rotation" => assert_close(pose.rotation, expected, layer, frame),
                    "opacity" => assert_close(pose.opacity, expected, layer, frame),
                    "visible" => assert_eq!(
                        pose.visible,
                        expected.as_bool().unwrap_or(false),
                        "case {layer}@{frame} visible"
                    ),
                    other => assert_eq!(other, "__unexpected", "case {layer}@{frame}"),
                }
            }
        }
    }

    fn assert_close(actual: f64, expected: &Value, layer: &str, frame: i64) {
        let expected = expected.as_f64().unwrap_or(f64::NAN);
        assert!(
            (actual - expected).abs() <= 1e-6,
            "case {layer}@{frame}: expected {expected}, got {actual}"
        );
    }

    #[test]
    fn a_body_that_is_not_json_is_invalid_json() {
        assert_eq!(
            validate_scene(b"{\"schema\":1,").map(|_| ()),
            Err(MotionError::new("invalid_json", ""))
        );
    }

    #[test]
    fn a_scene_over_512_kib_is_rejected_before_parsing() {
        let too_large = vec![b' '; MAX_SCENE_BYTES + 1];
        let err = validate_scene(&too_large);
        assert_eq!(
            err.map(|_| ()),
            Err(MotionError::new("scene_too_large", ""))
        );
        // Exactly the limit is accepted when the JSON itself is valid.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/motion-scenes.json");
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let scene = doc
            .get("validation")
            .and_then(Value::as_array)
            .and_then(|cases| cases.first())
            .and_then(|case| case.get("scene"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut valid = serde_json::to_vec(&scene).unwrap_or_default();
        valid.resize(MAX_SCENE_BYTES, b' ');
        assert!(
            validate_scene(&valid).is_ok(),
            "exactly 512 KiB must be accepted"
        );
    }

    #[test]
    fn nonfinite_numbers_are_rejected() {
        for raw in [
            &b"{\"schema\":NaN}"[..],
            &b"{\"schema\":Infinity}"[..],
            &b"{\"durationFrames\":1e999}"[..],
        ] {
            assert!(validate_scene(raw).is_err(), "input must be rejected");
        }
    }

    #[test]
    fn semantic_errors_carry_a_json_pointer() {
        let raw = br##"{"schema":1,"width":1920,"height":1080,"fps":30,"durationFrames":90,
            "background":"#ffd382","seed":1,"assets":[],"scenes":[{"id":"a","name":"A",
            "startFrame":0,"durationFrames":90,"layers":[{"id":"dot","type":"shape","name":"Dot",
            "z":0,"inFrame":0,"outFrameExclusive":90,"box":[0,0,10,10],"shape":"ellipse",
            "fill":"#ff8a00","keys":{"opacity":[{"frame":0,"value":1.5,"ease":"linear"}]}}]}]}"##;
        let err = validate_scene(raw);
        assert_eq!(
            err,
            Err(MotionError::new(
                "opacity_out_of_range",
                "/scenes/0/layers/0/keys/opacity/0/value"
            ))
        );
    }

    #[test]
    fn keys_accept_only_the_known_properties() {
        let unknown = br##"{"schema":1,"width":1920,"height":1080,"fps":30,
            "durationFrames":90,"background":"#ffd382","seed":1,"assets":[],
            "scenes":[{"id":"a","name":"A","startFrame":0,"durationFrames":90,
            "layers":[{"id":"dot","type":"shape","name":"Dot","z":0,"inFrame":0,
            "outFrameExclusive":90,"box":[0,0,10,10],"shape":"ellipse","fill":"#ff8a00",
            "keys":{"skewX":[{"frame":0,"value":1,"ease":"linear"}]}}]}]}"##;
        let err = validate_scene(unknown);
        assert_eq!(
            err.map(|_| ()).map_err(|e| e.code()),
            Err("unknown_property")
        );
        let known = br##"{"schema":1,"width":1920,"height":1080,"fps":30,
            "durationFrames":90,"background":"#ffd382","seed":1,"assets":[],
            "scenes":[{"id":"a","name":"A","startFrame":0,"durationFrames":90,
            "layers":[{"id":"dot","type":"shape","name":"Dot","z":0,"inFrame":0,
            "outFrameExclusive":90,"box":[0,0,10,10],"shape":"ellipse","fill":"#ff8a00",
            "keys":{"opacity":[{"frame":0,"value":1,"ease":"linear"}]}}]}]}"##;
        assert!(validate_scene(known).is_ok());
    }
}
