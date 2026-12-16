//! Text shaping, layout and ownership of unhinted swash outlines (§11.8).

use std::collections::BTreeMap;

use cosmic_text::{
    Align, Attrs, Buffer, CacheKey, CacheKeyFlags, Command as ZenoCommand, Family, FeatureTag,
    FontFeatures, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};

use crate::error::EngineError;
use crate::fonts::Fonts;
use crate::path::PathCommand;
use crate::schema::{Animate, Layer, Scene, Style};

#[derive(Debug, Clone)]
pub(crate) struct LaidGlyph {
    pub unit: usize,
    pub path: Vec<PathCommand>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TextUnit {
    pub center: [f64; 2],
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TextLayout {
    pub glyphs: Vec<LaidGlyph>,
    pub units: Vec<TextUnit>,
}

#[derive(Debug, Clone)]
struct RawGlyph {
    x: f64,
    y: f64,
    w: f64,
    start: usize,
    end: usize,
    x_offset: f64,
    y_offset: f64,
    cache_key: CacheKey,
    ellipsis: bool,
}

#[derive(Debug, Clone)]
struct RawLine {
    text: String,
    top: f64,
    baseline: f64,
    height: f64,
    width: f64,
    glyphs: Vec<RawGlyph>,
}

#[derive(Debug, Clone)]
struct PositionedGlyph {
    x: f64,
    w: f64,
    path: Vec<PathCommand>,
    start: usize,
    end: usize,
    whitespace: bool,
    ellipsis: bool,
}

impl PositionedGlyph {
    fn left(&self) -> f64 {
        self.x
    }

    fn right(&self) -> f64 {
        self.x + self.w
    }
}

struct PendingUnit {
    min_x: f64,
    max_x: f64,
    line_top: f64,
    line_bottom: f64,
}

impl PendingUnit {
    fn new(line_top: f64, line_bottom: f64) -> Self {
        Self {
            min_x: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            line_top,
            line_bottom,
        }
    }

    fn include(&mut self, left: f64, right: f64) {
        if left < self.min_x {
            self.min_x = left;
        }
        if right > self.max_x {
            self.max_x = right;
        }
    }

    fn finish(mut self) -> Option<TextUnit> {
        if !self.min_x.is_finite() || !self.max_x.is_finite() {
            self.min_x = 0.0;
            self.max_x = 0.0;
        }
        Some(TextUnit {
            center: [
                (self.min_x + self.max_x) / 2.0,
                (self.line_top + self.line_bottom) / 2.0,
            ],
        })
    }
}

/// Build the text layouts for every text layer in the film.
pub(crate) fn layout_text_layers(
    scene: &Scene,
    fonts: &Fonts,
) -> Result<BTreeMap<String, TextLayout>, EngineError> {
    let mut db = cosmic_text::fontdb::Database::new();
    for face in &fonts.faces {
        db.load_font_data(face.data.clone());
    }
    let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), db);
    let mut swash_cache = SwashCache::new();
    let mut layouts = BTreeMap::new();
    for shot in &scene.scenes {
        for layer in &shot.layers {
            if layer.layer_type != "text" {
                continue;
            }
            let layout = layout_one(layer, fonts, &mut font_system, &mut swash_cache)?;
            layouts.insert(layer.id.clone(), layout);
        }
    }
    Ok(layouts)
}

fn resolve_family(font: &str) -> &'static str {
    let lower = font.to_ascii_lowercase();
    if lower.contains("mono") {
        "brand-mono"
    } else if lower.contains("serif") && !lower.contains("sans") {
        "brand-serif"
    } else {
        "brand-sans"
    }
}

fn family_name(fonts: &Fonts, token: &str) -> Option<&'static str> {
    fonts
        .faces
        .iter()
        .find(|face| face.token == token)
        .map(|face| face.family)
}

fn shape_buffer(
    font_system: &mut FontSystem,
    text: &str,
    attrs: &Attrs<'_>,
    style: &Style,
    wrap_width: f64,
    line_height: f64,
    animate: Option<&Animate>,
) -> Vec<RawLine> {
    let metrics = Metrics::new(style.size as f32, (style.size * line_height) as f32);
    let mut buffer = Buffer::new(font_system, metrics);
    {
        let mut borrowed = buffer.borrow_with(font_system);
        borrowed.set_wrap(Wrap::WordOrGlyph);
        borrowed.set_size(Some(wrap_width as f32), None);
        borrowed.set_text(text, attrs, Shaping::Advanced, Some(Align::Left));
        let hinting = cosmic_text::Hinting::Disabled;
        borrowed.set_hinting(hinting);
        borrowed.shape_until_scroll(false);
    }
    let _ = animate;
    let mut lines = Vec::new();
    for run in buffer.layout_runs() {
        let mut glyphs = Vec::with_capacity(run.glyphs.len());
        for glyph in run.glyphs {
            let mut physical = glyph.physical((0.0, 0.0), 1.0);
            physical.cache_key.flags |= CacheKeyFlags::DISABLE_HINTING;
            glyphs.push(RawGlyph {
                x: f64::from(glyph.x),
                y: f64::from(glyph.y),
                w: f64::from(glyph.w),
                start: glyph.start,
                end: glyph.end,
                x_offset: f64::from(glyph.x_offset) * f64::from(glyph.font_size),
                y_offset: f64::from(glyph.y_offset) * f64::from(glyph.font_size),
                cache_key: physical.cache_key,
                ellipsis: false,
            });
        }
        lines.push(RawLine {
            text: run.text.to_owned(),
            top: f64::from(run.line_top),
            baseline: f64::from(run.line_y),
            height: f64::from(run.line_height),
            width: f64::from(run.line_w),
            glyphs,
        });
    }
    lines
}

fn layout_one(
    layer: &Layer,
    fonts: &Fonts,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
) -> Result<TextLayout, EngineError> {
    let style = layer
        .style
        .as_ref()
        .ok_or_else(|| EngineError::new("font_unavailable"))?;
    let box_rect = layer.box_f64();
    let box_left = box_rect.first().copied().unwrap_or(0.0);
    let box_top = box_rect.get(1).copied().unwrap_or(0.0);
    let box_width = box_rect.get(2).copied().unwrap_or(0.0);
    let token = resolve_family(&style.font);
    let family = family_name(fonts, token).ok_or_else(|| EngineError::new("font_unavailable"))?;
    let line_height = style.line_height.unwrap_or(1.12);
    let letter_spacing = style.letter_spacing.unwrap_or(0.0);
    let wrap_width = style.wrap_width.unwrap_or(box_width).max(1.0);
    let weight = if style.weight.is_finite() {
        if matches!(token, "brand-sans" | "brand-mono" | "brand-serif") {
            ((style.weight / 100.0).round() * 100.0).clamp(100.0, 900.0) as u16
        } else {
            400
        }
    } else {
        400
    };
    let normalized = crate::schema::coverage::normalize_text(layer.text.as_deref().unwrap_or(""));
    let mut attrs = Attrs::new()
        .family(Family::Name(family))
        .weight(Weight(weight))
        .cache_key_flags(CacheKeyFlags::DISABLE_HINTING);
    let animate_by_character = layer
        .animate
        .as_ref()
        .is_some_and(|animate| animate.by == "character");
    if letter_spacing != 0.0 && style.size > 0.0 {
        attrs = attrs.letter_spacing((letter_spacing / style.size) as f32);
    }
    if letter_spacing != 0.0 || animate_by_character {
        let mut features = FontFeatures::new();
        for tag in [
            FeatureTag::STANDARD_LIGATURES,
            FeatureTag::CONTEXTUAL_LIGATURES,
            FeatureTag::DISCRETIONARY_LIGATURES,
            FeatureTag::CONTEXTUAL_ALTERNATES,
        ] {
            features.set(tag, 0);
        }
        attrs = attrs.font_features(features);
    }
    let mut raw_lines = shape_buffer(
        font_system,
        &normalized,
        &attrs,
        style,
        wrap_width,
        line_height,
        layer.animate.as_ref(),
    );
    let align = style.align.as_deref().unwrap_or("left");
    // Shape the ellipsis with the same attributes before clipping lines.
    let ellipsis = if let Some(max_lines) = style.max_lines {
        if raw_lines.len() > max_lines as usize {
            raw_lines.truncate(max_lines as usize);
            Some(shape_ellipsis(font_system, &attrs, style, line_height))
        } else {
            None
        }
    } else {
        None
    };
    if let Some(mut ell) = ellipsis
        && let Some(last) = raw_lines.last_mut()
    {
        let ell_advance: f64 = ell.iter().map(|g| g.w).sum();
        let mut width = last
            .glyphs
            .iter()
            .map(|g| g.x + g.w)
            .fold(0.0_f64, f64::max);
        while !last.glyphs.is_empty() && width + ell_advance > wrap_width {
            let popped = last.glyphs.pop();
            width = last
                .glyphs
                .iter()
                .map(|g| g.x + g.w)
                .fold(0.0_f64, f64::max);
            let _ = popped;
        }
        let mut pen = width;
        for glyph in &mut ell {
            glyph.x = pen;
            pen += glyph.w;
            glyph.start = usize::MAX;
            glyph.end = usize::MAX;
            glyph.ellipsis = true;
        }
        last.glyphs.extend(ell);
        last.width = width + ell_advance;
    }
    // Resolve outlines for each unique cache key.
    let mut outline_cache: BTreeMap<CacheKey, Vec<PathCommand>> = BTreeMap::new();
    let mut pending_lines: Vec<(Vec<PositionedGlyph>, f64, f64, f64)> = Vec::new();
    for line in &raw_lines {
        let line_width = line
            .glyphs
            .iter()
            .map(|g| g.x + g.w)
            .fold(0.0_f64, f64::max)
            .max(line.width);
        let align_offset = match align {
            "center" => (box_width - line_width) / 2.0,
            "right" => box_width - line_width,
            _ => 0.0,
        };
        let mut glyphs = Vec::with_capacity(line.glyphs.len());
        for raw in &line.glyphs {
            let relative = outline_cache
                .entry(raw.cache_key)
                .or_insert_with(|| {
                    swash_cache
                        .get_outline_commands(font_system, raw.cache_key)
                        .map(convert_outline)
                        .unwrap_or_default()
                })
                .clone();
            let origin_x = box_left + align_offset + raw.x + raw.x_offset;
            let baseline_y = box_top + line.baseline + raw.y - raw.y_offset;
            let path: Vec<PathCommand> = relative
                .iter()
                .map(|command| translate_flip(command, origin_x, baseline_y))
                .collect();
            let cluster_text = line.text.get(raw.start..raw.end).unwrap_or("");
            let whitespace = !raw.ellipsis
                && !cluster_text.is_empty()
                && cluster_text.chars().all(char::is_whitespace);
            glyphs.push(PositionedGlyph {
                x: box_left + align_offset + raw.x + raw.x_offset,
                w: raw.w,
                path,
                start: raw.start,
                end: raw.end,
                whitespace,
                ellipsis: raw.ellipsis,
            });
        }
        pending_lines.push((
            glyphs,
            box_top + line.top,
            box_top + line.top + line.height,
            line_width,
        ));
    }
    let mode = layer.animate.as_ref().map(|animate| animate.by.as_str());
    let mut units: Vec<TextUnit> = Vec::new();
    let mut laid_glyphs: Vec<LaidGlyph> = Vec::new();
    match mode {
        None => {
            units.push(TextUnit { center: [0.0, 0.0] });
            for (glyphs, _, _, _) in &pending_lines {
                for glyph in glyphs {
                    if !glyph.path.is_empty() {
                        laid_glyphs.push(LaidGlyph {
                            unit: 0,
                            path: glyph.path.clone(),
                        });
                    }
                }
            }
        }
        Some("line") => {
            for (glyphs, top, bottom, width) in &pending_lines {
                let mut pending = PendingUnit::new(*top, *bottom);
                if glyphs.is_empty() {
                    pending.include(box_left, box_left + *width);
                } else {
                    for glyph in glyphs {
                        pending.include(glyph.left(), glyph.right());
                    }
                }
                let unit = units.len();
                if let Some(unit_data) = pending.finish() {
                    units.push(unit_data);
                }
                for glyph in glyphs {
                    if !glyph.path.is_empty() {
                        laid_glyphs.push(LaidGlyph {
                            unit,
                            path: glyph.path.clone(),
                        });
                    }
                }
            }
        }
        Some("word") => {
            for (glyphs, top, bottom, _) in &pending_lines {
                let mut current: Option<(usize, PendingUnit)> = None;
                let flush = |current: &mut Option<(usize, PendingUnit)>,
                             units: &mut Vec<TextUnit>| {
                    if let Some((_, pending)) = current.take()
                        && let Some(data) = pending.finish()
                    {
                        units.push(data);
                    }
                };
                for glyph in glyphs {
                    if glyph.whitespace {
                        flush(&mut current, &mut units);
                        continue;
                    }
                    if current.is_none() {
                        current = Some((units.len(), PendingUnit::new(*top, *bottom)));
                    }
                    if let Some((unit, pending)) = &mut current {
                        let unit_id = *unit;
                        pending.include(glyph.left(), glyph.right());
                        if !glyph.path.is_empty() {
                            laid_glyphs.push(LaidGlyph {
                                unit: unit_id,
                                path: glyph.path.clone(),
                            });
                        }
                    }
                }
                flush(&mut current, &mut units);
            }
        }
        Some("character") => {
            for (glyphs, top, bottom, _) in &pending_lines {
                let mut index = 0usize;
                while let Some(glyph) = glyphs.get(index) {
                    let mut end = index + 1;
                    if !glyph.ellipsis {
                        while let Some(next) = glyphs.get(end) {
                            if next.ellipsis || next.start != glyph.start || next.end != glyph.end {
                                break;
                            }
                            end += 1;
                        }
                    }
                    let skip = glyph.whitespace;
                    if !skip {
                        let mut pending = PendingUnit::new(*top, *bottom);
                        for cluster in glyphs.get(index..end).unwrap_or(&[]) {
                            pending.include(cluster.left(), cluster.right());
                        }
                        let unit_id = if let Some(data) = pending.finish() {
                            units.push(data);
                            units.len().saturating_sub(1)
                        } else {
                            units.len().saturating_sub(1)
                        };
                        for cluster in glyphs.get(index..end).unwrap_or(&[]) {
                            if !cluster.path.is_empty() {
                                laid_glyphs.push(LaidGlyph {
                                    unit: unit_id,
                                    path: cluster.path.clone(),
                                });
                            }
                        }
                    }
                    index = end;
                }
            }
        }
        _ => {}
    }
    Ok(TextLayout {
        glyphs: laid_glyphs,
        units,
    })
}

fn shape_ellipsis(
    font_system: &mut FontSystem,
    attrs: &Attrs<'_>,
    style: &Style,
    line_height: f64,
) -> Vec<RawGlyph> {
    let metrics = Metrics::new(style.size as f32, (style.size * line_height) as f32);
    let mut buffer = Buffer::new(font_system, metrics);
    {
        let mut borrowed = buffer.borrow_with(font_system);
        borrowed.set_wrap(Wrap::None);
        borrowed.set_size(None, None);
        borrowed.set_text("\u{2026}", attrs, Shaping::Advanced, Some(Align::Left));
        borrowed.set_hinting(cosmic_text::Hinting::Disabled);
        borrowed.shape_until_scroll(false);
    }
    let mut glyphs = Vec::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            let mut physical = glyph.physical((0.0, 0.0), 1.0);
            physical.cache_key.flags |= CacheKeyFlags::DISABLE_HINTING;
            glyphs.push(RawGlyph {
                x: f64::from(glyph.x),
                y: f64::from(glyph.y),
                w: f64::from(glyph.w),
                start: glyph.start,
                end: glyph.end,
                x_offset: 0.0,
                y_offset: 0.0,
                cache_key: physical.cache_key,
                ellipsis: true,
            });
        }
    }
    glyphs
}

fn convert_outline(commands: &[ZenoCommand]) -> Vec<PathCommand> {
    let mut out = Vec::with_capacity(commands.len());
    for command in commands {
        match command {
            ZenoCommand::MoveTo(p) => {
                out.push(PathCommand::MoveTo([f64::from(p.x), f64::from(p.y)]));
            }
            ZenoCommand::LineTo(p) => {
                out.push(PathCommand::LineTo([f64::from(p.x), f64::from(p.y)]));
            }
            ZenoCommand::QuadTo(c, p) => {
                out.push(PathCommand::QuadTo(
                    [f64::from(c.x), f64::from(c.y)],
                    [f64::from(p.x), f64::from(p.y)],
                ));
            }
            ZenoCommand::CurveTo(c1, c2, p) => {
                out.push(PathCommand::CubicTo(
                    [f64::from(c1.x), f64::from(c1.y)],
                    [f64::from(c2.x), f64::from(c2.y)],
                    [f64::from(p.x), f64::from(p.y)],
                ));
            }
            ZenoCommand::Close => out.push(PathCommand::Close),
        }
    }
    out
}

fn translate_flip(command: &PathCommand, ox: f64, baseline_y: f64) -> PathCommand {
    let map = |p: [f64; 2]| [ox + p[0], baseline_y - p[1]];
    match command {
        PathCommand::MoveTo(p) => PathCommand::MoveTo(map(*p)),
        PathCommand::LineTo(p) => PathCommand::LineTo(map(*p)),
        PathCommand::QuadTo(c, p) => PathCommand::QuadTo(map(*c), map(*p)),
        PathCommand::CubicTo(c1, c2, p) => PathCommand::CubicTo(map(*c1), map(*c2), map(*p)),
        PathCommand::Close => PathCommand::Close,
    }
}
