//! Draw-list construction from evaluated layer states.

use std::collections::BTreeSet;

use crate::drawlist::{
    Affine, DrawList, DrawNode, DrawPaint, DrawShadow, DrawStroke, GlyphOutline, MaskNode,
    parse_color, resolve_paint,
};
use crate::error::EngineError;
use crate::eval::{Film, LayerState};
use crate::path::{PathCommand, ellipse, parse_svg_path, rounded_rect};
use crate::schema::{Layer, Shot};

pub(crate) fn draw_list(film: &Film, frame: u32) -> Result<DrawList, EngineError> {
    let frame_i = i64::from(frame);
    if frame_i < 0 || frame_i >= film.scene.duration_frames {
        return Err(EngineError::new("frame_out_of_range"));
    }
    let shot_index = film
        .shot_index_at(frame_i)
        .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
    if let Some(info) = film.transition_at(frame) {
        let previous_index = shot_index
            .checked_sub(1)
            .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
        let previous = film
            .scene
            .scenes
            .get(previous_index)
            .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
        let current = film
            .scene
            .scenes
            .get(shot_index)
            .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
        let local = frame_i - current.start_frame;
        let mut outgoing = build_scene(film, previous_index, previous.duration_frames - 1)?;
        let mut incoming = build_scene(film, shot_index, local)?;
        if let Some(offset) = info.outgoing_offset {
            outgoing.root_transform = Affine::translate(offset[0], offset[1]);
        }
        if let Some(offset) = info.incoming_offset {
            incoming.root_transform = Affine::translate(offset[0], offset[1]);
        }
        let node = DrawNode::Transition {
            kind: info.kind,
            direction: info.direction,
            progress: info.progress,
            reveal: info.reveal,
            fade_opacity: info.incoming_opacity,
            outgoing: Box::new(outgoing),
            incoming: Box::new(incoming),
        };
        return Ok(DrawList {
            root_transform: Affine::IDENTITY,
            nodes: vec![node],
        });
    }
    let shot = film
        .scene
        .scenes
        .get(shot_index)
        .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
    let local = frame_i - shot.start_frame;
    build_scene(film, shot_index, local)
}

fn build_scene(film: &Film, shot_index: usize, local: i64) -> Result<DrawList, EngineError> {
    let shot = film
        .scene
        .scenes
        .get(shot_index)
        .ok_or_else(|| EngineError::new("frame_out_of_range"))?;
    let states = film.evaluate_states(shot_index, local);
    let mask_sources = mask_source_indices(shot);
    let width = film.scene.width as f64;
    let height = film.scene.height as f64;
    let background = parse_color(&film.scene.background);
    let background_node = DrawNode::Fill {
        world: Affine::IDENTITY,
        path: rounded_rect(0.0, 0.0, width, height, [0.0; 4]),
        paint: DrawPaint::Color(background),
        opacity: 1.0,
        blend: "normal".to_owned(),
        mask: None,
        shadow: None,
        blur: 0.0,
    };
    let mut nodes = vec![background_node];
    let children = build_children(film, shot, &states, None, &mask_sources, false)?;
    nodes.extend(children);
    Ok(DrawList {
        root_transform: Affine::IDENTITY,
        nodes,
    })
}

fn mask_source_indices(shot: &Shot) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for layer in &shot.layers {
        if let Some(mask) = &layer.mask
            && let Some(index) = shot.layers.iter().position(|l| l.id == mask.layer)
        {
            out.insert(index);
        }
    }
    out
}

fn build_children(
    film: &Film,
    shot: &Shot,
    states: &[LayerState],
    parent_index: Option<usize>,
    mask_sources: &BTreeSet<usize>,
    mask_source_mode: bool,
) -> Result<Vec<DrawNode>, EngineError> {
    let parents = shot
        .layers
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let parent = film
                .parents
                .get(film.shot_index_for_shot(shot))
                .and_then(|p| p.get(*index))
                .copied()
                .flatten();
            parent == parent_index
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut indices = parents;
    indices.sort_by(|a, b| {
        let za = shot.layers.get(*a).map_or(0, |l| l.z);
        let zb = shot.layers.get(*b).map_or(0, |l| l.z);
        za.cmp(&zb).then(a.cmp(b))
    });
    let mut out = Vec::new();
    for index in indices {
        if !mask_source_mode && mask_sources.contains(&index) {
            continue;
        }
        let Some(layer) = shot.layers.get(index) else {
            continue;
        };
        let Some(state) = states.get(index) else {
            continue;
        };
        if !mask_source_mode && !state.visible {
            continue;
        }
        if let Some(node) = build_layer_node(
            film,
            shot,
            states,
            index,
            layer,
            state,
            mask_sources,
            mask_source_mode,
        )? {
            out.push(node);
        }
    }
    Ok(out)
}

fn resolve_mask(
    film: &Film,
    shot: &Shot,
    states: &[LayerState],
    layer: &Layer,
    mask_sources: &BTreeSet<usize>,
) -> Result<Option<MaskNode>, EngineError> {
    let Some(mask) = &layer.mask else {
        return Ok(None);
    };
    let Some(source_index) = shot.layers.iter().position(|l| l.id == mask.layer) else {
        return Ok(None);
    };
    let Some(source) = shot.layers.get(source_index) else {
        return Ok(None);
    };
    let Some(source_state) = states.get(source_index) else {
        return Ok(None);
    };
    let node = build_layer_node(
        film,
        shot,
        states,
        source_index,
        source,
        source_state,
        mask_sources,
        true,
    )?;
    let Some(node) = node else {
        return Ok(None);
    };
    Ok(Some(MaskNode {
        source_id: Some(mask.layer.clone()),
        source: Box::new(node),
        inverted: mask.mode == "alphaInverted",
    }))
}

fn resolve_shadow(layer: &Layer) -> Option<DrawShadow> {
    layer.shadow.as_ref().map(|shadow| DrawShadow {
        color: parse_color(&shadow.color),
        offset_x: shadow.offset_x,
        offset_y: shadow.offset_y,
        blur: shadow.blur,
    })
}

fn resolve_stroke(layer: &Layer) -> Option<DrawStroke> {
    layer.stroke.as_ref().map(|stroke| DrawStroke {
        color: parse_color(&stroke.color),
        width: stroke.width,
        join: stroke.join.clone().unwrap_or_else(|| "miter".to_owned()),
        cap: stroke.cap.clone().unwrap_or_else(|| "butt".to_owned()),
        dash: stroke.dash.clone().unwrap_or_default(),
        dash_offset: stroke.dash_offset.unwrap_or(0.0),
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "one argument per evaluated layer input"
)]
fn build_layer_node(
    film: &Film,
    shot: &Shot,
    states: &[LayerState],
    index: usize,
    layer: &Layer,
    state: &LayerState,
    mask_sources: &BTreeSet<usize>,
    mask_source_mode: bool,
) -> Result<Option<DrawNode>, EngineError> {
    let opacity = if mask_source_mode {
        if state.visible { state.opacity } else { 0.0 }
    } else {
        state.opacity
    };
    let blend = if mask_source_mode {
        "normal".to_owned()
    } else {
        layer.blend.clone().unwrap_or_else(|| "normal".to_owned())
    };
    let shadow = if mask_source_mode {
        None
    } else {
        resolve_shadow(layer)
    };
    let mask = if mask_source_mode {
        None
    } else {
        resolve_mask(film, shot, states, layer, mask_sources)?
    };
    let blur = state.blur.clamp(0.0, 64.0);
    let world = state.world;
    match layer.layer_type.as_str() {
        "group" => {
            let shot_index = film.shot_index_for_shot(shot);
            let children =
                build_group_children(film, shot, shot_index, states, index, mask_sources)?;
            let clip = if layer.clip == Some(true) {
                Some(layer.box_f64())
            } else {
                None
            };
            Ok(Some(DrawNode::Group {
                world,
                opacity,
                blend,
                clip,
                mask,
                shadow,
                blur,
                children,
            }))
        }
        "shape" => {
            let box_rect = layer.box_f64();
            let path = shape_path(layer, box_rect);
            let fill = layer
                .fill
                .as_ref()
                .map(|paint| resolve_paint(paint, box_rect));
            let stroke = resolve_stroke(layer);
            let mut nodes = Vec::new();
            if let Some(paint) = fill {
                nodes.push(DrawNode::Fill {
                    world,
                    path: path.clone(),
                    paint,
                    opacity: 1.0,
                    blend: "normal".to_owned(),
                    mask: None,
                    shadow: None,
                    blur: 0.0,
                });
            }
            if let Some(stroke) = stroke {
                nodes.push(DrawNode::Stroke {
                    world,
                    path: path.clone(),
                    stroke,
                    opacity: 1.0,
                    blend: "normal".to_owned(),
                    mask: None,
                    shadow: None,
                    blur: 0.0,
                });
            }
            if nodes.len() > 1 {
                Ok(Some(DrawNode::Group {
                    world,
                    opacity,
                    blend,
                    clip: None,
                    mask,
                    shadow,
                    blur,
                    children: nodes,
                }))
            } else if let Some(first) = nodes.pop() {
                match first {
                    DrawNode::Fill {
                        world, path, paint, ..
                    } => Ok(Some(DrawNode::Fill {
                        world,
                        path,
                        paint,
                        opacity,
                        blend,
                        mask,
                        shadow,
                        blur,
                    })),
                    DrawNode::Stroke {
                        world,
                        path,
                        stroke,
                        ..
                    } => Ok(Some(DrawNode::Stroke {
                        world,
                        path,
                        stroke,
                        opacity,
                        blend,
                        mask,
                        shadow,
                        blur,
                    })),
                    other => Ok(Some(other)),
                }
            } else {
                Ok(None)
            }
        }
        "text" => {
            let Some(style) = &layer.style else {
                return Ok(None);
            };
            let layout = film.layouts.get(&layer.id).cloned().unwrap_or_default();
            let outlines = layout
                .glyphs
                .iter()
                .map(|glyph| GlyphOutline {
                    unit: glyph.unit,
                    path: glyph.path.clone(),
                })
                .collect();
            let (unit_transforms, unit_opacities) = match &state.units {
                Some(units) => (
                    units.iter().map(|unit| unit.transform).collect(),
                    units.iter().map(|unit| unit.opacity).collect(),
                ),
                None => (vec![Affine::IDENTITY], vec![1.0]),
            };
            let box_rect = layer.box_f64();
            let paint = resolve_paint(&style.fill, box_rect);
            Ok(Some(DrawNode::Glyphs {
                world,
                unit_transforms,
                unit_opacities,
                outlines,
                paint,
                opacity,
                blend,
                mask,
                shadow,
                blur,
            }))
        }
        "image" => {
            let Some(asset_id) = layer.asset.as_ref() else {
                return Ok(None);
            };
            let Some(asset) = film.scene.assets.iter().find(|a| &a.id == asset_id) else {
                return Ok(None);
            };
            let (src, dst) = image_rects(layer, asset.width, asset.height);
            let radius = layer
                .radius
                .as_ref()
                .map(|r| r.corners())
                .unwrap_or([0.0; 4]);
            Ok(Some(DrawNode::Image {
                world,
                asset_id: asset_id.clone(),
                src,
                dst,
                radius,
                opacity,
                blend,
                mask,
                shadow,
                blur,
            }))
        }
        _ => Ok(None),
    }
}

fn build_group_children(
    film: &Film,
    shot: &Shot,
    shot_index: usize,
    states: &[LayerState],
    parent_index: usize,
    mask_sources: &BTreeSet<usize>,
) -> Result<Vec<DrawNode>, EngineError> {
    let parents = film
        .parents
        .get(shot_index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut indices = shot
        .layers
        .iter()
        .enumerate()
        .filter(|(index, _)| parents.get(*index).copied().flatten() == Some(parent_index))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    indices.sort_by(|a, b| {
        let za = shot.layers.get(*a).map_or(0, |l| l.z);
        let zb = shot.layers.get(*b).map_or(0, |l| l.z);
        za.cmp(&zb).then(a.cmp(b))
    });
    let mut out = Vec::new();
    for index in indices {
        if mask_sources.contains(&index) {
            continue;
        }
        let Some(layer) = shot.layers.get(index) else {
            continue;
        };
        let Some(state) = states.get(index) else {
            continue;
        };
        if !state.visible {
            continue;
        }
        if let Some(node) =
            build_layer_node(film, shot, states, index, layer, state, mask_sources, false)?
        {
            out.push(node);
        }
    }
    Ok(out)
}

fn shape_path(layer: &Layer, box_rect: [f64; 4]) -> Vec<PathCommand> {
    let left = box_rect.first().copied().unwrap_or(0.0);
    let top = box_rect.get(1).copied().unwrap_or(0.0);
    let width = box_rect.get(2).copied().unwrap_or(0.0);
    let height = box_rect.get(3).copied().unwrap_or(0.0);
    match layer.shape.as_deref() {
        Some("ellipse") => ellipse(
            left + width / 2.0,
            top + height / 2.0,
            width / 2.0,
            height / 2.0,
        ),
        Some("path") => {
            let local = parse_svg_path(layer.path.as_deref().unwrap_or(""));
            local
                .into_iter()
                .map(|command| translate_command(&command, left, top))
                .collect()
        }
        _ => {
            let radii = layer
                .radius
                .as_ref()
                .map(|radius| radius.corners())
                .unwrap_or([0.0; 4]);
            rounded_rect(left, top, width, height, radii)
        }
    }
}

fn translate_command(command: &PathCommand, dx: f64, dy: f64) -> PathCommand {
    let map = |p: [f64; 2]| {
        [
            p.first().copied().unwrap_or(0.0) + dx,
            p.get(1).copied().unwrap_or(0.0) + dy,
        ]
    };
    match command {
        PathCommand::MoveTo(p) => PathCommand::MoveTo(map(*p)),
        PathCommand::LineTo(p) => PathCommand::LineTo(map(*p)),
        PathCommand::QuadTo(c, p) => PathCommand::QuadTo(map(*c), map(*p)),
        PathCommand::CubicTo(c1, c2, p) => PathCommand::CubicTo(map(*c1), map(*c2), map(*p)),
        PathCommand::Close => PathCommand::Close,
    }
}

/// Compute image source crop and destination rectangle in stage pixels.
pub(crate) fn image_rects(
    layer: &Layer,
    asset_width: u32,
    asset_height: u32,
) -> ([f64; 4], [f64; 4]) {
    let [left, top, width, height] = layer.box_f64();
    let crop = layer.crop.as_deref().unwrap_or(&[0, 0, 0, 0]);
    let (cx, cy, cw, ch) = if crop.len() == 4 {
        (
            crop.first().copied().unwrap_or(0) as f64,
            crop.get(1).copied().unwrap_or(0) as f64,
            crop.get(2).copied().unwrap_or(0) as f64,
            crop.get(3).copied().unwrap_or(0) as f64,
        )
    } else {
        (0.0, 0.0, f64::from(asset_width), f64::from(asset_height))
    };
    let fit = layer.fit.as_deref().unwrap_or("contain");
    match fit {
        "fill" => ([cx, cy, cw, ch], [left, top, width, height]),
        "cover" => {
            let scale = (width / cw).max(height / ch);
            let vw = width / scale;
            let vh = height / scale;
            let sx = cx + (cw - vw) / 2.0;
            let sy = cy + (ch - vh) / 2.0;
            ([sx, sy, vw, vh], [left, top, width, height])
        }
        _ => {
            let scale = (width / cw).min(height / ch);
            let dw = cw * scale;
            let dh = ch * scale;
            (
                [cx, cy, cw, ch],
                [left + (width - dw) / 2.0, top + (height - dh) / 2.0, dw, dh],
            )
        }
    }
}

impl Film {
    pub(crate) fn shot_index_for_shot(&self, shot: &Shot) -> usize {
        self.scene
            .scenes
            .iter()
            .position(|candidate| std::ptr::eq(candidate, shot))
            .unwrap_or(0)
    }
}
