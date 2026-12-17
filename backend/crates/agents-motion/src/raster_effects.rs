//! Deterministic pixel effects: box-blur shadows, compositing and radial gradients.
#![allow(
    clippy::too_many_arguments,
    reason = "effect stages name each parameter explicitly"
)]

use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, Paint, Pixmap, PixmapPaint, Shader, Transform,
};

use crate::drawlist::{
    Affine, DrawList, DrawNode, DrawPaint, DrawShadow, GlyphOutline, MaskNode, Rgba8,
};
use crate::error::EngineError;
use crate::path::{PathCommand, to_skia};
use crate::raster::{RenderCtx, RenderTarget, Stills, blend_mode, device_transform, raster_path};

pub(crate) fn all_normal_blend(nodes: &[DrawNode]) -> bool {
    nodes.iter().all(|node| match node {
        DrawNode::Group {
            blend, children, ..
        } => blend == "normal" && all_normal_blend(children),
        DrawNode::Fill { blend, .. }
        | DrawNode::Stroke { blend, .. }
        | DrawNode::Glyphs { blend, .. }
        | DrawNode::Image { blend, .. } => blend == "normal",
        DrawNode::Transition { .. } => false,
    })
}

fn box_to_stage(box_rect: [f64; 4]) -> Affine {
    Affine {
        a: box_rect.get(2).copied().unwrap_or(0.0),
        b: 0.0,
        c: 0.0,
        d: box_rect.get(3).copied().unwrap_or(0.0),
        e: box_rect.first().copied().unwrap_or(0.0),
        f: box_rect.get(1).copied().unwrap_or(0.0),
    }
}

fn sample_radial(stops: &[crate::drawlist::DrawStop], t: f64) -> Rgba8 {
    if stops.is_empty() {
        return [0, 0, 0, 0];
    }
    let first = stops.first().copied().unwrap_or(crate::drawlist::DrawStop {
        offset: 0.0,
        color: [0, 0, 0, 0],
    });
    if t <= first.offset {
        return first.color;
    }
    let mut lower_index = 0usize;
    for (index, stop) in stops.iter().enumerate() {
        if stop.offset <= t {
            lower_index = index;
        }
    }
    let Some(lower) = stops.get(lower_index).copied() else {
        return first.color;
    };
    let Some(upper) = stops.get(lower_index + 1).copied() else {
        return lower.color;
    };
    if upper.offset <= lower.offset {
        return upper.color;
    }
    let param = ((t - lower.offset) / (upper.offset - lower.offset)).clamp(0.0, 1.0);
    let lerp = |a: u8, b: u8| -> u8 {
        let value = f64::from(a) + (f64::from(b) - f64::from(a)) * param;
        (value + 0.5).floor().clamp(0.0, 255.0) as u8
    };
    [
        lerp(
            lower.color.first().copied().unwrap_or(0),
            upper.color.first().copied().unwrap_or(0),
        ),
        lerp(
            lower.color.get(1).copied().unwrap_or(0),
            upper.color.get(1).copied().unwrap_or(0),
        ),
        lerp(
            lower.color.get(2).copied().unwrap_or(0),
            upper.color.get(2).copied().unwrap_or(0),
        ),
        lerp(
            lower.color.get(3).copied().unwrap_or(0),
            upper.color.get(3).copied().unwrap_or(0),
        ),
    ]
}

fn radial_into(
    target: &mut Pixmap,
    mask: &Pixmap,
    center: [f64; 2],
    radius: f64,
    box_rect: [f64; 4],
    stops: &[crate::drawlist::DrawStop],
    world: Affine,
    root: Affine,
    k: f64,
    factor: f64,
) {
    let device = device_transform(root, world, k);
    let full = device.multiply(box_to_stage(box_rect));
    let Some(inverse) = full.invert() else {
        return;
    };
    let width = target.width() as usize;
    let cx = center.first().copied().unwrap_or(0.0);
    let cy = center.get(1).copied().unwrap_or(0.0);
    let radius = radius.max(1e-12);
    let mask_data = mask.data();
    let pixels = target.data_mut();
    for (index, chunk) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let mask_index = index * 4 + 3;
        let coverage = u32::from(mask_data.get(mask_index).copied().unwrap_or(0));
        if coverage == 0 {
            continue;
        }
        let pixel_x = (index % width) as f64 + 0.5;
        let pixel_y = (index / width) as f64 + 0.5;
        let box_point = inverse.apply([pixel_x, pixel_y]);
        let dx = box_point.first().copied().unwrap_or(0.0) - cx;
        let dy = box_point.get(1).copied().unwrap_or(0.0) - cy;
        let t = ((dx * dx + dy * dy).sqrt() / radius).clamp(0.0, 1.0);
        let color = sample_radial(stops, t);
        let color_alpha = u32::from(color.get(3).copied().unwrap_or(0));
        let alpha_u32 = (color_alpha * coverage * 255 / (255 * 255)) as u32;
        let scaled_alpha = ((alpha_u32 as f64) * factor + 0.5)
            .floor()
            .clamp(0.0, 255.0) as u32;
        if scaled_alpha == 0 {
            continue;
        }
        let channel = |value: u8| -> u8 {
            ((f64::from(value) * scaled_alpha as f64 / 255.0) + 0.5)
                .floor()
                .clamp(0.0, 255.0) as u8
        };
        let [r, g, b, a] = chunk;
        *r = channel(color.first().copied().unwrap_or(0));
        *g = channel(color.get(1).copied().unwrap_or(0));
        *b = channel(color.get(2).copied().unwrap_or(0));
        *a = scaled_alpha as u8;
    }
}

fn radial_mask_for_path(
    path: &[PathCommand],
    world: Affine,
    root: Affine,
    ctx: &RenderCtx<'_>,
) -> Option<Pixmap> {
    let flattened = raster_path(path, ctx.k);
    let skia_path = to_skia(&flattened)?;
    let mut mask = Pixmap::new(ctx.width, ctx.height)?;
    let paint = Paint {
        shader: Shader::SolidColor(Color::WHITE),
        ..Paint::default()
    };
    let transform = device_transform(root, world, ctx.k).to_skia();
    mask.fill_path(&skia_path, &paint, FillRule::Winding, transform, None);
    Some(mask)
}

pub(crate) fn draw_radial_fill(
    target: &mut Pixmap,
    path: &[PathCommand],
    center: [f64; 2],
    radius: f64,
    box_rect: [f64; 4],
    stops: &[crate::drawlist::DrawStop],
    world: Affine,
    root: Affine,
    ctx: &RenderCtx<'_>,
    opacity: f64,
    blend: &str,
) -> bool {
    let Some(mask) = radial_mask_for_path(path, world, root, ctx) else {
        return false;
    };
    let mut surface = match Pixmap::new(ctx.width, ctx.height) {
        Some(pixmap) => pixmap,
        None => return false,
    };
    radial_into(
        &mut surface,
        &mask,
        center,
        radius,
        box_rect,
        stops,
        world,
        root,
        ctx.k,
        1.0,
    );
    scale_opacity(&mut surface, opacity);
    composite(target, &surface, blend);
    true
}

pub(crate) fn draw_radial_glyphs(
    target: &mut Pixmap,
    world: Affine,
    unit_transforms: &[Affine],
    unit_opacities: &[f64],
    outlines: &[GlyphOutline],
    paint: &DrawPaint,
    root: Affine,
    ctx: &RenderCtx<'_>,
    opacity: f64,
    blend: &str,
) -> bool {
    let DrawPaint::Radial {
        center,
        radius,
        box_rect,
        stops,
    } = paint
    else {
        return false;
    };
    // Build a white mask for all glyphs, grouped by unit so per-unit opacity is preserved.
    let mut unit_ids: Vec<usize> = Vec::new();
    for outline in outlines {
        if !unit_ids.contains(&outline.unit) {
            unit_ids.push(outline.unit);
        }
    }
    let mut combined = match Pixmap::new(ctx.width, ctx.height) {
        Some(pixmap) => pixmap,
        None => return false,
    };
    for unit in unit_ids {
        let Some(mut mask) = Pixmap::new(ctx.width, ctx.height) else {
            return false;
        };
        let paint_mask = Paint {
            shader: Shader::SolidColor(Color::WHITE),
            ..Paint::default()
        };
        let unit_transform = unit_transforms
            .get(unit)
            .copied()
            .unwrap_or(Affine::IDENTITY);
        let transform = device_transform(root, world, ctx.k)
            .multiply(unit_transform)
            .to_skia();
        let mut any = false;
        for outline in outlines.iter().filter(|outline| outline.unit == unit) {
            let flattened = raster_path(&outline.path, ctx.k);
            if let Some(path) = to_skia(&flattened) {
                mask.fill_path(&path, &paint_mask, FillRule::Winding, transform, None);
                any = true;
            }
        }
        if !any {
            continue;
        }
        let mut unit_surface = match Pixmap::new(ctx.width, ctx.height) {
            Some(pixmap) => pixmap,
            None => return false,
        };
        let unit_opacity = unit_opacities.get(unit).copied().unwrap_or(1.0);
        radial_into(
            &mut unit_surface,
            &mask,
            *center,
            *radius,
            *box_rect,
            stops,
            world,
            root,
            ctx.k,
            unit_opacity,
        );
        combined.draw_pixmap(
            0,
            0,
            unit_surface.as_ref(),
            &PixmapPaint {
                opacity: 1.0,
                blend_mode: BlendMode::SourceOver,
                quality: FilterQuality::Nearest,
            },
            Transform::identity(),
            None,
        );
    }
    scale_opacity(&mut combined, opacity);
    composite(target, &combined, blend);
    true
}

pub(crate) fn composite(backdrop: &mut Pixmap, surface: &Pixmap, blend: &str) {
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: blend_mode(blend),
        quality: FilterQuality::Nearest,
    };
    backdrop.draw_pixmap(0, 0, surface.as_ref(), &paint, Transform::identity(), None);
}

pub(crate) fn composite_opacity(backdrop: &mut Pixmap, surface: &Pixmap, opacity: f64) {
    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0) as f32,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Nearest,
    };
    backdrop.draw_pixmap(0, 0, surface.as_ref(), &paint, Transform::identity(), None);
}

pub(crate) fn multiply_channels(surface: &mut Pixmap, factors: &[u8]) {
    for (pixel, factor) in surface
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(factors.iter())
    {
        let m = u32::from(*factor);
        let [r, g, b, a] = pixel;
        let scale = |v: &mut u8| {
            *v = ((u32::from(*v) * m + 127) / 255) as u8;
        };
        scale(r);
        scale(g);
        scale(b);
        scale(a);
    }
}

pub(crate) fn invert_factors(factors: &[u8]) -> Vec<u8> {
    factors.iter().map(|v| 255u8.saturating_sub(*v)).collect()
}

pub(crate) fn scale_opacity(surface: &mut Pixmap, opacity: f64) {
    if opacity >= 1.0 {
        return;
    }
    let factor = opacity.clamp(0.0, 1.0);
    for pixel in surface.data_mut().as_chunks_mut::<4>().0 {
        for channel in pixel {
            *channel = ((f64::from(*channel) * factor) + 0.5) as u8;
        }
    }
}

fn blur_d(sigma: f64, k: f64) -> i32 {
    if sigma.is_nan() || sigma <= 0.0 {
        return 0;
    }
    let s = sigma * k;
    let value = s * 3.0 * 2.506_628_274_631_000_2 / 4.0 + 0.5;
    if value <= 0.0 {
        0
    } else {
        value.floor() as i32
    }
}

fn box_configs(d: i32) -> [(usize, i32); 3] {
    let dv = d.max(1);
    if dv % 2 == 1 {
        let half = dv / 2;
        [
            (dv as usize, -half),
            (dv as usize, -half),
            (dv as usize, -half),
        ]
    } else {
        let half = dv / 2;
        [
            (dv as usize, -half),
            (dv as usize, -half + 1),
            ((dv + 1) as usize, -half),
        ]
    }
}

fn box_pass_horizontal(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    channels: usize,
    box_width: usize,
    start: i32,
) {
    let half = (box_width / 2) as u64;
    let divisor = box_width as u64;
    for y in 0..height {
        let row = y * width * channels;
        let mut sums = vec![0_u64; channels];
        for j in 0..box_width as i32 {
            let k = start + j;
            if k >= 0 && k < width as i32 {
                let index = row + (k as usize) * channels;
                if let Some(slice) = src.get(index..index + channels) {
                    for (sum, value) in sums.iter_mut().zip(slice.iter()) {
                        *sum += u64::from(*value);
                    }
                }
            }
        }
        for x in 0..width {
            let out_index = row + x * channels;
            for c in 0..channels {
                let value = ((sums.get(c).copied().unwrap_or(0) + half) / divisor) as u8;
                if let Some(slot) = dst.get_mut(out_index + c) {
                    *slot = value;
                }
            }
            let remove = x as i32 + start;
            if remove >= 0 && remove < width as i32 {
                let index = row + (remove as usize) * channels;
                if let Some(slice) = src.get(index..index + channels) {
                    for (sum, value) in sums.iter_mut().zip(slice.iter()) {
                        *sum = sum.saturating_sub(u64::from(*value));
                    }
                }
            }
            let add = remove + box_width as i32;
            if add >= 0 && add < width as i32 {
                let index = row + (add as usize) * channels;
                if let Some(slice) = src.get(index..index + channels) {
                    for (sum, value) in sums.iter_mut().zip(slice.iter()) {
                        *sum += u64::from(*value);
                    }
                }
            }
        }
    }
}

fn box_pass_vertical(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    channels: usize,
    box_width: usize,
    start: i32,
) {
    let half = (box_width / 2) as u64;
    let divisor = box_width as u64;
    let row_len = width * channels;
    for x in 0..width {
        let mut sums = vec![0_u64; channels];
        for j in 0..box_width as i32 {
            let k = start + j;
            if k >= 0 && k < height as i32 {
                let index = (k as usize) * row_len + x * channels;
                if let Some(slice) = src.get(index..index + channels) {
                    for (sum, value) in sums.iter_mut().zip(slice.iter()) {
                        *sum += u64::from(*value);
                    }
                }
            }
        }
        for y in 0..height {
            let out_index = y * row_len + x * channels;
            for c in 0..channels {
                let value = ((sums.get(c).copied().unwrap_or(0) + half) / divisor) as u8;
                if let Some(slot) = dst.get_mut(out_index + c) {
                    *slot = value;
                }
            }
            let remove = y as i32 + start;
            if remove >= 0 && remove < height as i32 {
                let index = (remove as usize) * row_len + x * channels;
                if let Some(slice) = src.get(index..index + channels) {
                    for (sum, value) in sums.iter_mut().zip(slice.iter()) {
                        *sum = sum.saturating_sub(u64::from(*value));
                    }
                }
            }
            let add = remove + box_width as i32;
            if add >= 0 && add < height as i32 {
                let index = (add as usize) * row_len + x * channels;
                if let Some(slice) = src.get(index..index + channels) {
                    for (sum, value) in sums.iter_mut().zip(slice.iter()) {
                        *sum += u64::from(*value);
                    }
                }
            }
        }
    }
}

fn apply_box_passes(data: &mut [u8], width: usize, height: usize, channels: usize, d: i32) {
    let configs = box_configs(d);
    let mut src = data.to_vec();
    let mut dst = vec![0_u8; data.len()];
    for (box_width, start) in configs {
        box_pass_horizontal(&src, &mut dst, width, height, channels, box_width, start);
        std::mem::swap(&mut src, &mut dst);
    }
    for (box_width, start) in configs {
        box_pass_vertical(&src, &mut dst, width, height, channels, box_width, start);
        std::mem::swap(&mut src, &mut dst);
    }
    data.copy_from_slice(&src);
}

fn blur_plane(
    input: &[u8],
    width: usize,
    height: usize,
    channels: usize,
    sigma: f64,
    k: f64,
    shift: (i32, i32),
) -> Vec<u8> {
    let d = blur_d(sigma, k);
    let transparent = vec![0_u8; width * height * channels];
    if input.len() != width * height * channels {
        return transparent;
    }
    if d == 0 && shift == (0, 0) {
        return input.to_vec();
    }
    // Find the non-transparent bounding box using the alpha/last channel.
    let alpha_channel = channels.saturating_sub(1);
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;
    for y in 0..height {
        for x in 0..width {
            let index = (y * width + x) * channels + alpha_channel;
            if input.get(index).copied().unwrap_or(0) != 0 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !found {
        return transparent;
    }
    let margin = 3 * d;
    let work_x0 = min_x as i64 + i64::from(shift.0) - i64::from(margin);
    let work_y0 = min_y as i64 + i64::from(shift.1) - i64::from(margin);
    let work_x1 = max_x as i64 + i64::from(shift.0) + i64::from(margin);
    let work_y1 = max_y as i64 + i64::from(shift.1) + i64::from(margin);
    let work_w = usize::try_from(work_x1 - work_x0 + 1).unwrap_or(0);
    let work_h = usize::try_from(work_y1 - work_y0 + 1).unwrap_or(0);
    if work_w == 0 || work_h == 0 {
        return transparent;
    }
    let mut work = vec![0_u8; work_w * work_h * channels];
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let src_index = (y * width + x) * channels;
            let dx = x as i64 + i64::from(shift.0) - work_x0;
            let dy = y as i64 + i64::from(shift.1) - work_y0;
            if dx < 0 || dy < 0 {
                continue;
            }
            let dx = dx as usize;
            let dy = dy as usize;
            if dx >= work_w || dy >= work_h {
                continue;
            }
            let dst_index = (dy * work_w + dx) * channels;
            if let (Some(src_slice), Some(dst_slice)) = (
                input.get(src_index..src_index + channels),
                work.get_mut(dst_index..dst_index + channels),
            ) {
                dst_slice.copy_from_slice(src_slice);
            }
        }
    }
    if d > 0 {
        apply_box_passes(&mut work, work_w, work_h, channels, d);
    }
    let mut out = transparent;
    let out_x0 = work_x0.max(0);
    let out_y0 = work_y0.max(0);
    let out_x1 = work_x1.min(width as i64 - 1);
    let out_y1 = work_y1.min(height as i64 - 1);
    if out_x0 > out_x1 || out_y0 > out_y1 {
        return out;
    }
    for y in out_y0..=out_y1 {
        let wy = usize::try_from(y - work_y0).unwrap_or(0);
        for x in out_x0..=out_x1 {
            let wx = usize::try_from(x - work_x0).unwrap_or(0);
            if wy >= work_h || wx >= work_w {
                continue;
            }
            let src_index = (wy * work_w + wx) * channels;
            let dst_index = ((y as usize) * width + (x as usize)) * channels;
            if let (Some(src_slice), Some(dst_slice)) = (
                work.get(src_index..src_index + channels),
                out.get_mut(dst_index..dst_index + channels),
            ) {
                dst_slice.copy_from_slice(src_slice);
            }
        }
    }
    out
}

pub(crate) fn blur_surface(surface: &Pixmap, sigma: f64, k: f64, shift: (i32, i32)) -> Pixmap {
    let width = surface.width() as usize;
    let height = surface.height() as usize;
    let plane = blur_plane(surface.data(), width, height, 4, sigma, k, shift);
    let Some(mut pixmap) = Pixmap::new(surface.width(), surface.height()) else {
        return surface.clone();
    };
    if pixmap.data().len() == plane.len() {
        pixmap.data_mut().copy_from_slice(&plane);
    }
    pixmap
}

pub(crate) fn extract_alpha(surface: &Pixmap) -> Vec<u8> {
    surface
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| pixel.get(3).copied().unwrap_or(0))
        .collect()
}

pub(crate) fn apply_shadow(surface: Pixmap, shadow: &DrawShadow, k: f64) -> Pixmap {
    let width = surface.width() as usize;
    let height = surface.height() as usize;
    let shift = (
        (shadow.offset_x * k).round() as i32,
        (shadow.offset_y * k).round() as i32,
    );
    let alpha = extract_alpha(&surface);
    let blurred_alpha = blur_plane(&alpha, width, height, 1, shadow.blur, k, shift);
    let mut shadow_pixels = vec![0_u8; width * height * 4];
    let color = shadow.color;
    let base_a = u32::from(color.get(3).copied().unwrap_or(255));
    for (index, coverage) in blurred_alpha.iter().enumerate() {
        let alpha_out = (u32::from(*coverage) * base_a + 127) / 255;
        if alpha_out == 0 {
            continue;
        }
        let pixel_index = index * 4;
        let tint = |channel: u8| -> u8 { ((u32::from(channel) * alpha_out + 127) / 255) as u8 };
        if let Some([r, g, b, a]) = shadow_pixels.get_mut(pixel_index..pixel_index + 4) {
            *r = tint(color.first().copied().unwrap_or(0));
            *g = tint(color.get(1).copied().unwrap_or(0));
            *b = tint(color.get(2).copied().unwrap_or(0));
            *a = alpha_out as u8;
        }
    }
    let Some(size) = tiny_skia::IntSize::from_wh(surface.width(), surface.height()) else {
        return surface;
    };
    let Some(mut combined) = Pixmap::from_vec(shadow_pixels, size) else {
        return surface;
    };
    combined.draw_pixmap(
        0,
        0,
        surface.as_ref(),
        &PixmapPaint {
            opacity: 1.0,
            blend_mode: BlendMode::SourceOver,
            quality: FilterQuality::Nearest,
        },
        Transform::identity(),
        None,
    );
    combined
}

/// Upper bound on simultaneous RGBA8 surfaces (render targets, groups, masks, transitions and
/// decoded stills) counted in pixels: 128 MP is 512 MiB of working surfaces.
pub const MAX_SIMULTANEOUS_SURFACE_PIXELS: u64 = 128_000_000;

fn mask_surfaces(mask: &Option<MaskNode>) -> u64 {
    mask.as_ref().map_or(0, |node| {
        1_u64.saturating_add(node_peak_surfaces(&node.source))
    })
}

fn effect_surfaces(blur: f64, shadow: &Option<DrawShadow>) -> u64 {
    if blur > 0.0 || shadow.is_some() { 2 } else { 0 }
}

fn list_peak_surfaces(list: &DrawList) -> u64 {
    list.nodes.iter().map(node_peak_surfaces).max().unwrap_or(0)
}

/// Surfaces simultaneously live beyond the backdrop while one node renders.
fn node_peak_surfaces(node: &DrawNode) -> u64 {
    match node {
        DrawNode::Group {
            opacity,
            blend,
            clip,
            mask,
            shadow,
            blur,
            children,
            ..
        } => {
            let children_peak = children.iter().map(node_peak_surfaces).max().unwrap_or(0);
            if *blur <= 0.0
                && shadow.is_none()
                && mask.is_none()
                && clip.is_none()
                && *opacity >= 1.0
                && blend == "normal"
                && all_normal_blend(children)
            {
                return children_peak;
            }
            let mask_peak = mask_surfaces(mask);
            let clip_peak = u64::from(clip.is_some());
            let effect_peak = effect_surfaces(*blur, shadow);
            1_u64.saturating_add(children_peak.max(mask_peak).max(effect_peak).max(clip_peak))
        }
        DrawNode::Fill {
            mask, shadow, blur, ..
        }
        | DrawNode::Stroke {
            mask, shadow, blur, ..
        }
        | DrawNode::Glyphs {
            mask, shadow, blur, ..
        }
        | DrawNode::Image {
            mask, shadow, blur, ..
        } => {
            if *blur <= 0.0 && shadow.is_none() && mask.is_none() {
                return 0;
            }
            let mask_peak = mask_surfaces(mask);
            let effect_peak = effect_surfaces(*blur, shadow);
            1_u64.saturating_add(mask_peak.max(effect_peak))
        }
        DrawNode::Transition {
            outgoing, incoming, ..
        } => {
            let outgoing_peak = 2_u64.saturating_add(list_peak_surfaces(outgoing));
            let incoming_peak = 3_u64.saturating_add(list_peak_surfaces(incoming));
            outgoing_peak.max(incoming_peak)
        }
    }
}

pub(crate) fn check_surface_budget(
    list: &DrawList,
    stills: &Stills,
    target: RenderTarget,
) -> Result<(), EngineError> {
    let peak_surfaces = list_peak_surfaces(list).saturating_add(1);
    let target_pixels = u64::from(target.width).saturating_mul(u64::from(target.height));
    let still_pixels = stills.images.values().fold(0_u64, |total, pixmap| {
        total.saturating_add(u64::from(pixmap.width()).saturating_mul(u64::from(pixmap.height())))
    });
    let required = still_pixels.saturating_add(target_pixels.saturating_mul(peak_surfaces));
    if required > MAX_SIMULTANEOUS_SURFACE_PIXELS {
        return Err(EngineError::new("invalid_render_target"));
    }
    Ok(())
}

#[cfg(test)]
mod surface_budget_tests {
    #![allow(
        clippy::expect_used,
        reason = "unit tests assert fixed surface budget fixtures"
    )]
    use super::*;

    fn nested_group(depth: usize, children: Vec<DrawNode>) -> DrawNode {
        if depth == 0 {
            return children.into_iter().next().unwrap_or(DrawNode::Fill {
                world: Affine::IDENTITY,
                path: Vec::new(),
                paint: DrawPaint::Color([0, 0, 0, 255]),
                opacity: 1.0,
                blend: "normal".to_owned(),
                mask: None,
                shadow: None,
                blur: 0.0,
            });
        }
        DrawNode::Group {
            world: Affine::IDENTITY,
            opacity: 1.0,
            blend: "normal".to_owned(),
            clip: None,
            mask: None,
            shadow: None,
            blur: 1.0,
            children: vec![nested_group(depth - 1, children)],
        }
    }

    #[test]
    fn simultaneous_surface_budget_rejects_oversize_targets_and_allows_controls() {
        let list = DrawList {
            root_transform: Affine::IDENTITY,
            nodes: vec![nested_group(9, Vec::new())],
        };
        let stills = Stills::new();
        let small = RenderTarget {
            width: 1280,
            height: 720,
        };
        check_surface_budget(&list, &stills, small).expect("normal target fits the budget");
        let oversize = RenderTarget {
            width: 3840,
            height: 3840,
        };
        let err = check_surface_budget(&list, &stills, oversize)
            .expect_err("ten 3840x3840 surfaces exceed the budget");
        assert_eq!(err.code(), "invalid_render_target");
    }
}
