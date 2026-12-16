//! Hit-testing, bounds and projection (§11.13).

use std::collections::BTreeSet;

use serde::Serialize;

use crate::build::image_rects;
use crate::eval::{Film, LayerState};
use crate::path::{flatten, parse_svg_path};
use crate::schema::{Layer, Shot};

/// One hit-test result with the layer id and normalized local point.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub layer_id: String,
    pub local: [f64; 2],
}

/// Axis-aligned bounds plus clockwise transformed corners in composition pixels.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub corners: [[f64; 2]; 4],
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

fn paint_order(
    film: &Film,
    shot_index: usize,
    shot: &Shot,
    parent: Option<usize>,
    out: &mut Vec<usize>,
) {
    let parents = film
        .parents
        .get(shot_index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut indices = shot
        .layers
        .iter()
        .enumerate()
        .filter(|(index, _)| parents.get(*index).copied().flatten() == parent)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    indices.sort_by(|a, b| {
        let za = shot.layers.get(*a).map_or(0, |l| l.z);
        let zb = shot.layers.get(*b).map_or(0, |l| l.z);
        za.cmp(&zb).then(a.cmp(b))
    });
    for index in indices {
        let Some(layer) = shot.layers.get(index) else {
            continue;
        };
        if layer.layer_type == "group" {
            paint_order(film, shot_index, shot, Some(index), out);
        } else {
            out.push(index);
        }
    }
}

fn ancestor_indices(film: &Film, shot_index: usize, layer_index: usize) -> Vec<usize> {
    let parents = film
        .parents
        .get(shot_index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut chain = Vec::new();
    let mut current = parents.get(layer_index).copied().flatten();
    let mut guard = 0;
    while let Some(parent) = current {
        chain.push(parent);
        current = parents.get(parent).copied().flatten();
        guard += 1;
        if guard > 16 {
            break;
        }
    }
    chain
}

fn inside_rounded_rect(x: f64, y: f64, w: f64, h: f64, radii: [f64; 4]) -> bool {
    if x < 0.0 || x > w || y < 0.0 || y > h {
        return false;
    }
    let max_r = (w.min(h) / 2.0).max(0.0);
    let tl = radii.first().copied().unwrap_or(0.0).clamp(0.0, max_r);
    let tr = radii.get(1).copied().unwrap_or(0.0).clamp(0.0, max_r);
    let br = radii.get(2).copied().unwrap_or(0.0).clamp(0.0, max_r);
    let bl = radii.get(3).copied().unwrap_or(0.0).clamp(0.0, max_r);
    let corner = |cx: f64, cy: f64, r: f64, px: f64, py: f64| -> bool {
        if r <= 0.0 {
            return true;
        }
        let dx = px - cx;
        let dy = py - cy;
        dx * dx + dy * dy <= r * r + 1e-9
    };
    if x < tl && y < tl {
        return corner(tl, tl, tl, x, y);
    }
    if x > w - tr && y < tr {
        return corner(w - tr, tr, tr, x, y);
    }
    if x > w - br && y > h - br {
        return corner(w - br, h - br, br, x, y);
    }
    if x < bl && y > h - bl {
        return corner(bl, h - bl, bl, x, y);
    }
    true
}

fn point_in_path_commands(commands: &[crate::path::PathCommand], point: [f64; 2]) -> bool {
    let contours = flatten(commands, 0.25);
    let mut winding = 0_i32;
    for contour in &contours {
        if contour.len() < 2 {
            continue;
        }
        let mut previous = contour.last().copied();
        for &current in contour {
            if let Some(prev) = previous {
                let cross = (current.first().copied().unwrap_or(0.0)
                    - prev.first().copied().unwrap_or(0.0))
                    * (point.get(1).copied().unwrap_or(0.0) - prev.get(1).copied().unwrap_or(0.0))
                    - (point.first().copied().unwrap_or(0.0)
                        - prev.first().copied().unwrap_or(0.0))
                        * (current.get(1).copied().unwrap_or(0.0)
                            - prev.get(1).copied().unwrap_or(0.0));
                let upward = prev.get(1).copied().unwrap_or(0.0)
                    <= point.get(1).copied().unwrap_or(0.0)
                    && current.get(1).copied().unwrap_or(0.0)
                        > point.get(1).copied().unwrap_or(0.0);
                let downward = prev.get(1).copied().unwrap_or(0.0)
                    > point.get(1).copied().unwrap_or(0.0)
                    && current.get(1).copied().unwrap_or(0.0)
                        <= point.get(1).copied().unwrap_or(0.0);
                if upward && cross > 0.0 {
                    winding += 1;
                } else if downward && cross < 0.0 {
                    winding -= 1;
                }
            }
            previous = Some(current);
        }
    }
    winding != 0
}

fn inside_layer_geometry(
    film: &Film,
    layer: &Layer,
    local: [f64; 2],
    stage_untransformed: [f64; 2],
) -> bool {
    let u = local.first().copied().unwrap_or(0.0);
    let v = local.get(1).copied().unwrap_or(0.0);
    let [left, top, width, height] = layer.box_f64();
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return false;
    }
    match layer.layer_type.as_str() {
        "shape" => match layer.shape.as_deref() {
            Some("ellipse") => {
                let dx = u - 0.5;
                let dy = v - 0.5;
                dx * dx + dy * dy <= 0.25 + 1e-9
            }
            Some("path") => {
                if layer.fill.is_none() {
                    return false;
                }
                let commands = parse_svg_path(layer.path.as_deref().unwrap_or(""));
                let box_point = [u * width, v * height];
                point_in_path_commands(&commands, box_point)
            }
            _ => {
                let radii = layer
                    .radius
                    .as_ref()
                    .map(|r| r.corners())
                    .unwrap_or([0.0; 4]);
                inside_rounded_rect(u * width, v * height, width, height, radii)
            }
        },
        "image" => {
            let Some(asset_id) = layer.asset.as_ref() else {
                return false;
            };
            let Some(asset) = film.scene.assets.iter().find(|a| &a.id == asset_id) else {
                return false;
            };
            let (_, dst) = image_rects(layer, asset.width, asset.height);
            let dx = stage_untransformed.first().copied().unwrap_or(0.0)
                - dst.first().copied().unwrap_or(0.0);
            let dy = stage_untransformed.get(1).copied().unwrap_or(0.0)
                - dst.get(1).copied().unwrap_or(0.0);
            let dw = dst.get(2).copied().unwrap_or(0.0);
            let dh = dst.get(3).copied().unwrap_or(0.0);
            let radii = layer
                .radius
                .as_ref()
                .map(|r| r.corners())
                .unwrap_or([0.0; 4]);
            inside_rounded_rect(dx, dy, dw, dh, radii)
        }
        "text" => true,
        _ => {
            let _ = (left, top);
            false
        }
    }
}

fn layer_point(
    shot: &Shot,
    states: &[LayerState],
    index: usize,
    stage: [f64; 2],
) -> Option<[f64; 2]> {
    let layer = shot.layers.get(index)?;
    let state = states.get(index)?;
    let inverse = state.world.invert()?;
    let untransformed = inverse.apply(stage);
    let [left, top, width, height] = layer.box_f64();
    Some([
        (untransformed.first().copied().unwrap_or(0.0) - left) / width,
        (untransformed.get(1).copied().unwrap_or(0.0) - top) / height,
    ])
}

fn clip_ok(
    film: &Film,
    shot_index: usize,
    shot: &Shot,
    states: &[LayerState],
    layer_index: usize,
    stage: [f64; 2],
) -> bool {
    for ancestor in ancestor_indices(film, shot_index, layer_index) {
        let Some(layer) = shot.layers.get(ancestor) else {
            return false;
        };
        if layer.layer_type != "group" || layer.clip != Some(true) {
            continue;
        }
        let Some(state) = states.get(ancestor) else {
            return false;
        };
        let Some(inverse) = state.world.invert() else {
            return false;
        };
        let p = inverse.apply(stage);
        let [left, top, width, height] = layer.box_f64();
        let x = p.first().copied().unwrap_or(0.0);
        let y = p.get(1).copied().unwrap_or(0.0);
        if x < left || x > left + width || y < top || y > top + height {
            return false;
        }
    }
    true
}

fn mask_geometry_inside(
    film: &Film,
    shot: &Shot,
    states: &[LayerState],
    mask: &crate::schema::Mask,
    stage: [f64; 2],
) -> bool {
    let Some(source_index) = shot.layers.iter().position(|l| l.id == mask.layer) else {
        return false;
    };
    let Some(source) = shot.layers.get(source_index) else {
        return false;
    };
    let Some(state) = states.get(source_index) else {
        return false;
    };
    if !state.visible || state.effective_opacity <= 0.0 {
        return false;
    }
    let Some(inverse) = state.world.invert() else {
        return false;
    };
    let untransformed = inverse.apply(stage);
    let [left, top, width, height] = source.box_f64();
    let local = [
        (untransformed.first().copied().unwrap_or(0.0) - left) / width,
        (untransformed.get(1).copied().unwrap_or(0.0) - top) / height,
    ];
    inside_layer_geometry(film, source, local, untransformed)
}

pub(crate) fn hit_test(film: &Film, frame: u32, point: [f64; 2]) -> Vec<Hit> {
    let frame_i = i64::from(frame);
    if frame_i < 0 || frame_i >= film.scene.duration_frames {
        return Vec::new();
    }
    let x = point.first().copied().unwrap_or(-1.0);
    let y = point.get(1).copied().unwrap_or(-1.0);
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Vec::new();
    }
    if film.transition_at(frame).is_some() {
        return Vec::new();
    }
    let Some(shot_index) = film.shot_index_at(frame_i) else {
        return Vec::new();
    };
    let Some(shot) = film.scene.scenes.get(shot_index) else {
        return Vec::new();
    };
    let local = frame_i - shot.start_frame;
    let states = film.evaluate_states(shot_index, local);
    let mask_sources = mask_source_indices(shot);
    let stage = [x * film.scene.width as f64, y * film.scene.height as f64];
    let mut order = Vec::new();
    paint_order(film, shot_index, shot, None, &mut order);
    let mut hits: Vec<Hit> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for index in order.into_iter().rev() {
        if mask_sources.contains(&index) {
            continue;
        }
        let Some(layer) = shot.layers.get(index) else {
            continue;
        };
        let Some(state) = states.get(index) else {
            continue;
        };
        if layer.layer_type == "group"
            || !state.visible
            || state.effective_opacity <= 0.0
            || !layer.is_selectable()
        {
            continue;
        }
        let Some(inverse) = state.world.invert() else {
            continue;
        };
        let untransformed = inverse.apply(stage);
        let Some(local_point) = layer_point(shot, &states, index, stage) else {
            continue;
        };
        if !inside_layer_geometry(film, layer, local_point, untransformed) {
            continue;
        }
        if !clip_ok(film, shot_index, shot, &states, index, stage) {
            continue;
        }
        if let Some(mask) = &layer.mask {
            let inside = mask_geometry_inside(film, shot, &states, mask, stage);
            let allowed = if mask.mode == "alphaInverted" {
                !inside
            } else {
                inside
            };
            if !allowed {
                continue;
            }
        }
        let mut reported_layer = index;
        let mut reported_local = local_point;
        let ancestors = ancestor_indices(film, shot_index, index);
        let mut outermost_group: Option<usize> = None;
        for ancestor in &ancestors {
            let Some(candidate) = shot.layers.get(*ancestor) else {
                continue;
            };
            if candidate.layer_type == "group" && candidate.selects_group() {
                outermost_group = Some(*ancestor);
            }
        }
        if let Some(group_index) = outermost_group {
            let Some(group_layer) = shot.layers.get(group_index) else {
                continue;
            };
            let Some(group_state) = states.get(group_index) else {
                continue;
            };
            let Some(group_inverse) = group_state.world.invert() else {
                continue;
            };
            let group_untransformed = group_inverse.apply(stage);
            let [left, top, width, height] = group_layer.box_f64();
            reported_layer = group_index;
            reported_local = [
                (group_untransformed.first().copied().unwrap_or(0.0) - left) / width,
                (group_untransformed.get(1).copied().unwrap_or(0.0) - top) / height,
            ];
        }
        let Some(reported) = shot.layers.get(reported_layer) else {
            continue;
        };
        if seen.insert(reported.id.clone()) {
            hits.push(Hit {
                layer_id: reported.id.clone(),
                local: reported_local,
            });
        }
    }
    hits
}

pub(crate) fn bounds(film: &Film, frame: u32, layer_id: &str) -> Option<Bounds> {
    let frame_i = i64::from(frame);
    if frame_i < 0 || frame_i >= film.scene.duration_frames {
        return None;
    }
    let shot_index = film.shot_index_at(frame_i)?;
    let shot = film.scene.scenes.get(shot_index)?;
    let layer_index = shot.layers.iter().position(|l| l.id == layer_id)?;
    let layer = shot.layers.get(layer_index)?;
    let local = frame_i - shot.start_frame;
    let states = film.evaluate_states(shot_index, local);
    let state = states.get(layer_index)?;
    if !state.visible {
        return None;
    }
    let [left, top, width, height] = layer.box_f64();
    let corners = [
        state.world.apply([left, top]),
        state.world.apply([left + width, top]),
        state.world.apply([left + width, top + height]),
        state.world.apply([left, top + height]),
    ];
    let xs: Vec<f64> = corners
        .iter()
        .map(|p| p.first().copied().unwrap_or(0.0))
        .collect();
    let ys: Vec<f64> = corners
        .iter()
        .map(|p| p.get(1).copied().unwrap_or(0.0))
        .collect();
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let min_y = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let max_y = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Some(Bounds {
        left: min_x,
        top: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
        corners,
    })
}

pub(crate) fn project(
    film: &Film,
    frame: u32,
    layer_id: &str,
    local: [f64; 2],
) -> Option<[f64; 2]> {
    let frame_i = i64::from(frame);
    if frame_i < 0 || frame_i >= film.scene.duration_frames {
        return None;
    }
    let shot_index = film.shot_index_at(frame_i)?;
    let shot = film.scene.scenes.get(shot_index)?;
    let layer_index = shot.layers.iter().position(|l| l.id == layer_id)?;
    let layer = shot.layers.get(layer_index)?;
    let local_frame = frame_i - shot.start_frame;
    let states = film.evaluate_states(shot_index, local_frame);
    let state = states.get(layer_index)?;
    let [left, top, width, height] = layer.box_f64();
    let u = local.first().copied().unwrap_or(0.0);
    let v = local.get(1).copied().unwrap_or(0.0);
    let untransformed = [left + u * width, top + v * height];
    let stage = state.world.apply(untransformed);
    Some([
        stage.first().copied().unwrap_or(0.0) / film.scene.width as f64,
        stage.get(1).copied().unwrap_or(0.0) / film.scene.height as f64,
    ])
}
