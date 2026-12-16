//! Easing functions of `docs/specs/prism-motion.md` §11.10.

use crate::detmath::{cos, exp, sin, sqrt};
use crate::schema::{Ease, EaseConfig};

/// Named schema-1 easing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedEase {
    Linear,
    Hold,
    OutCubic,
    InOutCubic,
}

impl NamedEase {
    /// Parse one of the four schema-1 easing names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "linear" => Some(Self::Linear),
            "hold" => Some(Self::Hold),
            "outCubic" => Some(Self::OutCubic),
            "inOutCubic" => Some(Self::InOutCubic),
            _ => None,
        }
    }

    /// Evaluate the named ease at normalized progress `t`.
    #[must_use]
    pub fn eval(self, t: f64) -> f64 {
        match self {
            Self::Linear => t,
            Self::Hold => 0.0,
            Self::OutCubic => {
                let u = 1.0 - t;
                1.0 - u * u * u
            }
            Self::InOutCubic => {
                if t < 0.5 {
                    let u = t;
                    4.0 * u * u * u
                } else {
                    let u = -2.0 * t + 2.0;
                    1.0 - (u * u * u) / 2.0
                }
            }
        }
    }
}

/// Evaluate a typed easing configuration at normalized progress `t`.
#[must_use]
pub fn eval_ease(ease: &Ease, t: f64, segment_frames: i64) -> f64 {
    match ease {
        Ease::Named(name) => NamedEase::parse(name).map_or(t, |named| named.eval(t)),
        Ease::Config(EaseConfig::CubicBezier([x1, y1, x2, y2])) => {
            cubic_bezier(*x1, *y1, *x2, *y2, t)
        }
        Ease::Config(EaseConfig::Spring {
            stiffness,
            damping,
            mass,
        }) => spring(*stiffness, *damping, *mass, segment_frames, t),
    }
}

/// Evaluate a cubic Bézier timing curve with 40 binary-search steps (§11.10).
#[must_use]
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    let curve_x = |s: f64| ((ax * s + bx) * s + cx) * s;
    let curve_y = |s: f64| ((ay * s + by) * s + cy) * s;
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    let mut step = 0;
    while step < 40 {
        let mid = (lo + hi) / 2.0;
        if curve_x(mid) < t {
            lo = mid;
        } else {
            hi = mid;
        }
        step += 1;
    }
    curve_y((lo + hi) / 2.0)
}

/// Evaluate a closed-form unit-step spring response `x(τ)`.
fn spring_response(stiffness: f64, damping: f64, mass: f64, tau: f64) -> f64 {
    let omega0 = sqrt(stiffness / mass);
    let zeta = damping / (2.0 * sqrt(stiffness * mass));
    if (zeta - 1.0).abs() <= 1e-6 {
        let e = exp(-omega0 * tau);
        return 1.0 - e * (1.0 + omega0 * tau);
    }
    if zeta < 1.0 {
        let omega_d = omega0 * sqrt(1.0 - zeta * zeta);
        let e = exp(-zeta * omega0 * tau);
        let c = cos(omega_d * tau);
        let s = sin(omega_d * tau);
        return 1.0 - e * (c + (zeta * omega0 / omega_d) * s);
    }
    let root = sqrt(zeta * zeta - 1.0);
    let r1 = -omega0 * (zeta - root);
    let r2 = -omega0 * (zeta + root);
    let e1 = exp(r1 * tau);
    let e2 = exp(r2 * tau);
    1.0 - (r2 * e1 - r1 * e2) / (r2 - r1)
}

/// Evaluate a spring segment of `segment_frames` frames at normalized `t`.
#[must_use]
pub fn spring(stiffness: f64, damping: f64, mass: f64, segment_frames: i64, t: f64) -> f64 {
    let duration = segment_frames as f64 / 30.0;
    let x_t = spring_response(stiffness, damping, mass, t * duration);
    let x_d = spring_response(stiffness, damping, mass, duration);
    x_t + t * (1.0 - x_d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::path::Path;

    #[test]
    fn fixture_ease_table_matches_within_1e_6() {
        let raw = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../tests/fixtures/motion-scenes-v2.json"),
        )
        .unwrap_or_default();
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let cases = doc
            .get("ease")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!cases.is_empty());
        let mut checked = 0;
        for case in &cases {
            let Some(ease_value) = case.get("ease") else {
                continue;
            };
            let Some(ease) = serde_json::from_value::<Ease>(ease_value.clone()).ok() else {
                continue;
            };
            let t = case.get("t").and_then(Value::as_f64).unwrap_or(0.0);
            let frames = case
                .get("segmentFrames")
                .and_then(Value::as_i64)
                .unwrap_or(30);
            let expected = case.get("expect").and_then(Value::as_f64).unwrap_or(0.0);
            let actual = eval_ease(&ease, t, frames);
            assert!(
                (actual - expected).abs() <= 1e-6,
                "ease {ease_value}: t={t} frames={frames} got {actual} expected {expected}"
            );
            checked += 1;
        }
        assert_eq!(checked, cases.len());
    }
}
