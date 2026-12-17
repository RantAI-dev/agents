//! Supervisor-side output verification for Motion exports (§7.9).

use std::path::Path;

use serde_json::Value;

use super::export::{EXPORT_MAX_OUTPUT_BYTES, MotionExportClaim};
use super::render::{RenderFailure, read_bounded};

const EXPORT_MAX_REPORT_BYTES: usize = 64 * 1024;
const EXPORT_MIN_PSNR_PROOF720: f64 = 34.0;
const EXPORT_MIN_PSNR_DELIVERY1080: f64 = 38.0;

#[derive(Debug, Clone, Copy)]
pub(crate) struct JobFailure {
    pub(crate) envelope: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) retryable: bool,
}

impl JobFailure {
    pub(crate) const fn new(envelope: &'static str, reason: &'static str, retryable: bool) -> Self {
        Self {
            envelope,
            reason,
            retryable,
        }
    }
}

pub(crate) fn failure_from_code(code: &str) -> JobFailure {
    match code.trim() {
        "sandbox_unavailable" => {
            JobFailure::new("sandbox_unavailable", "sandbox_unavailable", false)
        }
        "timeout" => JobFailure::new("timeout", "timeout", false),
        "encode_failed" => JobFailure::new("internal", "encode_failed", true),
        "verify_failed" => JobFailure::new("internal", "verify_failed", false),
        "asset_unavailable" => JobFailure::new("motion_invalid", "asset_unavailable", false),
        "font_unavailable" => JobFailure::new("motion_invalid", "font_unavailable", false),
        "invalid_render_target" => {
            JobFailure::new("motion_invalid", "invalid_render_target", false)
        }
        "frame_out_of_range" => JobFailure::new("motion_invalid", "frame_out_of_range", false),
        "motion_invalid" | "invalid_request" => {
            JobFailure::new("motion_invalid", "motion_invalid", false)
        }
        "render_input_unavailable" => JobFailure::new("internal", "encode_failed", false),
        _ => JobFailure::new("internal", "encode_failed", true),
    }
}

pub(crate) fn failure_from_render(failure: &RenderFailure) -> JobFailure {
    failure_from_code(failure.code)
}

pub(crate) fn profile_dimensions(profile: &str, width: i64, height: i64) -> Option<(u32, u32)> {
    let aspect = match (width, height) {
        (1920, 1080) => 0,
        (1080, 1920) => 1,
        (1080, 1080) => 2,
        _ => return None,
    };
    match (profile, aspect) {
        ("proof720", 0) => Some((1280, 720)),
        ("proof720", 1) => Some((720, 1280)),
        ("proof720", 2) => Some((720, 720)),
        ("delivery1080", 0) => Some((1920, 1080)),
        ("delivery1080", 1) => Some((1080, 1920)),
        ("delivery1080", 2) => Some((1080, 1080)),
        _ => None,
    }
}

/// Verified output facts persisted on the job and its usage record.
#[derive(Debug, Clone)]
pub struct VerifiedReport {
    pub sanitized: Value,
    pub render_ms: i64,
    pub duration_ms: i64,
    /// The render child's peak RSS from its own `/proc/self/status` `VmHWM`, in bytes.
    pub peak_rss_bytes: Option<u64>,
}

pub(crate) fn verify_report(
    report: &Value,
    claim: &MotionExportClaim,
    width: u32,
    height: u32,
    with_audio: bool,
) -> Result<VerifiedReport, &'static str> {
    let object = report.as_object().ok_or("verify_failed")?;
    if object.get("verified").and_then(Value::as_bool) != Some(true) {
        return Err("verify_failed");
    }
    if object.get("engineFingerprint").and_then(Value::as_str)
        != Some(claim.engine_fingerprint.as_str())
    {
        return Err("verify_failed");
    }
    if object.get("profile").and_then(Value::as_str) != Some(claim.profile.as_str()) {
        return Err("verify_failed");
    }
    if object.get("width").and_then(Value::as_u64) != Some(u64::from(width))
        || object.get("height").and_then(Value::as_u64) != Some(u64::from(height))
    {
        return Err("verify_failed");
    }
    if object.get("frameCount").and_then(Value::as_u64)
        != Some(u64::from(claim.total_frames as u32))
    {
        return Err("verify_failed");
    }
    let expected_duration_ms = (u64::from(claim.total_frames as u32) * 1000) / 30;
    if object.get("durationMs").and_then(Value::as_u64) != Some(expected_duration_ms) {
        return Err("verify_failed");
    }
    if object.get("codec").and_then(Value::as_str) != Some("h264")
        || object.get("pixFmt").and_then(Value::as_str) != Some("yuv420p")
    {
        return Err("verify_failed");
    }
    let min_psnr = object
        .get("minPsnr")
        .and_then(Value::as_f64)
        .ok_or("verify_failed")?;
    let threshold = if claim.profile == "delivery1080" {
        EXPORT_MIN_PSNR_DELIVERY1080
    } else {
        EXPORT_MIN_PSNR_PROOF720
    };
    if !min_psnr.is_finite() || min_psnr < threshold {
        return Err("verify_failed");
    }
    let audio_offset = object.get("audioOffsetSamples").ok_or("verify_failed")?;
    if with_audio {
        let Some(offset) = audio_offset.as_i64() else {
            return Err("verify_failed");
        };
        if offset.abs() > 1_600 {
            return Err("verify_failed");
        }
    } else if !audio_offset.is_null() {
        return Err("verify_failed");
    }
    let timings = object
        .get("timingsMs")
        .and_then(Value::as_object)
        .ok_or("verify_failed")?;
    for key in ["render", "encode", "verify", "total"] {
        if timings.get(key).and_then(Value::as_u64).is_none() {
            return Err("verify_failed");
        }
    }
    let peak_rss_kib = object
        .get("peakRssKiB")
        .and_then(Value::as_u64)
        .ok_or("verify_failed")?;
    let peak_rss_bytes = peak_rss_kib.saturating_mul(1024);
    let mut sanitized = serde_json::Map::new();
    for key in [
        "engineFingerprint",
        "profile",
        "width",
        "height",
        "frameCount",
        "durationMs",
        "codec",
        "pixFmt",
        "minPsnr",
        "audioOffsetSamples",
        "timingsMs",
        "peakRssKiB",
        "verified",
    ] {
        if let Some(value) = object.get(key) {
            sanitized.insert(key.to_owned(), value.clone());
        }
    }
    let render_ms = i64::try_from(timings.get("total").and_then(Value::as_u64).unwrap_or(0))
        .unwrap_or(i64::MAX);
    Ok(VerifiedReport {
        sanitized: Value::Object(sanitized),
        render_ms,
        duration_ms: i64::try_from(expected_duration_ms).unwrap_or(i64::MAX),
        peak_rss_bytes: (peak_rss_bytes > 0).then_some(peak_rss_bytes),
    })
}

pub(crate) fn verify_output_files(
    out_dir: &Path,
    claim: &MotionExportClaim,
    width: u32,
    height: u32,
    with_audio: bool,
) -> Result<(Vec<u8>, VerifiedReport), JobFailure> {
    let entries = std::fs::read_dir(out_dir)
        .map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
        if !matches!(name.as_str(), "film.mp4" | "report.json") {
            return Err(JobFailure::new("internal", "verify_failed", false));
        }
        if !entry
            .file_type()
            .map_err(|_| JobFailure::new("internal", "verify_failed", false))?
            .is_file()
        {
            return Err(JobFailure::new("internal", "verify_failed", false));
        }
        names.push(name);
    }
    if names.len() != 2
        || !names.iter().any(|name| name == "film.mp4")
        || !names.iter().any(|name| name == "report.json")
    {
        return Err(JobFailure::new("internal", "verify_failed", false));
    }
    let report_bytes = read_bounded(&out_dir.join("report.json"), EXPORT_MAX_REPORT_BYTES)
        .map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
    let report: Value = serde_json::from_slice(&report_bytes)
        .map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
    let verified = verify_report(&report, claim, width, height, with_audio)
        .map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
    let film = read_bounded(&out_dir.join("film.mp4"), EXPORT_MAX_OUTPUT_BYTES)
        .map_err(|_| JobFailure::new("internal", "verify_failed", false))?;
    if film.get(4..8) != Some(b"ftyp".as_slice()) {
        return Err(JobFailure::new("internal", "verify_failed", false));
    }
    Ok((film, verified))
}
