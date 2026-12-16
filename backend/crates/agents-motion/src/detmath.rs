//! Deterministic IEEE-754 math used by frame evaluation.
//!
//! Every function is built only from `+`, `-`, `*`, `/` and `f64::sqrt`, so native and
//! WebAssembly builds produce bit-identical results. Polynomials use Dekker double-double
//! arithmetic (no FMA) so results stay within one ulp of the correctly rounded value.

#![allow(
    clippy::excessive_precision,
    clippy::approx_constant,
    reason = "exact IEEE-754 split constants for portable math"
)]

const PI: f64 = std::f64::consts::PI;
const DEG_TO_RAD: f64 = PI / 180.0;
const SPLIT: f64 = 134_217_729.0; // 2^27 + 1

const PIO2_1: f64 = 1.57079632673412561417e+00;
const PIO2_2: f64 = 6.07710050650619224932e-11;
const PIO2_3: f64 = 2.02226624879595063154e-21;
const INVALID_TRIG: f64 = f64::NAN;

#[derive(Clone, Copy)]
struct Dd {
    hi: f64,
    lo: f64,
}

impl Dd {
    const fn from_f64(v: f64) -> Self {
        Self { hi: v, lo: 0.0 }
    }
}

fn quick_two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let e = b - (s - a);
    (s, e)
}

fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let v = s - a;
    let e = (a - (s - v)) + (b - v);
    (s, e)
}

fn two_prod(a: f64, b: f64) -> (f64, f64) {
    let p = a * b;
    let ca = SPLIT * a;
    let a_hi = ca - (ca - a);
    let a_lo = a - a_hi;
    let cb = SPLIT * b;
    let b_hi = cb - (cb - b);
    let b_lo = b - b_hi;
    let e = ((a_hi * b_hi - p) + a_hi * b_lo + a_lo * b_hi) + a_lo * b_lo;
    (p, e)
}

fn dd_add(a: Dd, b: Dd) -> Dd {
    let (s, e) = two_sum(a.hi, b.hi);
    let (t, f) = two_sum(a.lo, b.lo);
    let (s2, e2) = quick_two_sum(s, e + t);
    let (hi, lo) = quick_two_sum(s2, e2 + f);
    Dd { hi, lo }
}

fn dd_mul(a: Dd, b: Dd) -> Dd {
    let (p, e) = two_prod(a.hi, b.hi);
    let lo = e + a.hi * b.lo + a.lo * b.hi;
    let (hi, lo) = quick_two_sum(p, lo);
    Dd { hi, lo }
}

fn dd_to_f64(a: Dd) -> f64 {
    a.hi + a.lo
}

/// Deterministic square root wrapper.
#[must_use]
pub fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

/// Deterministic exponential function, within one ulp of the correctly rounded value.
#[must_use]
pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x > 709.782712893383973096 {
        return f64::INFINITY;
    }
    if x < -745.133219101941108420 {
        return 0.0;
    }
    const INV_LN2: f64 = 1.44269504088896340735992468100189214;
    const LN2_HI: f64 = 6.93147180369123816490e-01;
    const LN2_LO: f64 = 1.90821492927058770002e-10;
    let magic = 6_755_399_441_055_744.0_f64;
    let k = (x * INV_LN2 + magic) - magic;
    // r = x - k*ln2 in double-double, then clamp to [-ln2/2, ln2/2].
    let (p_hi, p_lo) = two_prod(k, LN2_HI);
    let (s1, e1) = two_sum(x, -p_hi);
    let (s2, e2) = two_sum(s1, -p_lo);
    let mut r_hi = s2;
    let mut r_lo = e1 + e2 - k * LN2_LO;
    let (hi, lo) = quick_two_sum(r_hi, r_lo);
    r_hi = hi;
    r_lo = lo;
    let bound = 0.34657359027997264;
    if r_hi > bound || (r_hi == bound && r_lo > 0.0) {
        let adjusted_k = k + 1.0;
        let (q_hi, q_lo) = two_prod(adjusted_k, LN2_HI);
        let (a1, a_e1) = two_sum(x, -q_hi);
        let (a2, a_e2) = two_sum(a1, -q_lo);
        let (h, l) = quick_two_sum(a2, a_e1 + a_e2 - adjusted_k * LN2_LO);
        return exp_finish(adjusted_k, Dd { hi: h, lo: l });
    }
    if r_hi < -bound || (r_hi == -bound && r_lo < 0.0) {
        let adjusted_k = k - 1.0;
        let (q_hi, q_lo) = two_prod(adjusted_k, LN2_HI);
        let (a1, a_e1) = two_sum(x, -q_hi);
        let (a2, a_e2) = two_sum(a1, -q_lo);
        let (h, l) = quick_two_sum(a2, a_e1 + a_e2 - adjusted_k * LN2_LO);
        return exp_finish(adjusted_k, Dd { hi: h, lo: l });
    }
    exp_finish(k, Dd { hi: r_hi, lo: r_lo })
}

fn exp_finish(k: f64, r: Dd) -> f64 {
    let terms = [
        1.0 / 87_178_291_200.0,
        1.0 / 6_227_020_800.0,
        1.0 / 479_001_600.0,
        1.0 / 39_916_800.0,
        1.0 / 3_628_800.0,
        1.0 / 362_880.0,
        1.0 / 40_320.0,
        1.0 / 5_040.0,
        1.0 / 720.0,
        1.0 / 120.0,
        1.0 / 24.0,
        1.0 / 6.0,
        1.0 / 2.0,
        1.0,
    ];
    let mut acc = Dd::from_f64(terms.first().copied().unwrap_or(1.0));
    for c in terms.iter().skip(1) {
        acc = dd_mul(acc, r);
        acc = dd_add(acc, Dd::from_f64(*c));
    }
    let one_plus = dd_add(Dd::from_f64(1.0), dd_mul(acc, r));
    let value = dd_to_f64(one_plus);
    let ki = k as i64;
    if ki > 1023 {
        return f64::INFINITY;
    }
    if ki >= -1022 {
        value * f64::from_bits(((ki + 1023) as u64) << 52)
    } else if ki >= -1074 {
        let shift = ki + 1022;
        let base = value * f64::from_bits(1_u64 << 52);
        if shift >= -52 {
            base * f64::from_bits(((shift + 1023) as u64) << 52)
        } else {
            0.0
        }
    } else {
        0.0
    }
}

fn sin_poly(r: Dd) -> f64 {
    let r2 = dd_mul(r, r);
    let terms = [
        -1.0 / 355_687_428_096_000.0,
        1.0 / 1_307_674_368_000.0,
        -1.0 / 6_227_020_800.0,
        1.0 / 39_916_800.0,
        -1.0 / 362_880.0,
        1.0 / 5_040.0,
        -1.0 / 120.0,
        1.0 / 6.0,
    ];
    let mut acc = Dd::from_f64(terms.first().copied().unwrap_or(0.0));
    for c in terms.iter().skip(1) {
        acc = dd_mul(acc, r2);
        acc = dd_add(acc, Dd::from_f64(*c));
    }
    let prod = dd_mul(r2, acc);
    let neg = Dd {
        hi: -prod.hi,
        lo: -prod.lo,
    };
    let one_minus = dd_add(Dd::from_f64(1.0), neg);
    dd_to_f64(dd_mul(r, one_minus))
}

fn cos_poly(r: Dd) -> f64 {
    let r2 = dd_mul(r, r);
    let terms = [
        -1.0 / 87_178_291_200.0,
        1.0 / 479_001_600.0,
        -1.0 / 3_628_800.0,
        1.0 / 40_320.0,
        -1.0 / 720.0,
        1.0 / 24.0,
        -1.0 / 2.0,
    ];
    let mut acc = Dd::from_f64(1.0 / 20_922_789_888_000.0);
    for c in terms {
        acc = dd_mul(acc, r2);
        acc = dd_add(acc, Dd::from_f64(c));
    }
    dd_to_f64(dd_add(Dd::from_f64(1.0), dd_mul(r2, acc)))
}

fn sin_cos_rad(x: f64) -> (f64, f64) {
    if !x.is_finite() {
        return (INVALID_TRIG, INVALID_TRIG);
    }
    let sign = if x.is_sign_negative() { -1.0 } else { 1.0 };
    let abs = x.abs();
    let n = (abs * (2.0 / PI) + 0.5).floor();
    let r = ((abs - n * PIO2_1) - n * PIO2_2) - n * PIO2_3;
    let rd = Dd::from_f64(r);
    let s = sin_poly(rd);
    let c = cos_poly(rd);
    let q = (n as i64).rem_euclid(4);
    let (sr, cr) = match q {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    };
    (sign * sr, cr)
}

/// Deterministic sine of a radian angle.
#[must_use]
pub fn sin(x: f64) -> f64 {
    sin_cos_rad(x).0
}

/// Deterministic cosine of a radian angle.
#[must_use]
pub fn cos(x: f64) -> f64 {
    sin_cos_rad(x).1
}

fn reduce_degrees(deg: f64) -> Option<(i64, f64)> {
    if !deg.is_finite() {
        return None;
    }
    let mut m = deg % 360.0;
    if m < 0.0 {
        m += 360.0;
    }
    if m == 0.0 {
        return Some((0, 0.0));
    }
    if m == 90.0 {
        return Some((1, 0.0));
    }
    if m == 180.0 {
        return Some((2, 0.0));
    }
    if m == 270.0 {
        return Some((3, 0.0));
    }
    let q_raw = ((m + 45.0) / 90.0).floor() as i64;
    let q = q_raw.rem_euclid(4);
    let r_deg = m - (q_raw as f64) * 90.0;
    Some((q, r_deg))
}

/// Exact-reduction sine of an angle in degrees.
#[must_use]
pub fn sin_deg(deg: f64) -> f64 {
    let Some((q, r_deg)) = reduce_degrees(deg) else {
        return INVALID_TRIG;
    };
    if r_deg == 0.0 {
        return match q {
            0 => 0.0,
            1 => 1.0,
            2 => 0.0,
            _ => -1.0,
        };
    }
    let r = Dd::from_f64(r_deg * DEG_TO_RAD);
    match q {
        0 => sin_poly(r),
        1 => cos_poly(r),
        2 => -sin_poly(r),
        _ => -cos_poly(r),
    }
}

/// Exact-reduction cosine of an angle in degrees.
#[must_use]
pub fn cos_deg(deg: f64) -> f64 {
    let Some((q, r_deg)) = reduce_degrees(deg) else {
        return INVALID_TRIG;
    };
    if r_deg == 0.0 {
        return match q {
            0 => 1.0,
            1 => 0.0,
            2 => -1.0,
            _ => 0.0,
        };
    }
    let r = Dd::from_f64(r_deg * DEG_TO_RAD);
    match q {
        0 => cos_poly(r),
        1 => -sin_poly(r),
        2 => -cos_poly(r),
        _ => sin_poly(r),
    }
}

/// Deterministic tangent of a radian angle.
#[must_use]
pub fn tan(x: f64) -> f64 {
    sin(x) / cos(x)
}

/// Deterministic arctangent in radians.
#[must_use]
pub fn atan(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return if x.is_sign_negative() {
            -PI / 2.0
        } else {
            PI / 2.0
        };
    }
    let sign = if x.is_sign_negative() { -1.0 } else { 1.0 };
    let mut y = x.abs();
    let mut offset = 0.0_f64;
    if y > 1.0 {
        offset = PI / 2.0;
        y = 1.0 / y;
        let result = offset - atan_small(y);
        return sign * result;
    }
    if y > 0.414_213_562_373_095_03 {
        let numerator = y - 1.0;
        let denominator = y + 1.0;
        y = (numerator / denominator).abs();
        offset += PI / 4.0;
        let inner = atan_small(y);
        let result = if numerator < 0.0 {
            offset - inner
        } else {
            offset + inner
        };
        return sign * result;
    }
    sign * atan_small(y)
}

fn atan_small(y: f64) -> f64 {
    let y2 = y * y;
    let mut term = y;
    let mut sum = y;
    let mut n = 1_i32;
    while n < 31 {
        term *= -y2;
        let denominator = (2 * n + 1) as f64;
        let add = term / denominator;
        sum += add;
        if add.abs() < 1e-19 {
            break;
        }
        n += 1;
    }
    sum
}

/// Deterministic four-quadrant arctangent.
#[must_use]
pub fn atan2(y: f64, x: f64) -> f64 {
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 && y >= 0.0 {
        atan(y / x) + PI
    } else if x < 0.0 {
        atan(y / x) - PI
    } else if y > 0.0 {
        PI / 2.0
    } else if y < 0.0 {
        -PI / 2.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_quadrants() {
        assert_eq!(sin_deg(0.0), 0.0);
        assert_eq!(sin_deg(90.0), 1.0);
        assert_eq!(sin_deg(180.0), 0.0);
        assert_eq!(sin_deg(270.0), -1.0);
        assert_eq!(sin_deg(-90.0), -1.0);
        assert_eq!(cos_deg(0.0), 1.0);
        assert_eq!(cos_deg(90.0), 0.0);
        assert_eq!(cos_deg(180.0), -1.0);
        assert_eq!(cos_deg(270.0), 0.0);
    }

    #[test]
    fn basic_values() {
        assert!((exp(0.0) - 1.0).abs() < 1e-15);
        assert!((exp(1.0) - std::f64::consts::E).abs() < 1e-15);
        assert!((sin(0.5) - 0.5_f64.sin()).abs() < 2e-16);
        assert!((cos(0.5) - 0.5_f64.cos()).abs() < 2e-16);
        assert!((sin_deg(30.0) - 0.5).abs() < 1e-16);
        assert!((cos_deg(60.0) - 0.5).abs() < 1e-16);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;
    use sha2::Digest;
    use std::path::Path;

    fn within_one_ulp(actual: f64, expected: f64) -> bool {
        if actual == expected {
            return true;
        }
        if !actual.is_finite() || !expected.is_finite() {
            return actual.to_bits() == expected.to_bits();
        }
        let a = ordered(actual);
        let b = ordered(expected);
        a.abs_diff(b) <= 1
    }

    fn ordered(v: f64) -> i64 {
        let bits = v.to_bits() as i64;
        if bits < 0 { i64::MIN - bits } else { bits }
    }

    #[test]
    fn reference_table_is_within_one_ulp() {
        let raw = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/detmath-reference.tsv"),
        )
        .unwrap_or_default();
        let mut count = 0usize;
        let mut outputs: Vec<u8> = Vec::with_capacity(80_000);
        for line in raw.lines() {
            let mut parts = line.split('\t');
            let kind = parts.next().unwrap_or_default();
            let x: f64 = parts.next().unwrap_or_default().parse().unwrap_or(f64::NAN);
            let expected: f64 = parts.next().unwrap_or_default().parse().unwrap_or(f64::NAN);
            let actual = match kind {
                "sin" => sin(x),
                "cos" => cos(x),
                "exp" => exp(x),
                "sin_deg" => sin_deg(x),
                "cos_deg" => cos_deg(x),
                _ => f64::NAN,
            };
            assert!(
                within_one_ulp(actual, expected),
                "{kind}({x}) = {actual:?} expected {expected:?}"
            );
            outputs.extend_from_slice(&actual.to_bits().to_le_bytes());
            count += 1;
        }
        assert_eq!(count, 10_000);
        // The WebAssembly build must return these exact bits (E02); its test hashes the same way.
        let digest: String = sha2::Sha256::digest(&outputs)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let recorded = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/detmath-outputs.sha256"),
        )
        .unwrap_or_default();
        assert_eq!(digest, recorded.trim(), "native detmath outputs changed");
    }
}
