//! Typed Motion scene representation shared by schema 1 and schema 2.

use serde::{Deserialize, Serialize};

/// A Motion scene body (schema 1 or schema 2 fields).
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

/// Opaque tenant file reference used by image layers.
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

/// One shot of the film.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Shot {
    pub id: String,
    pub name: String,
    pub start_frame: i64,
    pub duration_frames: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<Transition>,
    pub layers: Vec<Layer>,
}

/// Incoming-scene transition (schema 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Transition {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    pub duration_frames: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ease: Option<Ease>,
}

/// One layer of a shot.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Keys>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<Style>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Paint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<Stroke>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<Radius>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selectable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Shadow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<Mask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animate: Option<Animate>,
}

impl Layer {
    /// Box `[left, top, width, height]` as f64 (validated to have four finite values).
    #[must_use]
    pub fn box_f64(&self) -> [f64; 4] {
        let left = self.box_rect.first().copied().unwrap_or(0.0);
        let top = self.box_rect.get(1).copied().unwrap_or(0.0);
        let width = self.box_rect.get(2).copied().unwrap_or(0.0);
        let height = self.box_rect.get(3).copied().unwrap_or(0.0);
        [left, top, width, height]
    }

    /// Whether hit-testing may choose this layer (schema-1 layers are all selectable).
    #[must_use]
    pub fn is_selectable(&self) -> bool {
        self.selectable.unwrap_or(true)
    }

    /// Whether this layer has select: "group".
    #[must_use]
    pub fn selects_group(&self) -> bool {
        self.select.as_deref() == Some("group")
    }
}

/// Text style fields; schema-2 layout controls are optional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Style {
    pub font: String,
    pub size: f64,
    pub weight: f64,
    pub fill: Paint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter_spacing: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u32>,
}

/// Paint: a color string or a gradient.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Paint {
    Color(String),
    Gradient(Gradient),
}

/// Linear or radial gradient in box space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Gradient {
    Linear {
        from: [f64; 2],
        to: [f64; 2],
        stops: Vec<Stop>,
    },
    Radial {
        center: [f64; 2],
        radius: f64,
        stops: Vec<Stop>,
    },
}

/// One gradient stop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stop {
    pub offset: f64,
    pub color: String,
}

/// Outline stroke properties (schema 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stroke {
    pub color: String,
    pub width: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dash: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dash_offset: Option<f64>,
}

/// Corner radius: one number or `[tl, tr, br, bl]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Radius {
    Uniform(f64),
    Corners([f64; 4]),
}

impl Radius {
    /// Expand to `[tl, tr, br, bl]`.
    #[must_use]
    pub fn corners(&self) -> [f64; 4] {
        match self {
            Self::Uniform(r) => [*r; 4],
            Self::Corners(r) => *r,
        }
    }
}

/// Drop shadow parameters (stage space, schema 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Shadow {
    pub color: String,
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur: f64,
}

/// Alpha mask reference (schema 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mask {
    pub layer: String,
    pub mode: String,
}

/// Layer keyed properties.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Keys {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_x: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_y: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_x: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_y: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<Vec<Key>>,
}

/// One keyframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Key {
    pub frame: i64,
    pub value: f64,
    pub ease: Ease,
}

/// An ease name or a schema-2 easing configuration object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Ease {
    Named(String),
    Config(EaseConfig),
}

/// Schema-2 easing object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EaseConfig {
    CubicBezier([f64; 4]),
    Spring {
        stiffness: f64,
        damping: f64,
        mass: f64,
    },
}

/// Text animation configuration (schema 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Animate {
    pub by: String,
    pub stagger: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
    #[serde(default)]
    pub keys: UnitKeys,
}

/// Unit keyed properties for text animation.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnitKeys {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_x: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_y: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Vec<Key>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<Vec<Key>>,
}
