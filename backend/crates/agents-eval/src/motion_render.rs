//! E07/M12: render the Sola film through the child process and verify the delivery MP4 (§7.9).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use agents_motion::{
    ENGINE_FINGERPRINT, Film, Fonts, RenderTarget, Stills, ValidateOptions, validate_scene,
};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MotionRenderSummary {
    pub passed: usize,
    pub failed: usize,
    pub report_path: String,
    pub details: Value,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn find_child_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("AGENTS_MOTION_RENDER_BIN").map(PathBuf::from) {
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "AGENTS_MOTION_RENDER_BIN not found: {}",
            path.display()
        ));
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(6) {
            candidates.push(ancestor.join("agents-motion-render"));
            candidates.push(ancestor.join("deps").join("agents-motion-render"));
        }
    }
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        candidates.push(target.join("debug").join("agents-motion-render"));
        candidates.push(target.join("release").join("agents-motion-render"));
    }
    let fallback = repo_root().join("backend/target/debug/agents-motion-render");
    candidates.push(fallback.clone());
    if let Some(found) = candidates.iter().find(|candidate| candidate.is_file()) {
        return Ok(found.clone());
    }
    let status = Command::new("cargo")
        .current_dir(repo_root().join("backend"))
        .args([
            "build",
            "-p",
            "agents-motion",
            "--bin",
            "agents-motion-render",
        ])
        .status()
        .map_err(|err| format!("failed to build render child: {err}"))?;
    if !status.success() {
        return Err("cargo build agents-motion-render failed".into());
    }
    if fallback.is_file() {
        Ok(fallback)
    } else {
        Err("agents-motion-render binary not found".into())
    }
}

fn run_command(command: &mut Command) -> Result<(bool, i32, Vec<u8>, Vec<u8>), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn failed: {err}"))?;
    let code = output.status.code().unwrap_or(-1);
    Ok((output.status.success(), code, output.stdout, output.stderr))
}

fn ffprobe_json(ffprobe: &str, file: &Path, select: &str, entries: &str) -> Result<Value, String> {
    let (ok, _code, stdout, _stderr) = run_command(Command::new(ffprobe).args([
        "-v",
        "error",
        "-select_streams",
        select,
        "-show_entries",
        entries,
        "-of",
        "json",
        &file.to_string_lossy(),
    ]))?;
    if !ok {
        return Err("ffprobe failed".into());
    }
    serde_json::from_slice::<Value>(&stdout).map_err(|_| "ffprobe returned invalid JSON".into())
}

fn quarter_luma(frame: &[u8], width: u32, height: u32) -> Vec<u8> {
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

fn luma_variance(luma: &[u8]) -> f64 {
    if luma.is_empty() {
        return 0.0;
    }
    let count = luma.len() as f64;
    let mean: f64 = luma.iter().map(|value| f64::from(*value)).sum::<f64>() / count;
    luma.iter()
        .map(|value| {
            let delta = f64::from(*value) - mean;
            delta * delta
        })
        .sum::<f64>()
        / count
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mse = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| {
            let delta = f64::from(*x) - f64::from(*y);
            delta * delta
        })
        .sum::<f64>()
        / a.len() as f64;
    if mse <= 0.0 {
        100.0
    } else {
        10.0 * (65_025.0 / mse).log10()
    }
}

fn peak_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|part| part.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn verify_decode_and_extremes(
    ffmpeg: &str,
    video: &Path,
    scene_value: &Value,
    width: u32,
    height: u32,
    frames: u32,
) -> Result<(f64, f64, u64), String> {
    // Independent engine render of the first and last frames for clean-frame T4 checks.
    let bytes = serde_json::to_vec(scene_value).map_err(|_| "scene serialization failed")?;
    let scene = validate_scene(&bytes, ValidateOptions { max_schema: 2 })
        .map_err(|err| format!("scene validation failed: {err}"))?;
    let fonts = Fonts::packaged();
    let film = Film::prepare(scene, &fonts).map_err(|err| format!("film prepare failed: {err}"))?;
    let stills = Stills::new();
    let target = RenderTarget { width, height };
    let first_engine = film
        .render(0, &stills, target)
        .map_err(|err| format!("engine frame 0 failed: {err}"))?;
    let last_engine = film
        .render(frames.saturating_sub(1), &stills, target)
        .map_err(|err| format!("engine last frame failed: {err}"))?;
    let first_expected = quarter_luma(&first_engine.data, width, height);
    let last_expected = quarter_luma(&last_engine.data, width, height);

    let mut child = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-i",
            &video.to_string_lossy(),
            "-map",
            "0:v:0",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("decode ffmpeg spawn failed: {err}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "decode stdout unavailable".to_owned())?;
    let frame_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if frame_bytes == 0 {
        return Err("zero frame size".into());
    }
    let mut buffer = vec![0_u8; frame_bytes];
    let mut decoded_frames = 0_u32;
    let mut first_decoded: Option<Vec<u8>> = None;
    let mut last_decoded: Option<Vec<u8>> = None;
    let mut total_bytes = 0_u64;
    loop {
        match stdout.read_exact(&mut buffer) {
            Ok(()) => {
                total_bytes += frame_bytes as u64;
                if decoded_frames == 0 {
                    first_decoded = Some(quarter_luma(&buffer, width, height));
                }
                last_decoded = Some(quarter_luma(&buffer, width, height));
                decoded_frames = decoded_frames.saturating_add(1);
                if decoded_frames > frames.saturating_add(1) {
                    return Err("decoded more frames than expected".into());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(format!("decode read failed: {error}")),
        }
    }
    let status = child.wait().map_err(|_| "decode wait failed")?;
    if !status.success() {
        return Err("decode ffmpeg failed".into());
    }
    if decoded_frames != frames {
        return Err(format!(
            "decoded frame count {decoded_frames} != expected {frames}"
        ));
    }
    let expected_bytes = frames as u64 * frame_bytes as u64;
    if total_bytes != expected_bytes {
        return Err("decoded byte count mismatch".into());
    }
    let first = first_decoded.ok_or_else(|| "missing first decoded frame".to_owned())?;
    let last = last_decoded.ok_or_else(|| "missing last decoded frame".to_owned())?;
    let first_psnr = psnr(&first_expected, &first);
    let last_psnr = psnr(&last_expected, &last);
    if first_psnr < 38.0 || last_psnr < 38.0 {
        return Err(format!(
            "first/last PSNR below 38 dB: {first_psnr:.2}, {last_psnr:.2}"
        ));
    }
    if luma_variance(&first) < 1.0 || luma_variance(&last) < 1.0 {
        return Err("first or last frame is blank".into());
    }
    Ok((first_psnr, last_psnr, total_bytes))
}

fn run_suite_inner() -> Result<(Value, PathBuf), String> {
    let ffmpeg = std::env::var("MOTION_RENDER_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned());
    let ffprobe = std::env::var("MOTION_RENDER_FFPROBE").unwrap_or_else(|_| "ffprobe".to_owned());
    let binary = find_child_binary()?;
    let root = repo_root();
    let fixture_raw = std::fs::read_to_string(root.join("tests/fixtures/motion-sola.json"))
        .map_err(|err| format!("fixture missing: {err}"))?;
    let fixture: Value =
        serde_json::from_str(&fixture_raw).map_err(|err| format!("fixture invalid JSON: {err}"))?;
    let scene_value = fixture
        .get("scene")
        .cloned()
        .ok_or_else(|| "fixture has no scene".to_owned())?;
    let work =
        std::env::temp_dir().join(format!("agents-motion-render-suite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let in_dir = work.join("in");
    let out_dir = work.join("out");
    std::fs::create_dir_all(in_dir.join("stills"))
        .map_err(|err| format!("create input dir: {err}"))?;
    std::fs::create_dir_all(&out_dir).map_err(|err| format!("create output dir: {err}"))?;
    let scene_json = serde_json::to_vec_pretty(&scene_value)
        .map_err(|_| "scene serialization failed".to_owned())?;
    std::fs::write(in_dir.join("scene.json"), scene_json)
        .map_err(|err| format!("write scene.json: {err}"))?;
    let job = json!({
        "profile": "delivery1080",
        "frames": [0, 360],
        "audio": false,
        "outputs": ["film.mp4"],
    });
    std::fs::write(in_dir.join("job.json"), job.to_string())
        .map_err(|err| format!("write job.json: {err}"))?;
    let suite_start = Instant::now();
    // First attempt keeps the isolation self-test enabled (E07). Outside a hardened
    // container the child must exit 3; inside it renders directly.
    let (first_ok, first_code, _stdout, _stderr) = run_command(
        Command::new(&binary)
            .env("MOTION_RENDER_IN", &in_dir)
            .env("MOTION_RENDER_OUT", &out_dir)
            .env("MOTION_RENDER_FFMPEG", &ffmpeg)
            .env("MOTION_RENDER_FFPROBE", &ffprobe)
            .env_remove("MOTION_RENDER_SKIP_SELFTEST"),
    )?;
    let isolation_exit = first_code;
    let mut child_wall_ms = u64::try_from(suite_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let video = out_dir.join("film.mp4");
    if first_ok && video.is_file() {
        // Hardened container path already rendered.
    } else if first_code == 3 {
        let local_start = Instant::now();
        let (ok, code, _stdout, stderr) = run_command(
            Command::new(&binary)
                .env("MOTION_RENDER_IN", &in_dir)
                .env("MOTION_RENDER_OUT", &out_dir)
                .env("MOTION_RENDER_FFMPEG", &ffmpeg)
                .env("MOTION_RENDER_FFPROBE", &ffprobe)
                .env("MOTION_RENDER_SKIP_SELFTEST", "1"),
        )?;
        child_wall_ms = u64::try_from(local_start.elapsed().as_millis()).unwrap_or(u64::MAX);
        if !ok {
            let text = String::from_utf8_lossy(&stderr);
            return Err(format!("render child failed ({code}): {}", text.trim()));
        }
    } else {
        return Err(format!(
            "render child failed with code {first_code} and isolation exit {isolation_exit}"
        ));
    }
    if !video.is_file() {
        return Err("film.mp4 was not produced".into());
    }
    let verify_start = Instant::now();
    let stream_json = ffprobe_json(
        &ffprobe,
        &video,
        "v:0",
        "stream=width,height,codec_name,pix_fmt,nb_frames",
    )?;
    let stream = stream_json
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .ok_or_else(|| "ffprobe returned no video stream".to_owned())?;
    if stream.get("width").and_then(Value::as_u64) != Some(1920)
        || stream.get("height").and_then(Value::as_u64) != Some(1080)
        || stream.get("codec_name").and_then(Value::as_str) != Some("h264")
        || stream.get("pix_fmt").and_then(Value::as_str) != Some("yuv420p")
    {
        return Err(format!("unexpected video stream: {stream_json}"));
    }
    let audio_probe = ffprobe_json(&ffprobe, &video, "a", "stream=index")?;
    let has_audio = audio_probe
        .get("streams")
        .and_then(Value::as_array)
        .is_some_and(|streams| !streams.is_empty());
    if has_audio {
        return Err("silent export contains an audio stream".into());
    }
    let (first_psnr, last_psnr, decoded_bytes) =
        verify_decode_and_extremes(&ffmpeg, &video, &scene_value, 1920, 1080, 360)?;
    let child_report_raw = std::fs::read_to_string(out_dir.join("report.json"))
        .map_err(|_| "child report.json missing".to_owned())?;
    let child_report: Value = serde_json::from_str(&child_report_raw)
        .map_err(|_| "child report.json invalid".to_owned())?;
    let min_psnr = child_report
        .get("minPsnr")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if min_psnr < 38.0 {
        return Err(format!("child report minPsnr {min_psnr:.2} below 38 dB"));
    }
    if child_report.get("frameCount").and_then(Value::as_u64) != Some(360)
        || child_report.get("verified").and_then(Value::as_bool) != Some(true)
    {
        return Err("child report does not confirm 360 verified frames".into());
    }
    let verify_ms = u64::try_from(verify_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let total_ms = u64::try_from(suite_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let video_bytes = std::fs::metadata(&video).map(|m| m.len()).unwrap_or(0);
    let mut report = child_report.clone();
    if let Some(object) = report.as_object_mut() {
        object.insert(
            "suite".to_owned(),
            json!({
                "engineFingerprint": ENGINE_FINGERPRINT,
                "isolationSelfTestExit": isolation_exit,
                "childWallMs": child_wall_ms,
                "verifyMs": verify_ms,
                "totalMs": total_ms,
                "firstFramePsnr": first_psnr,
                "lastFramePsnr": last_psnr,
                "decodedBytes": decoded_bytes,
                "videoBytes": video_bytes,
                "suitePeakRssKiB": peak_rss_kib(),
            }),
        );
    }
    let report_path = out_dir.join("report.json");
    let rendered = serde_json::to_string_pretty(&report)
        .map_err(|_| "report serialization failed".to_owned())?;
    std::fs::write(&report_path, format!("{rendered}\n"))
        .map_err(|err| format!("write report.json: {err}"))?;
    let details = json!({
        "report": report,
        "reportPath": report_path.to_string_lossy(),
        "workDir": work.to_string_lossy(),
        "videoPath": video.to_string_lossy(),
        "binary": binary.to_string_lossy(),
    });
    Ok((details, report_path))
}

/// Runs the motion-render suite and returns a concise JSON summary.
#[must_use]
pub fn run_motion_render_suite() -> MotionRenderSummary {
    match run_suite_inner() {
        Ok((details, report_path)) => MotionRenderSummary {
            passed: 1,
            failed: 0,
            report_path: report_path.to_string_lossy().into_owned(),
            details,
        },
        Err(detail) => MotionRenderSummary {
            passed: 0,
            failed: 1,
            report_path: String::new(),
            details: json!({ "error": detail }),
        },
    }
}
