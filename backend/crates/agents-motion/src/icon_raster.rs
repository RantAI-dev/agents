//! Deterministic raster stills for bundled catalog icons (spec §4, §5).
//!
//! Lucide icons are a small, reviewed SVG subset (stroke-only paths and primitive shapes). This
//! module renders only that subset with the pinned tiny-skia rasteriser so a catalog icon placed
//! in Motion becomes a stable PNG without adding an SVG parser or a new dependency.

use tiny_skia::{LineCap, LineJoin, Paint, Path, Pixmap, Shader, Stroke, Transform};

use crate::path::{PathCommand, ellipse, parse_svg_path, rounded_rect, to_skia};

/// Rendered square size for a catalog icon still. All bundled icons use a 24-unit viewBox.
pub const ICON_RASTER_SIZE: u32 = 96;

const VIEWBOX: f64 = 24.0;
const STROKE_WIDTH: f64 = 2.0;
const ICON_COLOR: u32 = 0x111827FF;

fn attr(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(at) = rest.find(name) {
        let before = rest.get(..at)?;
        let boundary = at == 0
            || before
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_whitespace());
        let after_name = rest.get(at.saturating_add(name.len())..)?;
        let trimmed = after_name.trim_start();
        if boundary && trimmed.starts_with('=') {
            let value_part = trimmed.get(1..)?.trim_start();
            let quote = value_part.chars().next()?;
            if quote == '"' || quote == '\'' {
                let value_rest = value_part.get(quote.len_utf8()..)?;
                let end = value_rest.find(quote)?;
                return value_rest.get(..end).map(ToOwned::to_owned);
            }
        }
        rest = rest.get(at.saturating_add(name.len())..)?;
    }
    None
}

fn number(value: Option<String>) -> Option<f64> {
    value?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn points(raw: &str) -> Vec<[f64; 2]> {
    let numbers: Vec<f64> = raw
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .collect();
    let mut out = Vec::new();
    let mut index = 0usize;
    while let (Some(x), Some(y)) = (numbers.get(index), numbers.get(index.saturating_add(1))) {
        out.push([*x, *y]);
        index = index.saturating_add(2);
    }
    out
}

fn commands_to_path(commands: &[PathCommand]) -> Option<Path> {
    to_skia(commands)
}

fn primitive_path(name: &str, tag: &str) -> Option<Vec<PathCommand>> {
    match name {
        "path" => {
            let data = attr(tag, "d")?;
            let commands = parse_svg_path(&data);
            (!commands.is_empty()).then_some(commands)
        }
        "circle" => {
            let cx = number(attr(tag, "cx"))?;
            let cy = number(attr(tag, "cy"))?;
            let r = number(attr(tag, "r"))?;
            (r > 0.0).then(|| ellipse(cx, cy, r, r))
        }
        "ellipse" => {
            let cx = number(attr(tag, "cx"))?;
            let cy = number(attr(tag, "cy"))?;
            let rx = number(attr(tag, "rx"))?;
            let ry = number(attr(tag, "ry"))?;
            (rx > 0.0 && ry > 0.0).then(|| ellipse(cx, cy, rx, ry))
        }
        "line" => {
            let x1 = number(attr(tag, "x1"))?;
            let y1 = number(attr(tag, "y1"))?;
            let x2 = number(attr(tag, "x2"))?;
            let y2 = number(attr(tag, "y2"))?;
            Some(vec![
                PathCommand::MoveTo([x1, y1]),
                PathCommand::LineTo([x2, y2]),
            ])
        }
        "rect" => {
            let x = number(attr(tag, "x")).unwrap_or(0.0);
            let y = number(attr(tag, "y")).unwrap_or(0.0);
            let width = number(attr(tag, "width"))?;
            let height = number(attr(tag, "height"))?;
            if width <= 0.0 || height <= 0.0 {
                return None;
            }
            let rx = number(attr(tag, "rx")).unwrap_or(0.0);
            let ry = number(attr(tag, "ry")).unwrap_or(rx);
            let radius = rx.min(ry).max(0.0);
            Some(rounded_rect(x, y, width, height, [radius; 4]))
        }
        "polyline" | "polygon" => {
            let pts = points(&attr(tag, "points")?);
            let first = pts.first().copied()?;
            let mut commands = vec![PathCommand::MoveTo(first)];
            for point in pts.iter().skip(1) {
                commands.push(PathCommand::LineTo(*point));
            }
            if name == "polygon" {
                commands.push(PathCommand::Close);
            }
            Some(commands)
        }
        _ => None,
    }
}

fn draw_shape(pixmap: &mut Pixmap, commands: &[PathCommand], transform: Transform) {
    let Some(path) = commands_to_path(commands).and_then(|path| path.transform(transform)) else {
        return;
    };
    let color = tiny_skia::Color::from_rgba8(
        ((ICON_COLOR >> 24) & 0xff) as u8,
        ((ICON_COLOR >> 16) & 0xff) as u8,
        ((ICON_COLOR >> 8) & 0xff) as u8,
        (ICON_COLOR & 0xff) as u8,
    );
    let paint = Paint {
        shader: Shader::SolidColor(color),
        anti_alias: true,
        ..Paint::default()
    };
    let stroke = Stroke {
        width: (STROKE_WIDTH * (f64::from(ICON_RASTER_SIZE) / VIEWBOX)) as f32,
        miter_limit: 4.0,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        dash: None,
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Rasterises one bundled Lucide SVG into a deterministic RGBA PNG.
///
/// Returns `None` when the SVG is not the reviewed stroke-only subset or encodes no shapes.
#[must_use]
pub fn render_catalog_icon_png(svg: &str) -> Option<Vec<u8>> {
    let mut pixmap = Pixmap::new(ICON_RASTER_SIZE, ICON_RASTER_SIZE)?;
    let scale = f32::from(u16::try_from(ICON_RASTER_SIZE).ok()?) / (VIEWBOX as f32);
    let transform = Transform::from_scale(scale, scale);
    let mut rest = svg;
    let mut drawn = 0usize;
    while let Some(open) = rest.find('<') {
        let after = rest.get(open.saturating_add(1)..)?;
        let end = after.find('>')?;
        let raw_tag = after.get(..end)?;
        let tag = raw_tag.trim();
        if !tag.starts_with('/') && !tag.starts_with('!') && !tag.starts_with('?') {
            let name_end = tag
                .find(|ch: char| ch.is_whitespace() || ch == '/')
                .unwrap_or(tag.len());
            let name = tag.get(..name_end).unwrap_or("");
            if let Some(commands) = primitive_path(name, tag) {
                draw_shape(&mut pixmap, &commands, transform);
                drawn = drawn.saturating_add(1);
            }
        }
        rest = after.get(end.saturating_add(1)..)?;
    }
    if drawn == 0 {
        return None;
    }
    pixmap.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::render_catalog_icon_png;

    #[test]
    fn bundled_icon_svg_renders_deterministic_png() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"/></svg>"#;
        let first = render_catalog_icon_png(svg);
        let second = render_catalog_icon_png(svg);
        assert!(first.is_some(), "icon should rasterise");
        let png = first.unwrap_or_default();
        assert_eq!(Some(&png), second.as_ref());
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let pixmap = tiny_skia::Pixmap::decode_png(&png);
        assert!(pixmap.is_ok());
        assert!(render_catalog_icon_png("<svg></svg>").is_none());
    }
}
