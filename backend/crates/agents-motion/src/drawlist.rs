//! Evaluated draw-list tree, canonical binary encoding and SHA-256 (§7.2).

use sha2::{Digest, Sha256};

use crate::path::PathCommand;
use crate::schema::{Gradient, Paint, Stop};

/// A 2D affine matrix `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Affine {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Translation matrix.
    #[must_use]
    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    /// Compose `self` after `other` (`self * other`, applying `other` first).
    #[must_use]
    pub fn multiply(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    /// Apply the matrix to a point.
    #[must_use]
    pub fn apply(self, point: [f64; 2]) -> [f64; 2] {
        [
            self.a * point[0] + self.c * point[1] + self.e,
            self.b * point[0] + self.d * point[1] + self.f,
        ]
    }

    /// Determinant.
    #[must_use]
    pub fn determinant(self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// Inverse, or `None` when singular.
    #[must_use]
    pub fn invert(self) -> Option<Self> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        Some(Self {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        })
    }

    /// Convert to a `tiny-skia` transform (f32 at the raster boundary).
    #[must_use]
    pub fn to_skia(self) -> tiny_skia::Transform {
        tiny_skia::Transform::from_row(
            self.a as f32,
            self.b as f32,
            self.c as f32,
            self.d as f32,
            self.e as f32,
            self.f as f32,
        )
    }
}

impl serde::Serialize for Affine {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeTuple;
        let mut tuple = serializer.serialize_tuple(6)?;
        for value in [self.a, self.b, self.c, self.d, self.e, self.f] {
            tuple.serialize_element(&value)?;
        }
        tuple.end()
    }
}

/// Parsed straight RGBA color.
pub type Rgba8 = [u8; 4];

/// One resolved gradient stop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawStop {
    pub offset: f64,
    pub color: Rgba8,
}

/// Paint resolved into untransformed stage coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawPaint {
    Color(Rgba8),
    Linear {
        from: [f64; 2],
        to: [f64; 2],
        stops: Vec<DrawStop>,
    },
    Radial {
        center: [f64; 2],
        radius: f64,
        box_rect: [f64; 4],
        stops: Vec<DrawStop>,
    },
}

/// Stroke resolved to concrete values.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawStroke {
    pub color: Rgba8,
    pub width: f64,
    pub join: String,
    pub cap: String,
    pub dash: Vec<f64>,
    pub dash_offset: f64,
}

/// Drop shadow resolved to concrete values.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawShadow {
    pub color: Rgba8,
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur: f64,
}

/// Mask source and inversion flag.
#[derive(Debug, Clone)]
pub struct MaskNode {
    pub source_id: Option<String>,
    pub source: Box<DrawNode>,
    pub inverted: bool,
}

/// One glyph outline with its animation unit index.
#[derive(Debug, Clone)]
pub struct GlyphOutline {
    pub unit: usize,
    pub path: Vec<PathCommand>,
}

/// A node of the evaluated draw list.
#[derive(Debug, Clone)]
pub enum DrawNode {
    Group {
        world: Affine,
        opacity: f64,
        blend: String,
        clip: Option<[f64; 4]>,
        mask: Option<MaskNode>,
        shadow: Option<DrawShadow>,
        blur: f64,
        children: Vec<DrawNode>,
    },
    Fill {
        world: Affine,
        path: Vec<PathCommand>,
        paint: DrawPaint,
        opacity: f64,
        blend: String,
        mask: Option<MaskNode>,
        shadow: Option<DrawShadow>,
        blur: f64,
    },
    Stroke {
        world: Affine,
        path: Vec<PathCommand>,
        stroke: DrawStroke,
        opacity: f64,
        blend: String,
        mask: Option<MaskNode>,
        shadow: Option<DrawShadow>,
        blur: f64,
    },
    Glyphs {
        world: Affine,
        unit_transforms: Vec<Affine>,
        unit_opacities: Vec<f64>,
        outlines: Vec<GlyphOutline>,
        paint: DrawPaint,
        opacity: f64,
        blend: String,
        mask: Option<MaskNode>,
        shadow: Option<DrawShadow>,
        blur: f64,
    },
    Image {
        world: Affine,
        asset_id: String,
        src: [f64; 4],
        dst: [f64; 4],
        radius: [f64; 4],
        opacity: f64,
        blend: String,
        mask: Option<MaskNode>,
        shadow: Option<DrawShadow>,
        blur: f64,
    },
    Transition {
        kind: String,
        direction: Option<String>,
        progress: f64,
        reveal: Option<[f64; 4]>,
        fade_opacity: Option<f64>,
        outgoing: Box<DrawList>,
        incoming: Box<DrawList>,
    },
}

/// The evaluated draw list for one frame.
#[derive(Debug, Clone)]
pub struct DrawList {
    pub root_transform: Affine,
    pub nodes: Vec<DrawNode>,
}

impl DrawList {
    /// Canonical binary encoding: `MDL`, u16 version 1, little-endian payload.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::default();
        writer.write_bytes(b"MDL");
        writer.write_u16(1);
        write_draw_list(&mut writer, self);
        writer.bytes
    }

    /// Lowercase hex SHA-256 of the canonical encoding.
    #[must_use]
    pub fn sha256(&self) -> String {
        let digest = Sha256::digest(self.encode());
        let mut out = String::with_capacity(64);
        for byte in digest {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
        }
        out
    }
}

/// Parse a validated color string into straight RGBA8.
#[must_use]
pub fn parse_color(value: &str) -> Rgba8 {
    let hex = value.strip_prefix('#').unwrap_or("");
    let byte = |index: usize| -> u8 {
        let pair = hex.get(index..index + 2).unwrap_or("00");
        u8::from_str_radix(pair, 16).unwrap_or(0)
    };
    let r = byte(0);
    let g = byte(2);
    let b = byte(4);
    let a = if hex.len() == 8 { byte(6) } else { 255 };
    [r, g, b, a]
}

fn resolve_stops(stops: &[Stop]) -> Vec<DrawStop> {
    stops
        .iter()
        .map(|stop| DrawStop {
            offset: stop.offset,
            color: parse_color(&stop.color),
        })
        .collect()
}

/// Resolve a schema paint into untransformed stage coordinates using the layer box.
#[must_use]
pub fn resolve_paint(paint: &Paint, box_rect: [f64; 4]) -> DrawPaint {
    match paint {
        Paint::Color(color) => DrawPaint::Color(parse_color(color)),
        Paint::Gradient(Gradient::Linear { from, to, stops }) => {
            let left = box_rect.first().copied().unwrap_or(0.0);
            let top = box_rect.get(1).copied().unwrap_or(0.0);
            let width = box_rect.get(2).copied().unwrap_or(0.0);
            let height = box_rect.get(3).copied().unwrap_or(0.0);
            let map = |p: [f64; 2]| {
                [
                    left + p.first().copied().unwrap_or(0.0) * width,
                    top + p.get(1).copied().unwrap_or(0.0) * height,
                ]
            };
            DrawPaint::Linear {
                from: map(*from),
                to: map(*to),
                stops: resolve_stops(stops),
            }
        }
        Paint::Gradient(Gradient::Radial {
            center,
            radius,
            stops,
        }) => DrawPaint::Radial {
            center: *center,
            radius: *radius,
            box_rect,
            stops: resolve_stops(stops),
        },
    }
}

#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn write_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn write_bool(&mut self, value: bool) {
        self.write_u8(u8::from(value));
    }

    fn write_u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn write_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn write_f64(&mut self, value: f64) {
        self.write_bytes(&value.to_bits().to_le_bytes());
    }

    fn write_string(&mut self, value: &str) {
        let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
        self.write_u32(length);
        self.write_bytes(value.as_bytes());
    }

    fn write_affine(&mut self, value: Affine) {
        for part in [value.a, value.b, value.c, value.d, value.e, value.f] {
            self.write_f64(part);
        }
    }

    fn write_rgba(&mut self, value: Rgba8) {
        self.write_bytes(&value);
    }

    fn write_color(&mut self, value: Rgba8) {
        self.write_rgba(value);
    }

    fn write_path(&mut self, path: &[PathCommand]) {
        let count = u32::try_from(path.len()).unwrap_or(u32::MAX);
        self.write_u32(count);
        for command in path {
            match command {
                PathCommand::MoveTo(p) => {
                    self.write_u8(1);
                    self.write_point(*p);
                }
                PathCommand::LineTo(p) => {
                    self.write_u8(2);
                    self.write_point(*p);
                }
                PathCommand::QuadTo(c, p) => {
                    self.write_u8(3);
                    self.write_point(*c);
                    self.write_point(*p);
                }
                PathCommand::CubicTo(c1, c2, p) => {
                    self.write_u8(4);
                    self.write_point(*c1);
                    self.write_point(*c2);
                    self.write_point(*p);
                }
                PathCommand::Close => self.write_u8(5),
            }
        }
    }

    fn write_point(&mut self, p: [f64; 2]) {
        self.write_f64(p[0]);
        self.write_f64(p[1]);
    }

    fn write_stops(&mut self, stops: &[DrawStop]) {
        let count = u32::try_from(stops.len()).unwrap_or(u32::MAX);
        self.write_u32(count);
        for stop in stops {
            self.write_f64(stop.offset);
            self.write_color(stop.color);
        }
    }

    fn write_paint(&mut self, paint: &DrawPaint) {
        match paint {
            DrawPaint::Color(color) => {
                self.write_u8(1);
                self.write_color(*color);
            }
            DrawPaint::Linear { from, to, stops } => {
                self.write_u8(2);
                self.write_point(*from);
                self.write_point(*to);
                self.write_stops(stops);
            }
            DrawPaint::Radial {
                center,
                radius,
                box_rect,
                stops,
            } => {
                self.write_u8(3);
                self.write_point(*center);
                self.write_f64(*radius);
                for v in box_rect {
                    self.write_f64(*v);
                }
                self.write_stops(stops);
            }
        }
    }

    fn write_shadow(&mut self, shadow: &DrawShadow) {
        self.write_color(shadow.color);
        self.write_f64(shadow.offset_x);
        self.write_f64(shadow.offset_y);
        self.write_f64(shadow.blur);
    }

    fn write_mask(&mut self, mask: &Option<MaskNode>) {
        match mask {
            None => self.write_u8(0),
            Some(mask) => {
                self.write_u8(1);
                match &mask.source_id {
                    None => self.write_u8(0),
                    Some(id) => {
                        self.write_u8(1);
                        self.write_string(id);
                    }
                }
                self.write_bool(mask.inverted);
                write_node(self, &mask.source);
            }
        }
    }
}

fn write_common(
    writer: &mut Writer,
    world: Affine,
    opacity: f64,
    blend: &str,
    mask: &Option<MaskNode>,
    shadow: &Option<DrawShadow>,
    blur: f64,
) {
    writer.write_affine(world);
    writer.write_f64(opacity);
    writer.write_string(blend);
    writer.write_mask(mask);
    match shadow {
        None => writer.write_u8(0),
        Some(shadow) => {
            writer.write_u8(1);
            writer.write_shadow(shadow);
        }
    }
    writer.write_f64(blur);
}

fn write_draw_list(writer: &mut Writer, list: &DrawList) {
    writer.write_affine(list.root_transform);
    let count = u32::try_from(list.nodes.len()).unwrap_or(u32::MAX);
    writer.write_u32(count);
    for node in &list.nodes {
        write_node(writer, node);
    }
}

fn write_node(writer: &mut Writer, node: &DrawNode) {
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
        } => {
            writer.write_u8(1);
            write_common(writer, *world, *opacity, blend, mask, shadow, *blur);
            match clip {
                None => writer.write_u8(0),
                Some(rect) => {
                    writer.write_u8(1);
                    for v in rect {
                        writer.write_f64(*v);
                    }
                }
            }
            let count = u32::try_from(children.len()).unwrap_or(u32::MAX);
            writer.write_u32(count);
            for child in children {
                write_node(writer, child);
            }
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
            writer.write_u8(2);
            write_common(writer, *world, *opacity, blend, mask, shadow, *blur);
            writer.write_path(path);
            writer.write_paint(paint);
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
            writer.write_u8(3);
            write_common(writer, *world, *opacity, blend, mask, shadow, *blur);
            writer.write_path(path);
            writer.write_color(stroke.color);
            writer.write_f64(stroke.width);
            writer.write_string(&stroke.join);
            writer.write_string(&stroke.cap);
            let count = u32::try_from(stroke.dash.len()).unwrap_or(u32::MAX);
            writer.write_u32(count);
            for v in &stroke.dash {
                writer.write_f64(*v);
            }
            writer.write_f64(stroke.dash_offset);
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
            writer.write_u8(4);
            write_common(writer, *world, *opacity, blend, mask, shadow, *blur);
            let count = u32::try_from(unit_transforms.len()).unwrap_or(u32::MAX);
            writer.write_u32(count);
            for transform in unit_transforms {
                writer.write_affine(*transform);
            }
            let count = u32::try_from(unit_opacities.len()).unwrap_or(u32::MAX);
            writer.write_u32(count);
            for opacity in unit_opacities {
                writer.write_f64(*opacity);
            }
            let count = u32::try_from(outlines.len()).unwrap_or(u32::MAX);
            writer.write_u32(count);
            for outline in outlines {
                writer.write_u32(u32::try_from(outline.unit).unwrap_or(u32::MAX));
                writer.write_path(&outline.path);
            }
            writer.write_paint(paint);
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
            writer.write_u8(5);
            write_common(writer, *world, *opacity, blend, mask, shadow, *blur);
            writer.write_string(asset_id);
            for v in src {
                writer.write_f64(*v);
            }
            for v in dst {
                writer.write_f64(*v);
            }
            for v in radius {
                writer.write_f64(*v);
            }
        }
        DrawNode::Transition {
            kind,
            direction,
            progress,
            reveal,
            fade_opacity,
            outgoing,
            incoming,
        } => {
            writer.write_u8(6);
            writer.write_string(kind);
            match direction {
                None => writer.write_u8(0),
                Some(direction) => {
                    writer.write_u8(1);
                    writer.write_string(direction);
                }
            }
            writer.write_f64(*progress);
            match reveal {
                None => writer.write_u8(0),
                Some(rect) => {
                    writer.write_u8(1);
                    for v in rect {
                        writer.write_f64(*v);
                    }
                }
            }
            match fade_opacity {
                None => writer.write_u8(0),
                Some(opacity) => {
                    writer.write_u8(1);
                    writer.write_f64(*opacity);
                }
            }
            write_draw_list(writer, outgoing);
            write_draw_list(writer, incoming);
        }
    }
}
