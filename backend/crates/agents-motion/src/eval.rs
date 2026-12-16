//! Frame evaluation: poses, world matrices, text units and shot transitions (§11.12).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::detmath::{cos_deg, sin_deg};
use crate::drawlist::{Affine, DrawList};
use crate::ease::eval_ease;
use crate::error::EngineError;
use crate::fonts::Fonts;
use crate::geometry::{Bounds, Hit};
use crate::raster::{RenderTarget, RgbaFrame, Stills};
use crate::schema::{Ease, Key, Layer, Scene};
use crate::text::{TextLayout, layout_text_layers};

/// A layer's pose at a frame.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pose {
    pub translate_x: f64,
    pub translate_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation: f64,
    pub opacity: f64,
    pub blur: f64,
    pub visible: bool,
    pub effective_opacity: f64,
    pub world: Affine,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units: Option<Vec<UnitPose>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_count: Option<usize>,
}

/// One animated text unit's evaluated values.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitPose {
    pub unit: usize,
    pub delay: i64,
    pub translate_x: f64,
    pub translate_y: f64,
    pub scale: f64,
    pub rotation: f64,
    pub opacity: f64,
    #[serde(skip)]
    pub transform: Affine,
}

/// One layer evaluated at a frame with resolved ancestor effects.
#[derive(Debug, Clone)]
pub(crate) struct LayerState {
    pub translate_x: f64,
    pub translate_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation: f64,
    pub opacity: f64,
    pub blur: f64,
    pub world: Affine,
    pub visible: bool,
    pub effective_opacity: f64,
    pub units: Option<Vec<UnitPose>>,
}

/// One layer's evaluated pose in an `EvaluatedFrame`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluatedLayer {
    pub layer_id: String,
    pub pose: Pose,
}

/// Transition state for a frame inside an incoming scene's transition window.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionInfo {
    #[serde(rename = "type")]
    pub kind: String,
    pub progress: f64,
    pub incoming: String,
    pub outgoing: String,
    pub outgoing_frame: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incoming_opacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incoming_offset: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outgoing_offset: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal: Option<[f64; 4]>,
}

/// Result of evaluating one frame.
#[derive(Debug, Clone)]
pub struct EvaluatedFrame {
    pub frame: u32,
    pub scene_id: String,
    pub scene_offset_frames: i64,
    pub transition: Option<TransitionInfo>,
    pub layers: Vec<EvaluatedLayer>,
}

/// A validated scene with its text layouts prepared once.
#[derive(Debug, Clone)]
pub struct Film {
    pub(crate) scene: Scene,
    pub(crate) layouts: BTreeMap<String, TextLayout>,
    pub(crate) parents: Vec<Vec<Option<usize>>>,
    pub(crate) locations: BTreeMap<String, (usize, usize)>,
}

/// Default numeric values before keys are applied.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawPose {
    pub translate_x: f64,
    pub translate_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation: f64,
    pub opacity: f64,
    pub blur: f64,
}

/// Evaluate one keyed property at a possibly fractional frame.
pub(crate) fn value_at(keys: Option<&[Key]>, frame: f64, fallback: f64) -> f64 {
    let Some(keys) = keys else {
        return fallback;
    };
    let Some(first) = keys.first() else {
        return fallback;
    };
    if frame <= first.frame as f64 {
        return first.value;
    }
    for pair in keys.windows(2) {
        let Some(from) = pair.first() else { continue };
        let Some(to) = pair.get(1) else { continue };
        if frame < to.frame as f64 {
            let span = (to.frame - from.frame) as f64;
            let t = (frame - from.frame as f64) / span;
            let eased = eval_ease(&from.ease, t, span.max(1.0) as i64);
            return from.value + (to.value - from.value) * eased;
        }
    }
    keys.last().map_or(fallback, |last| last.value)
}

fn raw_pose(layer: &Layer, local: i64) -> RawPose {
    let keys = layer.keys.as_ref();
    let f = local as f64;
    let opacity = value_at(keys.and_then(|k| k.opacity.as_deref()), f, 1.0).clamp(0.0, 1.0);
    RawPose {
        translate_x: value_at(keys.and_then(|k| k.translate_x.as_deref()), f, 0.0),
        translate_y: value_at(keys.and_then(|k| k.translate_y.as_deref()), f, 0.0),
        scale_x: value_at(keys.and_then(|k| k.scale_x.as_deref()), f, 1.0),
        scale_y: value_at(keys.and_then(|k| k.scale_y.as_deref()), f, 1.0),
        rotation: value_at(keys.and_then(|k| k.rotation.as_deref()), f, 0.0),
        opacity,
        blur: value_at(keys.and_then(|k| k.blur.as_deref()), f, 0.0),
    }
}

fn local_matrix(layer: &Layer, pose: RawPose) -> Affine {
    let [left, top, width, height] = layer.box_f64();
    let cx = left + width / 2.0;
    let cy = top + height / 2.0;
    let cos = cos_deg(pose.rotation);
    let sin = sin_deg(pose.rotation);
    let a = cos * pose.scale_x;
    let b = sin * pose.scale_x;
    let c = -sin * pose.scale_y;
    let d = cos * pose.scale_y;
    Affine {
        a,
        b,
        c,
        d,
        e: cx + pose.translate_x - (a * cx + c * cy),
        f: cy + pose.translate_y - (b * cx + d * cy),
    }
}

fn unit_transform(center: [f64; 2], tx: f64, ty: f64, rotation: f64, scale: f64) -> Affine {
    let cos = cos_deg(rotation);
    let sin = sin_deg(rotation);
    let a = cos * scale;
    let b = sin * scale;
    let c = -sin * scale;
    let d = cos * scale;
    let cx = center.first().copied().unwrap_or(0.0);
    let cy = center.get(1).copied().unwrap_or(0.0);
    Affine {
        a,
        b,
        c,
        d,
        e: cx + tx - (a * cx + c * cy),
        f: cy + ty - (b * cx + d * cy),
    }
}

fn evaluate_units(film: &Film, layer: &Layer, local: i64) -> Option<Vec<UnitPose>> {
    let animate = layer.animate.as_ref()?;
    let layout = film.layouts.get(&layer.id)?;
    let n = layout.units.len();
    let stagger = animate.stagger;
    let reverse = animate.order.as_deref() == Some("reverse");
    let mut out = Vec::with_capacity(n);
    for (index, unit_layout) in layout.units.iter().enumerate() {
        let rank = if reverse {
            n.saturating_sub(1).saturating_sub(index)
        } else {
            index
        };
        let delay = stagger.saturating_mul(i64::try_from(rank).unwrap_or(i64::MAX));
        let frame = local.saturating_sub(delay) as f64;
        let keys = Some(&animate.keys);
        let translate_x = value_at(keys.and_then(|k| k.translate_x.as_deref()), frame, 0.0);
        let translate_y = value_at(keys.and_then(|k| k.translate_y.as_deref()), frame, 0.0);
        let scale = value_at(keys.and_then(|k| k.scale.as_deref()), frame, 1.0);
        let rotation = value_at(keys.and_then(|k| k.rotation.as_deref()), frame, 0.0);
        let opacity = value_at(keys.and_then(|k| k.opacity.as_deref()), frame, 1.0).clamp(0.0, 1.0);
        let transform = unit_transform(
            unit_layout.center,
            translate_x,
            translate_y,
            rotation,
            scale,
        );
        out.push(UnitPose {
            unit: index,
            delay,
            translate_x,
            translate_y,
            scale,
            rotation,
            opacity,
            transform,
        });
    }
    Some(out)
}

impl Film {
    /// Validate/prepare text layout for a scene.
    ///
    /// # Errors
    /// Returns `font_unavailable` when a required packaged face is missing or mismatched.
    pub fn prepare(scene: Scene, fonts: &Fonts) -> Result<Self, EngineError> {
        let layouts = layout_text_layers(&scene, fonts)?;
        let mut parents = Vec::with_capacity(scene.scenes.len());
        let mut locations = BTreeMap::new();
        for (shot_index, shot) in scene.scenes.iter().enumerate() {
            let mut shot_parents = Vec::with_capacity(shot.layers.len());
            for (layer_index, layer) in shot.layers.iter().enumerate() {
                locations.insert(layer.id.clone(), (shot_index, layer_index));
                let parent_index = layer.parent.as_deref().and_then(|parent_id| {
                    shot.layers
                        .iter()
                        .position(|candidate| candidate.id == parent_id)
                });
                shot_parents.push(parent_index);
            }
            parents.push(shot_parents);
        }
        Ok(Self {
            scene,
            layouts,
            parents,
            locations,
        })
    }

    /// The validated scene backing this film.
    #[must_use]
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Declared dimensions of an asset id, if present.
    #[must_use]
    pub fn asset_dimensions(&self, asset_id: &str) -> Option<(u32, u32)> {
        self.scene
            .assets
            .iter()
            .find(|asset| asset.id == asset_id)
            .map(|asset| (asset.width, asset.height))
    }

    /// Total film length in frames.
    #[must_use]
    pub fn duration_frames(&self) -> u32 {
        u32::try_from(self.scene.duration_frames.max(0)).unwrap_or(u32::MAX)
    }

    /// The scene owning a film frame.
    #[must_use]
    pub fn shot_at(&self, frame: u32) -> Option<&str> {
        let frame_i = i64::from(frame);
        self.shot_index_at(frame_i)
            .and_then(|idx| self.scene.scenes.get(idx))
            .map(|shot| shot.id.as_str())
    }

    pub(crate) fn shot_index_at(&self, frame: i64) -> Option<usize> {
        if frame < 0 || frame >= self.scene.duration_frames {
            return None;
        }
        self.scene.scenes.iter().position(|shot| {
            frame >= shot.start_frame && frame < shot.start_frame + shot.duration_frames
        })
    }

    pub(crate) fn evaluate_states(&self, shot_index: usize, local: i64) -> Vec<LayerState> {
        let Some(shot) = self.scene.scenes.get(shot_index) else {
            return Vec::new();
        };
        let n = shot.layers.len();
        let parents = self
            .parents
            .get(shot_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let on_screen = local >= 0 && local < shot.duration_frames;
        let mut raw = Vec::with_capacity(n);
        for layer in &shot.layers {
            raw.push((
                raw_pose(layer, local),
                local_matrix(layer, raw_pose(layer, local)),
            ));
        }
        let mut states: Vec<LayerState> = Vec::with_capacity(n);
        for (index, layer) in shot.layers.iter().enumerate() {
            let (pose, matrix) = match raw.get(index) {
                Some(value) => *value,
                None => (raw_pose(layer, local), Affine::IDENTITY),
            };
            let parent_index = parents.get(index).copied().flatten();
            let parent_state = parent_index.and_then(|parent| states.get(parent));
            let world = match parent_state {
                Some(parent) => parent.world.multiply(matrix),
                None => matrix,
            };
            let own_visible =
                on_screen && local >= layer.in_frame && local < layer.out_frame_exclusive;
            let visible = own_visible && parent_state.is_none_or(|parent| parent.visible);
            let effective_opacity = match parent_state {
                Some(parent) => parent.effective_opacity * pose.opacity,
                None => pose.opacity,
            };
            let units = evaluate_units(self, layer, local);
            states.push(LayerState {
                translate_x: pose.translate_x,
                translate_y: pose.translate_y,
                scale_x: pose.scale_x,
                scale_y: pose.scale_y,
                rotation: pose.rotation,
                opacity: pose.opacity,
                blur: pose.blur,
                world,
                visible,
                effective_opacity,
                units,
            });
        }
        states
    }

    fn pose_from_state(&self, _layer: &Layer, state: &LayerState) -> Pose {
        let (units, unit_count) = match &state.units {
            Some(units) => (Some(units.clone()), Some(units.len())),
            None => (None, None),
        };
        Pose {
            translate_x: state.translate_x,
            translate_y: state.translate_y,
            scale_x: state.scale_x,
            scale_y: state.scale_y,
            rotation: state.rotation,
            opacity: state.opacity,
            blur: state.blur,
            visible: state.visible,
            effective_opacity: state.effective_opacity,
            world: state.world,
            units,
            unit_count,
        }
    }

    /// Evaluate one layer at a film frame; `None` outside the film or unknown layer.
    #[must_use]
    pub fn pose(&self, frame: u32, layer_id: &str) -> Option<Pose> {
        let frame_i = i64::from(frame);
        if frame_i < 0 || frame_i >= self.scene.duration_frames {
            return None;
        }
        let (shot_index, layer_index) = self.locations.get(layer_id).copied()?;
        let shot = self.scene.scenes.get(shot_index)?;
        let layer = shot.layers.get(layer_index)?;
        let local = frame_i - shot.start_frame;
        let states = self.evaluate_states(shot_index, local);
        let state = states.get(layer_index)?;
        Some(self.pose_from_state(layer, state))
    }

    /// Evaluate the film frame.
    ///
    /// # Errors
    /// Returns `frame_out_of_range` for a frame at or past the duration.
    pub fn evaluate(&self, frame: u32) -> Result<EvaluatedFrame, EngineError> {
        let frame_i = i64::from(frame);
        if frame_i < 0 || frame_i >= self.scene.duration_frames {
            return Err(EngineError::new("frame_out_of_range"));
        }
        let shot_index = self
            .shot_index_at(frame_i)
            .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
        let shot = self
            .scene
            .scenes
            .get(shot_index)
            .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
        let local = frame_i - shot.start_frame;
        let transition = self.transition_at_internal(frame);
        let states = self.evaluate_states(shot_index, local);
        let mut layers = Vec::with_capacity(states.len());
        for (layer, state) in shot.layers.iter().zip(states.iter()) {
            layers.push(EvaluatedLayer {
                layer_id: layer.id.clone(),
                pose: self.pose_from_state(layer, state),
            });
        }
        Ok(EvaluatedFrame {
            frame,
            scene_id: shot.id.clone(),
            scene_offset_frames: local,
            transition,
            layers,
        })
    }

    /// Transition descriptor when `frame` is inside an incoming transition window.
    #[must_use]
    pub fn transition_at(&self, frame: u32) -> Option<TransitionInfo> {
        self.transition_at_internal(frame)
    }

    fn transition_at_internal(&self, frame: u32) -> Option<TransitionInfo> {
        let frame_i = i64::from(frame);
        let shot_index = self.shot_index_at(frame_i)?;
        let shot = self.scene.scenes.get(shot_index)?;
        let transition = shot.transition.as_ref()?;
        let local = frame_i - shot.start_frame;
        let duration = transition.duration_frames;
        if local < 0 || local >= duration {
            return None;
        }
        let previous = self.scene.scenes.get(shot_index.checked_sub(1)?)?;
        let ease = transition
            .ease
            .clone()
            .unwrap_or_else(|| Ease::Named("linear".to_owned()));
        let t = (local + 1) as f64 / (duration + 1) as f64;
        let progress = eval_ease(&ease, t, duration + 1).clamp(0.0, 1.0);
        let (width, height) = (self.scene.width as f64, self.scene.height as f64);
        let dir = direction_vector(transition.direction.as_deref());
        let mut info = TransitionInfo {
            kind: transition.kind.clone(),
            progress,
            incoming: shot.id.clone(),
            outgoing: previous.id.clone(),
            outgoing_frame: previous.duration_frames - 1,
            direction: transition.direction.clone(),
            incoming_opacity: None,
            incoming_offset: None,
            outgoing_offset: None,
            reveal: None,
        };
        match transition.kind.as_str() {
            "fade" => {
                info.incoming_opacity = Some(progress);
            }
            "slide" => {
                info.incoming_offset = Some([
                    -(1.0 - progress) * dir.0 * width,
                    -(1.0 - progress) * dir.1 * height,
                ]);
                info.outgoing_offset = Some([0.0, 0.0]);
            }
            "push" => {
                info.incoming_offset = Some([
                    -(1.0 - progress) * dir.0 * width,
                    -(1.0 - progress) * dir.1 * height,
                ]);
                info.outgoing_offset = Some([progress * dir.0 * width, progress * dir.1 * height]);
            }
            "wipe" => {
                let reveal = match transition.direction.as_deref() {
                    Some("left") => [width * (1.0 - progress), 0.0, width * progress, height],
                    Some("right") => [0.0, 0.0, width * progress, height],
                    Some("up") => [0.0, height * (1.0 - progress), width, height * progress],
                    _ => [0.0, 0.0, width, height * progress],
                };
                info.reveal = Some(reveal);
            }
            _ => {}
        }
        Some(info)
    }

    /// Evaluate the canonical draw list for a frame.
    ///
    /// # Errors
    /// Returns `frame_out_of_range` at or past the film duration.
    pub fn draw_list(&self, frame: u32) -> Result<DrawList, EngineError> {
        crate::build::draw_list(self, frame)
    }

    /// Rasterise a frame to straight RGBA8 with opaque alpha.
    ///
    /// # Errors
    /// Returns `frame_out_of_range`, `invalid_render_target`, `asset_unavailable` or
    /// `font_unavailable`.
    pub fn render(
        &self,
        frame: u32,
        stills: &Stills,
        target: RenderTarget,
    ) -> Result<RgbaFrame, EngineError> {
        crate::raster::render_frame(self, frame, stills, target)
    }

    /// Hit-test a normalized stage point at a frame.
    #[must_use]
    pub fn hit_test(&self, frame: u32, point: [f64; 2]) -> Vec<Hit> {
        crate::geometry::hit_test(self, frame, point)
    }

    /// Bounds of one layer at a frame.
    #[must_use]
    pub fn bounds(&self, frame: u32, layer_id: &str) -> Option<Bounds> {
        crate::geometry::bounds(self, frame, layer_id)
    }

    /// Project a normalized box-local point to normalized stage coordinates.
    #[must_use]
    pub fn project(&self, frame: u32, layer_id: &str, local: [f64; 2]) -> Option<[f64; 2]> {
        crate::geometry::project(self, frame, layer_id, local)
    }
}

pub(crate) fn direction_vector(direction: Option<&str>) -> (f64, f64) {
    match direction {
        Some("left") => (-1.0, 0.0),
        Some("right") => (1.0, 0.0),
        Some("up") => (0.0, -1.0),
        Some("down") => (0.0, 1.0),
        _ => (0.0, 0.0),
    }
}
