//! Frame checks used by the render child's encode and verification pass (§7.9).

/// Quarter-resolution luma copy kept for the T4 comparison of decoded frames.
pub(super) fn quarter_luma(frame: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let qw = (w / 4).max(1);
    let qh = (h / 4).max(1);
    let mut out = vec![0_u8; qw * qh];
    for qy in 0..qh {
        for qx in 0..qw {
            let mut sum = 0.0_f64;
            let mut count = 0_u32;
            let x_start = qx * 4;
            let y_start = qy * 4;
            let x_end = (x_start + 4).min(w);
            let y_end = (y_start + 4).min(h);
            for y in y_start..y_end {
                for x in x_start..x_end {
                    let index = (y * w + x) * 4;
                    if let Some(pixel) = frame.get(index..index + 4) {
                        let r = f64::from(pixel.first().copied().unwrap_or(0));
                        let g = f64::from(pixel.get(1).copied().unwrap_or(0));
                        let b = f64::from(pixel.get(2).copied().unwrap_or(0));
                        sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
                        count += 1;
                    }
                }
            }
            let value = if count > 0 {
                ((sum / f64::from(count)) + 0.5).floor().clamp(0.0, 255.0) as u8
            } else {
                0
            };
            if let Some(slot) = out.get_mut(qy * qw + qx) {
                *slot = value;
            }
        }
    }
    out
}

pub(super) fn is_flat(frame: &[u8]) -> bool {
    let (pixels, _) = frame.as_chunks::<4>();
    let Some(first) = pixels.first() else {
        return true;
    };
    pixels.iter().all(|pixel| pixel == first)
}

pub(super) fn luma_variance(luma: &[u8]) -> f64 {
    if luma.is_empty() {
        return 0.0;
    }
    let count = luma.len() as f64;
    let mean: f64 = luma.iter().map(|v| f64::from(*v)).sum::<f64>() / count;
    luma.iter()
        .map(|v| {
            let d = f64::from(*v) - mean;
            d * d
        })
        .sum::<f64>()
        / count
}

pub(super) fn luma_mse(a: &[u8], b: &[u8]) -> Option<f64> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let sum: f64 = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| {
            let d = f64::from(*x) - f64::from(*y);
            d * d
        })
        .sum();
    Some(sum / a.len() as f64)
}

fn log10_approx(x: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 {
        return 8.0;
    }
    let bits = x.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mantissa = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    let y = (mantissa - 1.0) / (mantissa + 1.0);
    let y2 = y * y;
    let mut term = y;
    let mut sum = 0.0_f64;
    for n in 0..20 {
        sum += term / ((2 * n + 1) as f64);
        term *= y2;
    }
    let ln = 2.0 * sum + f64::from(exponent) * std::f64::consts::LN_2;
    ln / std::f64::consts::LN_10
}

pub(super) fn mse_to_psnr(mse: f64) -> f64 {
    if mse <= 0.0 {
        100.0
    } else {
        10.0 * log10_approx(65_025.0 / mse)
    }
}
