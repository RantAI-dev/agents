//! Rasterisation and still storage (§7.5, §7.7).
#![allow(
    clippy::too_many_arguments,
    reason = "raster pipeline stages name each parameter explicitly"
)]

use std::collections::BTreeMap;
use std::rc::Rc;

use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient,
    Paint, Pattern, Pixmap, Point, RadialGradient, Shader, SpreadMode, Stroke, StrokeDash,
    Transform,
};

use crate::drawlist::{
    Affine, DrawList, DrawNode, DrawPaint, DrawShadow, DrawStroke, GlyphOutline, MaskNode, Rgba8,
};
use crate::error::EngineError;
use crate::eval::Film;
use crate::path::{PathCommand, flatten, to_skia};
use crate::raster_effects::{
    apply_shadow, blur_surface, composite, composite_opacity, draw_radial_fill, draw_radial_glyphs,
    extract_alpha, invert_factors, multiply_channels, scale_opacity,
};

/// Normalized PNG assets keyed by asset id.
#[derive(Debug, Clone, Default)]
pub struct Stills {
    pub(crate) images: BTreeMap<String, Pixmap>,
}

impl Stills {
    /// Empty still set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode and store a PNG after checking its decoded size equals `width × height`.
    ///
    /// # Errors
    /// Returns `asset_unavailable` when the PNG is undecodable or has a different size.
    pub fn insert_png(
        &mut self,
        asset_id: &str,
        png: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), EngineError> {
        let pixmap = Pixmap::decode_png(png).map_err(|_| EngineError::new("asset_unavailable"))?;
        if pixmap.width() != width || pixmap.height() != height {
            return Err(EngineError::new("asset_unavailable"));
        }
        self.images.insert(asset_id.to_owned(), pixmap);
        Ok(())
    }
}

/// Target raster dimensions in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderTarget {
    pub width: u32,
    pub height: u32,
}

/// Straight RGBA8 frame with opaque alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub(crate) struct RenderCtx<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) k: f64,
    pub(crate) stills: &'a Stills,
    pub(crate) mask_cache: BTreeMap<String, Rc<Vec<u8>>>,
}

pub(crate) fn new_pixmap(width: u32, height: u32) -> Result<Pixmap, EngineError> {
    Pixmap::new(width, height).ok_or_else(|| EngineError::new("invalid_render_target"))
}

fn scale_affine(k: f64) -> Affine {
    Affine {
        a: k,
        b: 0.0,
        c: 0.0,
        d: k,
        e: 0.0,
        f: 0.0,
    }
}

pub(crate) fn device_transform(root: Affine, world: Affine, k: f64) -> Affine {
    scale_affine(k).multiply(root).multiply(world)
}

pub(crate) fn blend_mode(name: &str) -> BlendMode {
    match name {
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "colorDodge" => BlendMode::ColorDodge,
        "colorBurn" => BlendMode::ColorBurn,
        "hardLight" => BlendMode::HardLight,
        "softLight" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        _ => BlendMode::SourceOver,
    }
}

fn skia_color(color: Rgba8) -> Color {
    let r = color.first().copied().unwrap_or(0);
    let g = color.get(1).copied().unwrap_or(0);
    let b = color.get(2).copied().unwrap_or(0);
    let a = color.get(3).copied().unwrap_or(255);
    Color::from_rgba8(r, g, b, a)
}

fn gradient_stops(stops: &[crate::drawlist::DrawStop]) -> Vec<GradientStop> {
    stops
        .iter()
        .map(|stop| GradientStop::new(stop.offset as f32, skia_color(stop.color)))
        .collect()
}

fn build_paint(paint: &DrawPaint) -> Option<Paint<'static>> {
    let mut out = Paint {
        anti_alias: true,
        blend_mode: BlendMode::SourceOver,
        ..Paint::default()
    };
    match paint {
        DrawPaint::Color(color) => {
            out.shader = Shader::SolidColor(skia_color(*color));
        }
        DrawPaint::Linear { from, to, stops } => {
            let start = Point::from_xy(
                from.first().copied().unwrap_or(0.0) as f32,
                from.get(1).copied().unwrap_or(0.0) as f32,
            );
            let end = Point::from_xy(
                to.first().copied().unwrap_or(0.0) as f32,
                to.get(1).copied().unwrap_or(0.0) as f32,
            );
            let shader = LinearGradient::new(
                start,
                end,
                gradient_stops(stops),
                SpreadMode::Pad,
                Transform::identity(),
            )?;
            out.shader = shader;
        }
        DrawPaint::Radial {
            center,
            radius,
            box_rect,
            stops,
        } => {
            let center_point = Point::from_xy(
                center.first().copied().unwrap_or(0.0) as f32,
                center.get(1).copied().unwrap_or(0.0) as f32,
            );
            let left = box_rect.first().copied().unwrap_or(0.0) as f32;
            let top = box_rect.get(1).copied().unwrap_or(0.0) as f32;
            let width = box_rect.get(2).copied().unwrap_or(0.0) as f32;
            let height = box_rect.get(3).copied().unwrap_or(0.0) as f32;
            let box_transform = Transform::from_row(width, 0.0, 0.0, height, left, top);
            let shader = RadialGradient::new(
                center_point,
                0.0,
                center_point,
                *radius as f32,
                gradient_stops(stops),
                SpreadMode::Pad,
                box_transform,
            )?;
            out.shader = shader;
        }
    }
    Some(out)
}

fn paint_with_opacity(paint: &DrawPaint, opacity: f64, blend: &str) -> Option<Paint<'static>> {
    let mut out = build_paint(paint)?;
    out.blend_mode = blend_mode(blend);
    if opacity < 1.0 {
        out.shader.apply_opacity(opacity.clamp(0.0, 1.0) as f32);
    }
    Some(out)
}

pub(crate) fn raster_path(commands: &[PathCommand], k: f64) -> Vec<PathCommand> {
    if !commands
        .iter()
        .any(|command| matches!(command, PathCommand::QuadTo(..) | PathCommand::CubicTo(..)))
    {
        return commands.to_vec();
    }
    let tolerance = (0.25 / k.max(0.1)).clamp(0.05, 2.0);
    let contours = flatten(commands, tolerance);
    let mut out = Vec::new();
    for contour in contours {
        let Some(first) = contour.first().copied() else {
            continue;
        };
        out.push(PathCommand::MoveTo(first));
        for point in contour.iter().skip(1) {
            out.push(PathCommand::LineTo(*point));
        }
        out.push(PathCommand::Close);
    }
    out
}

fn draw_fill(
    target: &mut Pixmap,
    path: &[PathCommand],
    paint: &DrawPaint,
    world: Affine,
    root: Affine,
    ctx: &RenderCtx<'_>,
    opacity: f64,
    blend: &str,
) {
    let flattened = raster_path(path, ctx.k);
    let Some(skia_path) = to_skia(&flattened) else {
        return;
    };
    let Some(paint) = paint_with_opacity(paint, opacity, blend) else {
        return;
    };
    let transform = device_transform(root, world, ctx.k).to_skia();
    target.fill_path(&skia_path, &paint, FillRule::Winding, transform, None);
}

fn draw_stroke(
    target: &mut Pixmap,
    path: &[PathCommand],
    stroke: &DrawStroke,
    world: Affine,
    root: Affine,
    ctx: &RenderCtx<'_>,
    opacity: f64,
    blend: &str,
) {
    let Some(skia_path) = to_skia(path) else {
        return;
    };
    let mut paint = Paint {
        anti_alias: true,
        blend_mode: blend_mode(blend),
        shader: Shader::SolidColor(skia_color(stroke.color)),
        ..Paint::default()
    };
    if opacity < 1.0 {
        paint.shader.apply_opacity(opacity.clamp(0.0, 1.0) as f32);
    }
    let line_cap = match stroke.cap.as_str() {
        "round" => LineCap::Round,
        "square" => LineCap::Square,
        _ => LineCap::Butt,
    };
    let line_join = match stroke.join.as_str() {
        "round" => LineJoin::Round,
        "bevel" => LineJoin::Bevel,
        _ => LineJoin::Miter,
    };
    let dash = if stroke.dash.len() >= 2 {
        let values: Vec<f32> = stroke.dash.iter().map(|v| *v as f32).collect();
        StrokeDash::new(values, stroke.dash_offset as f32)
    } else {
        None
    };
    let skia_stroke = Stroke {
        width: stroke.width as f32,
        miter_limit: 4.0,
        line_cap,
        line_join,
        dash,
    };
    let transform = device_transform(root, world, ctx.k).to_skia();
    target.stroke_path(&skia_path, &paint, &skia_stroke, transform, None);
}

fn draw_glyphs(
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
) {
    for outline in outlines {
        let unit_transform = unit_transforms
            .get(outline.unit)
            .copied()
            .unwrap_or(Affine::IDENTITY);
        let unit_opacity = unit_opacities.get(outline.unit).copied().unwrap_or(1.0);
        let effective_opacity = (opacity * unit_opacity).clamp(0.0, 1.0);
        if effective_opacity <= 0.0 {
            continue;
        }
        let flattened = raster_path(&outline.path, ctx.k);
        let Some(skia_path) = to_skia(&flattened) else {
            continue;
        };
        let Some(skia_paint) = paint_with_opacity(paint, effective_opacity, blend) else {
            continue;
        };
        let transform = device_transform(root, world, ctx.k)
            .multiply(unit_transform)
            .to_skia();
        target.fill_path(&skia_path, &skia_paint, FillRule::Winding, transform, None);
    }
}

fn draw_image(
    target: &mut Pixmap,
    node: &DrawNode,
    world: Affine,
    asset_id: &str,
    src: [f64; 4],
    dst: [f64; 4],
    radius: [f64; 4],
    root: Affine,
    ctx: &RenderCtx<'_>,
    opacity: f64,
    blend: &str,
) -> Result<(), EngineError> {
    let _ = node;
    let Some(still) = ctx.stills.images.get(asset_id) else {
        return Err(EngineError::new("asset_unavailable"));
    };
    let sx = src.first().copied().unwrap_or(0.0);
    let sy = src.get(1).copied().unwrap_or(0.0);
    let sw = src.get(2).copied().unwrap_or(0.0);
    let sh = src.get(3).copied().unwrap_or(0.0);
    if sw <= 0.0 || sh <= 0.0 {
        return Ok(());
    }
    let dx = dst.first().copied().unwrap_or(0.0);
    let dy = dst.get(1).copied().unwrap_or(0.0);
    let dw = dst.get(2).copied().unwrap_or(0.0);
    let dh = dst.get(3).copied().unwrap_or(0.0);
    if dw <= 0.0 || dh <= 0.0 {
        return Ok(());
    }
    let a = (dw / sw) as f32;
    let d = (dh / sh) as f32;
    let pattern_transform = Transform::from_row(
        a,
        0.0,
        0.0,
        d,
        (dx - sx * dw / sw) as f32,
        (dy - sy * dh / sh) as f32,
    );
    let shader = Pattern::new(
        still.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bilinear,
        opacity.clamp(0.0, 1.0) as f32,
        pattern_transform,
    );
    let paint = Paint {
        anti_alias: true,
        blend_mode: blend_mode(blend),
        shader,
        ..Paint::default()
    };
    let path = crate::path::rounded_rect(dx, dy, dw, dh, radius);
    let flattened = raster_path(&path, ctx.k);
    let Some(skia_path) = to_skia(&flattened) else {
        return Ok(());
    };
    let transform = device_transform(root, world, ctx.k).to_skia();
    target.fill_path(&skia_path, &paint, FillRule::Winding, transform, None);
    Ok(())
}

fn clip_surface(surface: &mut Pixmap, path: &[PathCommand], world: Affine, root: Affine, k: f64) {
    let flattened = raster_path(path, k);
    let Some(skia_path) = to_skia(&flattened) else {
        return;
    };
    let width = surface.width();
    let height = surface.height();
    let Some(mut mask) = Pixmap::new(width, height) else {
        return;
    };
    let paint = Paint {
        shader: Shader::SolidColor(Color::WHITE),
        ..Paint::default()
    };
    let transform = device_transform(root, world, k).to_skia();
    mask.fill_path(&skia_path, &paint, FillRule::Winding, transform, None);
    let factors = extract_alpha(&mask);
    multiply_channels(surface, &factors);
}

fn mask_coverage(
    mask: &MaskNode,
    root: Affine,
    ctx: &mut RenderCtx<'_>,
) -> Result<Rc<Vec<u8>>, EngineError> {
    if let Some(id) = &mask.source_id
        && let Some(cached) = ctx.mask_cache.get(id)
    {
        return Ok(Rc::clone(cached));
    }
    let mut mask_pixmap = new_pixmap(ctx.width, ctx.height)?;
    render_node(&mask.source, &mut mask_pixmap, root, ctx)?;
    let mut coverage = extract_alpha(&mask_pixmap);
    if mask.inverted {
        coverage = invert_factors(&coverage);
    }
    let coverage = Rc::new(coverage);
    if let Some(id) = &mask.source_id {
        ctx.mask_cache.insert(id.clone(), Rc::clone(&coverage));
    }
    Ok(coverage)
}

fn all_normal_blend(nodes: &[DrawNode]) -> bool {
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

fn render_group(
    backdrop: &mut Pixmap,
    world: Affine,
    opacity: f64,
    blend: &str,
    clip: &Option<[f64; 4]>,
    mask: &Option<MaskNode>,
    shadow: &Option<DrawShadow>,
    blur: f64,
    children: &[DrawNode],
    root: Affine,
    ctx: &mut RenderCtx<'_>,
) -> Result<(), EngineError> {
    if blur <= 0.0
        && shadow.is_none()
        && mask.is_none()
        && clip.is_none()
        && (opacity >= 1.0)
        && blend == "normal"
        && all_normal_blend(children)
    {
        for child in children {
            render_node(child, backdrop, root, ctx)?;
        }
        return Ok(());
    }
    let mut surface = new_pixmap(ctx.width, ctx.height)?;
    for child in children {
        render_node(child, &mut surface, root, ctx)?;
    }
    if let Some(rect) = clip {
        let path = crate::path::rounded_rect(
            rect.first().copied().unwrap_or(0.0),
            rect.get(1).copied().unwrap_or(0.0),
            rect.get(2).copied().unwrap_or(0.0),
            rect.get(3).copied().unwrap_or(0.0),
            [0.0; 4],
        );
        clip_surface(&mut surface, &path, world, root, ctx.k);
    }
    let mut surface = if blur > 0.0 {
        blur_surface(&surface, blur, ctx.k, (0, 0))
    } else {
        surface
    };
    if let Some(shadow) = shadow {
        surface = apply_shadow(surface, shadow, ctx.k);
    }
    if let Some(mask) = mask {
        let coverage = mask_coverage(mask, root, ctx)?;
        multiply_channels(&mut surface, &coverage);
    }
    scale_opacity(&mut surface, opacity);
    composite(backdrop, &surface, blend);
    Ok(())
}

fn render_node(
    node: &DrawNode,
    backdrop: &mut Pixmap,
    root: Affine,
    ctx: &mut RenderCtx<'_>,
) -> Result<(), EngineError> {
    match node {
        DrawNode::Group {
            world,
            opacity,
            blend,
            clip,
            mask,
            shadow,
            blur,
            children,
        } => render_group(
            backdrop, *world, *opacity, blend, clip, mask, shadow, *blur, children, root, ctx,
        ),
        DrawNode::Transition {
            kind,
            direction,
            progress,
            reveal,
            fade_opacity,
            outgoing,
            incoming,
        } => {
            let mut result = new_pixmap(ctx.width, ctx.height)?;
            render_transition(
                &mut result,
                kind,
                direction.as_deref(),
                *progress,
                *reveal,
                *fade_opacity,
                outgoing,
                incoming,
                root,
                ctx,
            )?;
            composite(backdrop, &result, "normal");
            Ok(())
        }
        DrawNode::Fill {
            world,
            path,
            paint,
            opacity,
            blend,
            mask,
            shadow,
            blur,
        } => {
            let is_radial = matches!(paint, DrawPaint::Radial { .. });
            if !is_radial && *blur <= 0.0 && shadow.is_none() && mask.is_none() {
                draw_fill(backdrop, path, paint, *world, root, ctx, *opacity, blend);
                return Ok(());
            }
            let mut surface = new_pixmap(ctx.width, ctx.height)?;
            let mut drew = false;
            if let DrawPaint::Radial {
                center,
                radius,
                box_rect,
                stops,
            } = paint
            {
                drew = draw_radial_fill(
                    &mut surface,
                    path,
                    *center,
                    *radius,
                    *box_rect,
                    stops,
                    *world,
                    root,
                    ctx,
                    1.0,
                    "normal",
                );
            }
            if !drew {
                draw_fill(&mut surface, path, paint, *world, root, ctx, 1.0, "normal");
            }
            let mut surface = if *blur > 0.0 {
                blur_surface(&surface, *blur, ctx.k, (0, 0))
            } else {
                surface
            };
            if let Some(shadow) = shadow {
                surface = apply_shadow(surface, shadow, ctx.k);
            }
            if let Some(mask) = mask {
                let coverage = mask_coverage(mask, root, ctx)?;
                multiply_channels(&mut surface, &coverage);
            }
            scale_opacity(&mut surface, *opacity);
            composite(backdrop, &surface, blend);
            Ok(())
        }
        DrawNode::Stroke {
            world,
            path,
            stroke,
            opacity,
            blend,
            mask,
            shadow,
            blur,
        } => {
            if *blur <= 0.0 && shadow.is_none() && mask.is_none() {
                draw_stroke(backdrop, path, stroke, *world, root, ctx, *opacity, blend);
                return Ok(());
            }
            let mut surface = new_pixmap(ctx.width, ctx.height)?;
            draw_stroke(&mut surface, path, stroke, *world, root, ctx, 1.0, "normal");
            let mut surface = if *blur > 0.0 {
                blur_surface(&surface, *blur, ctx.k, (0, 0))
            } else {
                surface
            };
            if let Some(shadow) = shadow {
                surface = apply_shadow(surface, shadow, ctx.k);
            }
            if let Some(mask) = mask {
                let coverage = mask_coverage(mask, root, ctx)?;
                multiply_channels(&mut surface, &coverage);
            }
            scale_opacity(&mut surface, *opacity);
            composite(backdrop, &surface, blend);
            Ok(())
        }
        DrawNode::Glyphs {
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
        } => {
            let is_radial = matches!(paint, DrawPaint::Radial { .. });
            if !is_radial && *blur <= 0.0 && shadow.is_none() && mask.is_none() {
                draw_glyphs(
                    backdrop,
                    *world,
                    unit_transforms,
                    unit_opacities,
                    outlines,
                    paint,
                    root,
                    ctx,
                    *opacity,
                    blend,
                );
                return Ok(());
            }
            let mut surface = new_pixmap(ctx.width, ctx.height)?;
            let mut drew = false;
            if is_radial {
                drew = draw_radial_glyphs(
                    &mut surface,
                    *world,
                    unit_transforms,
                    unit_opacities,
                    outlines,
                    paint,
                    root,
                    ctx,
                    1.0,
                    "normal",
                );
            }
            if !drew {
                draw_glyphs(
                    &mut surface,
                    *world,
                    unit_transforms,
                    unit_opacities,
                    outlines,
                    paint,
                    root,
                    ctx,
                    1.0,
                    "normal",
                );
            }
            let mut surface = if *blur > 0.0 {
                blur_surface(&surface, *blur, ctx.k, (0, 0))
            } else {
                surface
            };
            if let Some(shadow) = shadow {
                surface = apply_shadow(surface, shadow, ctx.k);
            }
            if let Some(mask) = mask {
                let coverage = mask_coverage(mask, root, ctx)?;
                multiply_channels(&mut surface, &coverage);
            }
            scale_opacity(&mut surface, *opacity);
            composite(backdrop, &surface, blend);
            Ok(())
        }
        DrawNode::Image {
            world,
            asset_id,
            src,
            dst,
            radius,
            opacity,
            blend,
            mask,
            shadow,
            blur,
        } => {
            if *blur <= 0.0 && shadow.is_none() && mask.is_none() {
                return draw_image(
                    backdrop, node, *world, asset_id, *src, *dst, *radius, root, ctx, *opacity,
                    blend,
                );
            }
            let mut surface = new_pixmap(ctx.width, ctx.height)?;
            draw_image(
                &mut surface,
                node,
                *world,
                asset_id,
                *src,
                *dst,
                *radius,
                root,
                ctx,
                1.0,
                "normal",
            )?;
            let mut surface = if *blur > 0.0 {
                blur_surface(&surface, *blur, ctx.k, (0, 0))
            } else {
                surface
            };
            if let Some(shadow) = shadow {
                surface = apply_shadow(surface, shadow, ctx.k);
            }
            if let Some(mask) = mask {
                let coverage = mask_coverage(mask, root, ctx)?;
                multiply_channels(&mut surface, &coverage);
            }
            scale_opacity(&mut surface, *opacity);
            composite(backdrop, &surface, blend);
            Ok(())
        }
    }
}

fn render_list_to_pixmap(
    list: &DrawList,
    root: Affine,
    ctx: &mut RenderCtx<'_>,
) -> Result<Pixmap, EngineError> {
    let mut pixmap = new_pixmap(ctx.width, ctx.height)?;
    for node in &list.nodes {
        render_node(node, &mut pixmap, root.multiply(list.root_transform), ctx)?;
    }
    Ok(pixmap)
}

fn render_transition(
    result: &mut Pixmap,
    kind: &str,
    _direction: Option<&str>,
    progress: f64,
    reveal: Option<[f64; 4]>,
    fade_opacity: Option<f64>,
    outgoing: &DrawList,
    incoming: &DrawList,
    root: Affine,
    ctx: &mut RenderCtx<'_>,
) -> Result<(), EngineError> {
    ctx.mask_cache.clear();
    let out_pix = render_list_to_pixmap(outgoing, root, ctx)?;
    ctx.mask_cache.clear();
    let mut in_pix = render_list_to_pixmap(incoming, root, ctx)?;
    match kind {
        "fade" => {
            composite(result, &out_pix, "normal");
            composite_opacity(result, &in_pix, fade_opacity.unwrap_or(progress));
        }
        "wipe" => {
            if let Some(rect) = reveal {
                let path = crate::path::rounded_rect(
                    rect.first().copied().unwrap_or(0.0),
                    rect.get(1).copied().unwrap_or(0.0),
                    rect.get(2).copied().unwrap_or(0.0),
                    rect.get(3).copied().unwrap_or(0.0),
                    [0.0; 4],
                );
                clip_surface(
                    &mut in_pix,
                    &path,
                    Affine::IDENTITY,
                    Affine::IDENTITY,
                    ctx.k,
                );
            }
            composite(result, &out_pix, "normal");
            composite(result, &in_pix, "normal");
        }
        _ => {
            composite(result, &out_pix, "normal");
            composite(result, &in_pix, "normal");
        }
    }
    Ok(())
}

pub(crate) fn render_frame(
    film: &Film,
    frame: u32,
    stills: &Stills,
    target: RenderTarget,
) -> Result<RgbaFrame, EngineError> {
    if i64::from(frame) < 0 || i64::from(frame) >= film.scene.duration_frames {
        return Err(EngineError::new("frame_out_of_range"));
    }
    let comp_w = film.scene.width.max(1) as u64;
    let comp_h = film.scene.height.max(1) as u64;
    if target.width < 16
        || target.width > 3840
        || target.height < 16
        || target.height > 3840
        || u64::from(target.width) * comp_h != u64::from(target.height) * comp_w
    {
        return Err(EngineError::new("invalid_render_target"));
    }
    let list = film.draw_list(frame)?;
    let k = f64::from(target.width) / comp_w as f64;
    let mut ctx = RenderCtx {
        width: target.width,
        height: target.height,
        k,
        stills,
        mask_cache: BTreeMap::new(),
    };
    let mut pixmap = new_pixmap(target.width, target.height)?;
    if list.nodes.len() == 1 {
        if let Some(DrawNode::Transition {
            kind,
            direction,
            progress,
            reveal,
            fade_opacity,
            outgoing,
            incoming,
        }) = list.nodes.first()
        {
            render_transition(
                &mut pixmap,
                kind,
                direction.as_deref(),
                *progress,
                *reveal,
                *fade_opacity,
                outgoing,
                incoming,
                list.root_transform,
                &mut ctx,
            )?;
        } else {
            for node in &list.nodes {
                render_node(node, &mut pixmap, list.root_transform, &mut ctx)?;
            }
        }
    } else {
        for node in &list.nodes {
            render_node(node, &mut pixmap, list.root_transform, &mut ctx)?;
        }
    }
    let mut data = pixmap.take_demultiplied();
    for pixel in data.as_chunks_mut::<4>().0 {
        let [_, _, _, alpha] = pixel;
        *alpha = 255;
    }
    Ok(RgbaFrame {
        width: target.width,
        height: target.height,
        data,
    })
}
