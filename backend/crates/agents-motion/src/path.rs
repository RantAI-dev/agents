//! SVG path-data parsing, rounded rectangles and path flattening.

use tiny_skia::{Path, PathBuilder};

use crate::detmath::{atan2, cos, sin, tan};

/// One Bézier path command in document (stage or box-local) pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCommand {
    MoveTo([f64; 2]),
    LineTo([f64; 2]),
    QuadTo([f64; 2], [f64; 2]),
    CubicTo([f64; 2], [f64; 2], [f64; 2]),
    Close,
}

const KAPPA: f64 = 0.552_284_749_830_793_6;

/// Build a rounded rectangle path in box-local pixels.
#[must_use]
pub fn rounded_rect(x: f64, y: f64, w: f64, h: f64, radii: [f64; 4]) -> Vec<PathCommand> {
    let max_r = (w.min(h) / 2.0).max(0.0);
    let r = radii.map(|v| v.clamp(0.0, max_r));
    let tl = r.first().copied().unwrap_or(0.0);
    let tr = r.get(1).copied().unwrap_or(0.0);
    let br = r.get(2).copied().unwrap_or(0.0);
    let bl = r.get(3).copied().unwrap_or(0.0);
    let mut out = Vec::with_capacity(10);
    out.push(PathCommand::MoveTo([x + tl, y]));
    out.push(PathCommand::LineTo([x + w - tr, y]));
    if tr > 0.0 {
        out.push(PathCommand::CubicTo(
            [x + w - tr + tr * KAPPA, y],
            [x + w, y + tr - tr * KAPPA],
            [x + w, y + tr],
        ));
    }
    out.push(PathCommand::LineTo([x + w, y + h - br]));
    if br > 0.0 {
        out.push(PathCommand::CubicTo(
            [x + w, y + h - br + br * KAPPA],
            [x + w - br + br * KAPPA, y + h],
            [x + w - br, y + h],
        ));
    }
    out.push(PathCommand::LineTo([x + bl, y + h]));
    if bl > 0.0 {
        out.push(PathCommand::CubicTo(
            [x + bl - bl * KAPPA, y + h],
            [x, y + h - bl + bl * KAPPA],
            [x, y + h - bl],
        ));
    }
    out.push(PathCommand::LineTo([x, y + tl]));
    if tl > 0.0 {
        out.push(PathCommand::CubicTo(
            [x, y + tl - tl * KAPPA],
            [x + tl - tl * KAPPA, y],
            [x + tl, y],
        ));
    }
    out.push(PathCommand::Close);
    out
}

/// Build an ellipse path in box-local pixels.
#[must_use]
pub fn ellipse(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<PathCommand> {
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    vec![
        PathCommand::MoveTo([cx, cy - ry]),
        PathCommand::CubicTo([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy]),
        PathCommand::CubicTo([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry]),
        PathCommand::CubicTo([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy]),
        PathCommand::CubicTo([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry]),
        PathCommand::Close,
    ]
}

#[derive(Debug, Clone, Copy)]
enum Token {
    Command(char),
    Number(f64),
}

fn tokenize(data: &str) -> Option<Vec<Token>> {
    let bytes = data.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while let Some(&byte) = bytes.get(index) {
        let ch = char::from(byte);
        if ch.is_ascii_whitespace() || ch == ',' {
            index += 1;
            continue;
        }
        if ch.is_ascii_alphabetic() {
            tokens.push(Token::Command(ch));
            index += 1;
            continue;
        }
        let start = index;
        if matches!(ch, '+' | '-') {
            index += 1;
        }
        let mut digits = false;
        while let Some(&b) = bytes.get(index) {
            if char::from(b).is_ascii_digit() {
                digits = true;
                index += 1;
            } else {
                break;
            }
        }
        if bytes.get(index) == Some(&b'.') {
            index += 1;
            while let Some(&b) = bytes.get(index) {
                if char::from(b).is_ascii_digit() {
                    digits = true;
                    index += 1;
                } else {
                    break;
                }
            }
        }
        if !digits {
            return None;
        }
        if matches!(bytes.get(index), Some(b'e' | b'E')) {
            let mut probe = index + 1;
            if matches!(bytes.get(probe), Some(b'+' | b'-')) {
                probe += 1;
            }
            let mut exp_digits = false;
            while let Some(&b) = bytes.get(probe) {
                if char::from(b).is_ascii_digit() {
                    exp_digits = true;
                    probe += 1;
                } else {
                    break;
                }
            }
            if !exp_digits {
                return None;
            }
            index = probe;
        }
        let slice = data.get(start..index)?;
        let number = slice.parse::<f64>().ok()?;
        if !number.is_finite() {
            return None;
        }
        tokens.push(Token::Number(number));
    }
    Some(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    current: [f64; 2],
    start: [f64; 2],
    previous_control: Option<[f64; 2]>,
    previous_cmd: Option<char>,
    out: Vec<PathCommand>,
}

impl Parser {
    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.index).copied();
        if token.is_some() {
            self.index += 1;
        }
        token
    }

    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.index).copied()
    }

    fn number(&mut self) -> Option<f64> {
        match self.next()? {
            Token::Number(v) => Some(v),
            Token::Command(_) => None,
        }
    }

    fn pair(&mut self) -> Option<[f64; 2]> {
        let x = self.number()?;
        let y = self.number()?;
        Some([x, y])
    }

    fn parse(mut self) -> Option<Vec<PathCommand>> {
        let mut command: Option<char> = None;
        while let Some(token) = self.peek() {
            match token {
                Token::Command(c) => {
                    self.index += 1;
                    command = Some(c);
                    if matches!(c, 'Z' | 'z') {
                        self.out.push(PathCommand::Close);
                        self.current = self.start;
                        self.previous_control = None;
                        self.previous_cmd = Some('Z');
                        command = None;
                        continue;
                    }
                }
                Token::Number(_) => {
                    let _ = command?;
                }
            }
            let cmd = command?;
            match cmd {
                'M' | 'm' => {
                    let mut first = true;
                    while matches!(self.peek(), Some(Token::Number(_))) {
                        let mut p = self.pair()?;
                        if cmd == 'm' {
                            p = [self.current[0] + p[0], self.current[1] + p[1]];
                        }
                        if first {
                            self.out.push(PathCommand::MoveTo(p));
                            self.start = p;
                            first = false;
                        } else {
                            self.out.push(PathCommand::LineTo(p));
                        }
                        self.current = p;
                    }
                    if first {
                        return None;
                    }
                    self.previous_control = None;
                }
                'L' | 'l' | 'H' | 'h' | 'V' | 'v' => {
                    let mut any = false;
                    while matches!(self.peek(), Some(Token::Number(_))) {
                        any = true;
                        let target = match cmd {
                            'L' | 'l' => {
                                let p = self.pair()?;
                                if cmd == 'l' {
                                    [self.current[0] + p[0], self.current[1] + p[1]]
                                } else {
                                    p
                                }
                            }
                            'H' | 'h' => {
                                let v = self.number()?;
                                if cmd == 'h' {
                                    [self.current[0] + v, self.current[1]]
                                } else {
                                    [v, self.current[1]]
                                }
                            }
                            _ => {
                                let v = self.number()?;
                                if cmd == 'v' {
                                    [self.current[0], self.current[1] + v]
                                } else {
                                    [self.current[0], v]
                                }
                            }
                        };
                        self.out.push(PathCommand::LineTo(target));
                        self.current = target;
                    }
                    if !any {
                        return None;
                    }
                    self.previous_control = None;
                }
                'C' | 'c' => loop {
                    if !matches!(self.peek(), Some(Token::Number(_))) {
                        break;
                    }
                    let mut c1 = [self.number()?, self.number()?];
                    let mut c2 = [self.number()?, self.number()?];
                    let mut p = [self.number()?, self.number()?];
                    if cmd == 'c' {
                        for point in [&mut c1, &mut c2, &mut p] {
                            point[0] += self.current[0];
                            point[1] += self.current[1];
                        }
                    }
                    self.out.push(PathCommand::CubicTo(c1, c2, p));
                    self.previous_control = Some(c2);
                    self.current = p;
                },
                'S' | 's' => loop {
                    if !matches!(self.peek(), Some(Token::Number(_))) {
                        break;
                    }
                    let c1 = match (self.previous_cmd, self.previous_control) {
                        (Some('C' | 'c' | 'S' | 's'), Some(prev)) => [
                            2.0 * self.current[0] - prev[0],
                            2.0 * self.current[1] - prev[1],
                        ],
                        _ => self.current,
                    };
                    let mut c2 = [self.number()?, self.number()?];
                    let mut p = [self.number()?, self.number()?];
                    if cmd == 's' {
                        c2[0] += self.current[0];
                        c2[1] += self.current[1];
                        p[0] += self.current[0];
                        p[1] += self.current[1];
                    }
                    self.out.push(PathCommand::CubicTo(c1, c2, p));
                    self.previous_control = Some(c2);
                    self.current = p;
                },
                'Q' | 'q' => loop {
                    if !matches!(self.peek(), Some(Token::Number(_))) {
                        break;
                    }
                    let mut c = [self.number()?, self.number()?];
                    let mut p = [self.number()?, self.number()?];
                    if cmd == 'q' {
                        c[0] += self.current[0];
                        c[1] += self.current[1];
                        p[0] += self.current[0];
                        p[1] += self.current[1];
                    }
                    self.out.push(PathCommand::QuadTo(c, p));
                    self.previous_control = Some(c);
                    self.current = p;
                },
                'T' | 't' => loop {
                    if !matches!(self.peek(), Some(Token::Number(_))) {
                        break;
                    }
                    let c = match (self.previous_cmd, self.previous_control) {
                        (Some('Q' | 'q' | 'T' | 't'), Some(prev)) => [
                            2.0 * self.current[0] - prev[0],
                            2.0 * self.current[1] - prev[1],
                        ],
                        _ => self.current,
                    };
                    let mut p = [self.number()?, self.number()?];
                    if cmd == 't' {
                        p[0] += self.current[0];
                        p[1] += self.current[1];
                    }
                    self.out.push(PathCommand::QuadTo(c, p));
                    self.previous_control = Some(c);
                    self.current = p;
                },
                'A' | 'a' => loop {
                    if !matches!(self.peek(), Some(Token::Number(_))) {
                        break;
                    }
                    let rx = self.number()?.abs();
                    let ry = self.number()?.abs();
                    let rotation = self.number()?;
                    let large = self.number()? != 0.0;
                    let sweep = self.number()? != 0.0;
                    let mut p = [self.number()?, self.number()?];
                    if cmd == 'a' {
                        p[0] += self.current[0];
                        p[1] += self.current[1];
                    }
                    append_arc(
                        &mut self.out,
                        self.current,
                        p,
                        rx,
                        ry,
                        rotation,
                        large,
                        sweep,
                    );
                    self.current = p;
                },
                _ => return None,
            }
            self.previous_cmd = Some(cmd);
            if matches!(cmd, 'M' | 'm') {
                command = Some(if cmd == 'M' { 'L' } else { 'l' });
            }
        }
        Some(self.out)
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "SVG arc endpoint parameterization has eight fields"
)]
fn append_arc(
    out: &mut Vec<PathCommand>,
    from: [f64; 2],
    to: [f64; 2],
    mut rx: f64,
    mut ry: f64,
    rotation_deg: f64,
    large_arc: bool,
    sweep: bool,
) {
    if (from[0] - to[0]).abs() < 1e-12 && (from[1] - to[1]).abs() < 1e-12 {
        return;
    }
    rx = rx.abs();
    ry = ry.abs();
    if rx <= 1e-12 || ry <= 1e-12 {
        out.push(PathCommand::LineTo(to));
        return;
    }
    let phi = rotation_deg * std::f64::consts::PI / 180.0;
    let (sin_phi, cos_phi) = (sin(phi), cos(phi));
    let dx = (from[0] - to[0]) / 2.0;
    let dy = (from[1] - to[1]) / 2.0;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let num = (rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p).max(0.0);
    let den = rx2 * y1p * y1p + ry2 * x1p * x1p;
    let mut factor = if den > 0.0 { (num / den).sqrt() } else { 0.0 };
    if large_arc == sweep {
        factor = -factor;
    }
    let cxp = factor * rx * y1p / ry;
    let cyp = factor * -ry * x1p / rx;
    let cx = cos_phi * cxp - sin_phi * cyp + (from[0] + to[0]) / 2.0;
    let cy = sin_phi * cxp + cos_phi * cyp + (from[1] + to[1]) / 2.0;
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = atan2(uy, ux);
    let mut delta = atan2(ux * vy - uy * vx, ux * vx + uy * vy);
    if !sweep && delta > 0.0 {
        delta -= 2.0 * std::f64::consts::PI;
    } else if sweep && delta < 0.0 {
        delta += 2.0 * std::f64::consts::PI;
    }
    let segments = (delta.abs() / (std::f64::consts::PI / 2.0)).ceil().max(1.0) as usize;
    let step = delta / segments as f64;
    let mut t1 = theta1;
    for _ in 0..segments {
        let t2 = t1 + step;
        let alpha = (4.0 / 3.0) * tan((t2 - t1) / 4.0);
        let map = |x: f64, y: f64| {
            [
                cx + rx * (cos_phi * x - sin_phi * y),
                cy + ry * (sin_phi * x + cos_phi * y),
            ]
        };
        let p1 = map(cos(t1) - alpha * sin(t1), sin(t1) + alpha * cos(t1));
        let p2 = map(cos(t2) + alpha * sin(t2), sin(t2) - alpha * cos(t2));
        let p3 = map(cos(t2), sin(t2));
        out.push(PathCommand::CubicTo(p1, p2, p3));
        t1 = t2;
    }
}

/// Parse SVG path data; returns an empty path when the data is malformed.
#[must_use]
pub fn parse_svg_path(data: &str) -> Vec<PathCommand> {
    let Some(tokens) = tokenize(data) else {
        return Vec::new();
    };
    let parser = Parser {
        tokens,
        index: 0,
        current: [0.0, 0.0],
        start: [0.0, 0.0],
        previous_control: None,
        previous_cmd: None,
        out: Vec::new(),
    };
    parser.parse().unwrap_or_default()
}

/// Convert path commands to a `tiny-skia` path in the same coordinate space.
#[must_use]
pub fn to_skia(commands: &[PathCommand]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for command in commands {
        match command {
            PathCommand::MoveTo(p) => {
                builder.move_to(p[0] as f32, p[1] as f32);
            }
            PathCommand::LineTo(p) => {
                builder.line_to(p[0] as f32, p[1] as f32);
            }
            PathCommand::QuadTo(c, p) => {
                builder.quad_to(c[0] as f32, c[1] as f32, p[0] as f32, p[1] as f32);
            }
            PathCommand::CubicTo(c1, c2, p) => {
                builder.cubic_to(
                    c1[0] as f32,
                    c1[1] as f32,
                    c2[0] as f32,
                    c2[1] as f32,
                    p[0] as f32,
                    p[1] as f32,
                );
            }
            PathCommand::Close => builder.close(),
        }
    }
    builder.finish()
}

/// Flatten path commands to line segments with a tolerance in the same units as coordinates.
#[must_use]
pub fn flatten(commands: &[PathCommand], tolerance: f64) -> Vec<Vec<[f64; 2]>> {
    let mut contours: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut current = [0.0_f64; 2];
    let mut start = [0.0_f64; 2];
    let mut contour: Vec<[f64; 2]> = Vec::new();
    let flush = |contour: &mut Vec<[f64; 2]>, contours: &mut Vec<Vec<[f64; 2]>>| {
        if contour.len() >= 2 {
            contours.push(std::mem::take(contour));
        } else {
            contour.clear();
        }
    };
    for command in commands {
        match command {
            PathCommand::MoveTo(p) => {
                flush(&mut contour, &mut contours);
                current = *p;
                start = *p;
                contour.push(*p);
            }
            PathCommand::LineTo(p) => {
                current = *p;
                contour.push(*p);
            }
            PathCommand::QuadTo(c, p) => {
                let steps = curve_steps_quad(current, *c, *p, tolerance);
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    let pt = quad_point(current, *c, *p, t);
                    contour.push(pt);
                }
                current = *p;
            }
            PathCommand::CubicTo(c1, c2, p) => {
                let steps = curve_steps_cubic(current, *c1, *c2, *p, tolerance);
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    contour.push(cubic_point(current, *c1, *c2, *p, t));
                }
                current = *p;
            }
            PathCommand::Close => {
                contour.push(start);
                current = start;
                flush(&mut contour, &mut contours);
            }
        }
    }
    flush(&mut contour, &mut contours);
    contours
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    (dx * dx + dy * dy).sqrt()
}

fn curve_steps_cubic(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], tol: f64) -> usize {
    let len = dist(a, b) + dist(b, c) + dist(c, d);
    ((len / tol.max(1e-6)).sqrt().ceil() as usize).clamp(4, 512)
}

fn curve_steps_quad(a: [f64; 2], b: [f64; 2], c: [f64; 2], tol: f64) -> usize {
    let len = dist(a, b) + dist(b, c);
    ((len / tol.max(1e-6)).sqrt().ceil() as usize).clamp(2, 256)
}

fn quad_point(a: [f64; 2], b: [f64; 2], c: [f64; 2], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    [
        u * u * a[0] + 2.0 * u * t * b[0] + t * t * c[0],
        u * u * a[1] + 2.0 * u * t * b[1] + t * t * c[1],
    ]
}

fn cubic_point(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    let u2 = u * u;
    let t2 = t * t;
    [
        u2 * u * a[0] + 3.0 * u2 * t * b[0] + 3.0 * u * t2 * c[0] + t2 * t * d[0],
        u2 * u * a[1] + 3.0 * u2 * t * b[1] + 3.0 * u * t2 * c[1] + t2 * t * d[1],
    ]
}
