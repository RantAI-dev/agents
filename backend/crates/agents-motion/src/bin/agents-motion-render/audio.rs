//! Audio bed alignment for render verification (§7.9).
//!
//! Rule: correlate over an informative reference window (starting at the first non-silent reference
//! sample, up to 48,000 samples). If the reference contains no informative window, or the
//! correlation is all-zero, alignment is ambiguous; the caller accepts lag 0 only after confirming
//! the encoded and reference stream timestamps agree. A non-silent reference that produces no
//! positive correlation is a verification failure rather than a guessed lag.

pub(super) const SAMPLE_RATE: u32 = 48_000;
pub(super) const SAMPLES_PER_FRAME: i64 = 1_600;
pub(super) const MAX_LAG: i64 = 2_400;
pub(super) const TOLERANCE_SAMPLES: u64 = 1_600;
pub(super) const WINDOW_SAMPLES: usize = 48_000;
/// Peaks closer than this are one peak (a correlation peak spans several samples).
pub(super) const RIVAL_MIN_DISTANCE: i64 = 16;

/// True when a correlation lag lies within the one-frame (1,600 sample) tolerance.
pub(super) fn lag_within_one_frame(lag: i64) -> bool {
    lag.abs() <= SAMPLES_PER_FRAME
}

/// Cross-correlation outcome for one decoded audio pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AudioLag {
    /// A positive correlation peak within the searched range.
    Clear(i64),
    /// The reference was silent/all-zero; lag 0 is acceptable only if timestamps agree.
    Ambiguous,
}

/// Decode interleaved s16le stereo bytes into a mono track (all samples, not just the first second).
pub(super) fn mono_samples(bytes: &[u8]) -> Vec<i32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| {
            let left = i16::from_le_bytes([
                chunk.first().copied().unwrap_or(0),
                chunk.get(1).copied().unwrap_or(0),
            ]);
            let right = i16::from_le_bytes([
                chunk.get(2).copied().unwrap_or(0),
                chunk.get(3).copied().unwrap_or(0),
            ]);
            (i32::from(left) + i32::from(right)) / 2
        })
        .collect()
}

/// First sample index with non-silent reference energy.
pub(super) fn informative_window_start(reference: &[i32]) -> Option<usize> {
    reference.iter().position(|sample| *sample != 0)
}

/// Find the alignment lag for a reference bed against decoded MP4 audio.
///
/// A silent or periodic reference is ambiguous rather than "first maximum wins"; a non-silent reference whose
/// best correlation is not positive fails verification.
pub(super) fn best_audio_lag(reference: &[i32], decoded: &[i32]) -> Result<AudioLag, &'static str> {
    let Some(start) = informative_window_start(reference) else {
        return Ok(AudioLag::Ambiguous);
    };
    let end = start.saturating_add(WINDOW_SAMPLES).min(reference.len());
    if end <= start {
        return Ok(AudioLag::Ambiguous);
    }
    let window_len = end.saturating_sub(start);
    // Short beds keep every sample: decimating a sub-period window biases adjacent lags.
    let step = if window_len < 8_192 { 1 } else { 4 };
    let mut best_lag = 0_i64;
    let mut best_score = i128::MIN;
    let mut scores = Vec::with_capacity(4_801);
    for lag in -MAX_LAG..=MAX_LAG {
        let mut score = 0_i128;
        let mut index = start;
        while index < end {
            if let Some(reference_sample) = reference.get(index) {
                let target = index as i64 + lag;
                if target >= 0
                    && let Some(decoded_sample) = decoded.get(target as usize)
                {
                    score += i128::from(*reference_sample) * i128::from(*decoded_sample);
                }
            }
            index = index.saturating_add(step);
        }
        scores.push((lag, score));
        if score > best_score {
            best_score = score;
            best_lag = lag;
        }
    }
    if best_score <= 0 {
        return Err("verify_failed");
    }
    // A periodic bed (a steady tone) peaks once per period with near-equal scores, so its offset
    // can't be read from the samples: treat a rival peak away from the best one as ambiguous.
    if scores.iter().any(|(lag, score)| {
        (lag - best_lag).abs() > RIVAL_MIN_DISTANCE
            && score.saturating_mul(100) >= best_score.saturating_mul(99)
    }) {
        return Ok(AudioLag::Ambiguous);
    }
    Ok(AudioLag::Clear(best_lag))
}

/// Verify decoded sample extent and compute the alignment lag in samples.
pub(super) fn verify_audio_samples(
    decoded_bytes: &[u8],
    reference_bytes: &[u8],
    frames: u32,
) -> Result<(AudioLag, u64), &'static str> {
    if !decoded_bytes.len().is_multiple_of(4) {
        return Err("verify_failed");
    }
    let samples = (decoded_bytes.len() / 4) as u64;
    let expected_samples = u64::from(frames).saturating_mul(1_600);
    if samples.abs_diff(expected_samples) > TOLERANCE_SAMPLES {
        return Err("verify_failed");
    }
    let reference = mono_samples(reference_bytes);
    let decoded = mono_samples(decoded_bytes);
    let lag = best_audio_lag(&reference, &decoded)?;
    Ok((lag, samples))
}

/// Timestamps agree when both streams report the same start within half a sample, or both omit it.
pub(super) fn timestamps_agree(encoded: Option<f64>, reference: Option<f64>) -> bool {
    match (encoded, reference) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() <= 0.5 / f64::from(SAMPLE_RATE),
        _ => false,
    }
}

/// Alignment requires independently observed timestamps, not two omitted values.
pub(super) fn observed_timestamps_agree(encoded: Option<f64>, reference: Option<f64>) -> bool {
    match (encoded, reference) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => timestamps_agree(Some(a), Some(b)),
        _ => false,
    }
}

/// Parses an ffprobe timestamp field; `N/A` and empty mean absent, nonfinite values fail closed.
pub(super) fn parse_start(raw: &str) -> Result<Option<f64>, &'static str> {
    let value = raw.trim();
    if value.is_empty() || value == "N/A" {
        return Ok(None);
    }
    let parsed = value.parse::<f64>().map_err(|_| "verify_failed")?;
    if !parsed.is_finite() {
        return Err("verify_failed");
    }
    Ok(Some(parsed))
}

/// Chooses the first independently observed start time, with a known normalized PCM origin last.
pub(super) fn choose_observed_start(
    stream: Option<f64>,
    packet: Option<f64>,
    known_origin: Option<f64>,
) -> Option<f64> {
    stream
        .or(packet)
        .or(known_origin)
        .filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "unit tests assert fixed PCM fixtures and fail explicitly"
    )]
    use super::*;

    fn stereo(mono: &[i32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(mono.len() * 4);
        for sample in mono {
            let clamped = i16::try_from(*sample).unwrap_or(i16::MAX);
            out.extend_from_slice(&clamped.to_le_bytes());
            out.extend_from_slice(&clamped.to_le_bytes());
        }
        out
    }

    fn tone(start_sample: usize, length: usize, total: usize) -> Vec<i32> {
        let mut samples = vec![0_i32; total];
        let mut state = 0x1234_5678_u32;
        for (offset, slot) in samples
            .iter_mut()
            .enumerate()
            .skip(start_sample)
            .take(length)
        {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let centered = i32::from((state >> 16) as u16) - 32_768;
            *slot = centered * 8_000 / 32_768;
            let _ = offset;
        }
        samples
    }

    #[test]
    fn silent_intro_uses_an_informative_window_and_returns_zero() {
        let reference = tone(48_000, 24_000, 144_000);
        let decoded = reference.clone();
        let (lag, samples) = verify_audio_samples(&stereo(&decoded), &stereo(&reference), 90)
            .expect("silent intro aligns");
        assert_eq!(lag, AudioLag::Clear(0));
        assert_eq!(samples, 144_000);
    }

    #[test]
    fn very_short_bed_aligns_at_zero_over_available_samples() {
        let reference = tone(0, 100, 1_600);
        let decoded = reference.clone();
        let (lag, _) = verify_audio_samples(&stereo(&decoded), &stereo(&reference), 1)
            .expect("short bed aligns");
        assert_eq!(lag, AudioLag::Clear(0));
    }

    #[test]
    fn offset_beyond_one_frame_is_reported_for_rejection() {
        let reference = tone(4_800, 24_000, 96_000);
        let mut decoded = vec![0_i32; 96_000];
        let shift = 2_000_usize;
        for (index, sample) in reference.iter().copied().enumerate() {
            if let Some(slot) = decoded.get_mut(index + shift) {
                *slot = sample;
            }
        }
        let (lag, _) = verify_audio_samples(&stereo(&decoded), &stereo(&reference), 60)
            .expect("correlation found");
        match lag {
            AudioLag::Clear(value) => {
                assert!(value.abs() > 1_600, "offset {value} must exceed one frame");
            }
            AudioLag::Ambiguous => panic!("non-silent bed must not be ambiguous"),
        }
    }

    #[test]
    fn silent_reference_is_ambiguous_and_timestamps_must_agree() {
        let silent = vec![0_i32; 1_600];
        let (lag, _) = verify_audio_samples(&stereo(&silent), &stereo(&silent), 1)
            .expect("all-silent correlation is ambiguous");
        assert_eq!(lag, AudioLag::Ambiguous);
        assert!(timestamps_agree(Some(0.0), Some(0.0)));
        assert!(timestamps_agree(None, None));
        assert!(!timestamps_agree(Some(0.0), Some(0.01)));
        assert!(!timestamps_agree(Some(0.0), None));
    }

    #[test]
    fn lag_tolerance_is_one_frame() {
        assert!(lag_within_one_frame(0));
        assert!(lag_within_one_frame(1_600));
        assert!(lag_within_one_frame(-1_600));
        assert!(!lag_within_one_frame(1_601));
        assert!(!lag_within_one_frame(-1_601));
    }

    #[test]
    fn sample_count_mismatch_is_rejected() {
        let reference = tone(0, 1_600, 1_600);
        let short = stereo(&reference[..1_000]);
        assert_eq!(
            verify_audio_samples(&short, &stereo(&reference), 2).map(|_| ()),
            Err("verify_failed")
        );
    }

    #[test]
    fn periodic_bed_is_ambiguous_not_a_guessed_lag() {
        let block = tone(0, 218, 218);
        let reference: Vec<i32> = (0..96_000)
            .map(|index| block[index % block.len()])
            .collect();
        assert_eq!(
            best_audio_lag(&reference, &reference),
            Ok(AudioLag::Ambiguous)
        );
    }
    #[test]
    fn ambiguous_audio_requires_observed_alignment() {
        let silent = vec![0_i32; 1_600];
        let (lag, _) = verify_audio_samples(&stereo(&silent), &stereo(&silent), 1)
            .expect("silent bed stays ambiguous");
        assert_eq!(lag, AudioLag::Ambiguous);
        let block = tone(0, 218, 218);
        let periodic: Vec<i32> = (0..96_000)
            .map(|index| block[index % block.len()])
            .collect();
        assert_eq!(
            best_audio_lag(&periodic, &periodic),
            Ok(AudioLag::Ambiguous)
        );
        let shifted = tone(4_800, 24_000, 96_000);
        let mut decoded = vec![0_i32; 96_000];
        for (index, sample) in shifted.iter().copied().enumerate() {
            if let Some(slot) = decoded.get_mut(index + 2_000) {
                *slot = sample;
            }
        }
        assert!(matches!(
            best_audio_lag(&shifted, &decoded),
            Ok(AudioLag::Clear(value)) if value.abs() > 1_600
        ));
        assert!(observed_timestamps_agree(Some(0.0), Some(0.0)));
        assert!(!observed_timestamps_agree(None, None));
        assert!(!observed_timestamps_agree(Some(0.0), None));
        assert!(!observed_timestamps_agree(Some(f64::NAN), Some(0.0)));
        assert!(!observed_timestamps_agree(Some(f64::INFINITY), Some(0.0)));
        assert!(!observed_timestamps_agree(Some(0.0), Some(0.01)));
        assert_eq!(parse_start("N/A"), Ok(None));
        assert_eq!(parse_start(""), Ok(None));
        assert_eq!(parse_start("NaN"), Err("verify_failed"));
        assert_eq!(parse_start("inf"), Err("verify_failed"));
        assert_eq!(parse_start("0.02"), Ok(Some(0.02)));
        assert_eq!(
            choose_observed_start(None, Some(0.01), Some(0.0)),
            Some(0.01)
        );
        assert_eq!(choose_observed_start(None, None, Some(0.0)), Some(0.0));
        assert_eq!(choose_observed_start(None, None, None), None);
    }
}
