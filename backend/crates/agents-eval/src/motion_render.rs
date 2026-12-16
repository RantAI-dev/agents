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

#[allow(
    clippy::too_many_arguments,
    reason = "one argument per verified decode target"
)]
fn verify_decode_and_extremes(
    ffmpeg: &str,
    video: &Path,
    scene_value: &Value,
    width: u32,
    height: u32,
    frames: u32,
    min_psnr: f64,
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
    if first_psnr < min_psnr || last_psnr < min_psnr {
        return Err(format!(
            "first/last PSNR below {min_psnr:.2} dB: {first_psnr:.2}, {last_psnr:.2}"
        ));
    }
    if luma_variance(&first) < 1.0 || luma_variance(&last) < 1.0 {
        return Err("first or last frame is blank".into());
    }
    Ok((first_psnr, last_psnr, total_bytes))
}

fn sine_wav(samples: u64, rate: u32) -> Vec<u8> {
    let data_bytes = samples.saturating_mul(4).min(u64::from(u32::MAX));
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36_u32.saturating_add(data_bytes as u32)).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&rate.saturating_mul(4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for index in 0..samples {
        let t = index as f64 / f64::from(rate);
        let left = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 8_000.0).round() as i16;
        let right = ((2.0 * std::f64::consts::PI * 660.0 * t).sin() * 8_000.0).round() as i16;
        out.extend_from_slice(&left.to_le_bytes());
        out.extend_from_slice(&right.to_le_bytes());
    }
    out
}

fn decode_audio_pcm(ffmpeg: &str, path: &Path) -> Result<Vec<u8>, String> {
    let (ok, code, stdout, stderr) = run_command(Command::new(ffmpeg).args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-i",
        &path.to_string_lossy(),
        "-map",
        "0:a:0",
        "-f",
        "s16le",
        "-ac",
        "2",
        "-ar",
        "48000",
        "pipe:1",
    ]))?;
    if !ok {
        return Err(format!(
            "audio decode failed ({code}): {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok(stdout)
}

fn mono_48k(bytes: &[u8]) -> Vec<i32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .take(48_000)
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

fn verify_audio_alignment(
    ffmpeg: &str,
    video: &Path,
    reference_wav: &Path,
    frames: u32,
) -> Result<(i64, usize), String> {
    for (label, path) in [("video", video), ("bed", reference_wav)] {
        if !path.is_file() {
            return Err(format!("{label} file missing"));
        }
    }
    let decoded = decode_audio_pcm(ffmpeg, video)?;
    let reference = decode_audio_pcm(ffmpeg, reference_wav)?;
    let samples = decoded.len() / 4;
    let expected = (frames as usize).saturating_mul(1_600);
    if samples.abs_diff(expected) > 1_600 {
        return Err(format!(
            "decoded audio samples {samples} != expected {expected} within one frame"
        ));
    }
    let reference_mono = mono_48k(&reference);
    let decoded_mono = mono_48k(&decoded);
    let mut best_lag = 0_i64;
    let mut best_score = i128::MIN;
    for lag in -2_400_i64..=2_400 {
        let mut score = 0_i128;
        for (index, reference_sample) in reference_mono.iter().enumerate().step_by(4) {
            let target = index as i64 + lag;
            if target >= 0
                && let Some(decoded_sample) = decoded_mono.get(target as usize)
            {
                score += i128::from(*reference_sample) * i128::from(*decoded_sample);
            }
        }
        if score > best_score {
            best_score = score;
            best_lag = lag;
        }
    }
    if best_lag.abs() > 1_600 {
        return Err(format!(
            "audio offset {best_lag} samples exceeds one frame (1600)"
        ));
    }
    Ok((best_lag, samples))
}

fn run_render_child(
    binary: &Path,
    in_dir: &Path,
    out_dir: &Path,
    ffmpeg: &str,
    ffprobe: &str,
) -> Result<(i32, u64), String> {
    let start = Instant::now();
    let (ok, first_code, _stdout, first_stderr) = run_command(
        Command::new(binary)
            .env("MOTION_RENDER_IN", in_dir)
            .env("MOTION_RENDER_OUT", out_dir)
            .env("MOTION_RENDER_FFMPEG", ffmpeg)
            .env("MOTION_RENDER_FFPROBE", ffprobe)
            .env_remove("MOTION_RENDER_SKIP_SELFTEST"),
    )?;
    let video = out_dir.join("film.mp4");
    if ok && video.is_file() {
        return Ok((
            0,
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        ));
    }
    if first_code != 3 {
        return Err(format!(
            "render child failed with code {first_code}: {}",
            String::from_utf8_lossy(&first_stderr).trim()
        ));
    }
    let fallback_start = Instant::now();
    let (ok, code, _stdout, stderr) = run_command(
        Command::new(binary)
            .env("MOTION_RENDER_IN", in_dir)
            .env("MOTION_RENDER_OUT", out_dir)
            .env("MOTION_RENDER_FFMPEG", ffmpeg)
            .env("MOTION_RENDER_FFPROBE", ffprobe)
            .env("MOTION_RENDER_SKIP_SELFTEST", "1"),
    )?;
    if !ok {
        return Err(format!(
            "render child failed ({code}): {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    if !video.is_file() {
        return Err("film.mp4 was not produced".into());
    }
    Ok((
        3,
        u64::try_from(fallback_start.elapsed().as_millis()).unwrap_or(u64::MAX),
    ))
}

fn verify_video_streams(
    ffprobe: &str,
    video: &Path,
    width: u32,
    height: u32,
    with_audio: bool,
) -> Result<(), String> {
    let stream_json = ffprobe_json(
        ffprobe,
        video,
        "v:0",
        "stream=width,height,codec_name,pix_fmt,nb_frames",
    )?;
    let stream = stream_json
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .ok_or_else(|| "ffprobe returned no video stream".to_owned())?;
    if stream.get("width").and_then(Value::as_u64) != Some(u64::from(width))
        || stream.get("height").and_then(Value::as_u64) != Some(u64::from(height))
        || stream.get("codec_name").and_then(Value::as_str) != Some("h264")
        || stream.get("pix_fmt").and_then(Value::as_str) != Some("yuv420p")
    {
        return Err(format!("unexpected video stream: {stream_json}"));
    }
    let audio_probe = ffprobe_json(
        ffprobe,
        video,
        "a",
        "stream=codec_name,sample_rate,channels",
    )?;
    let streams = audio_probe
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if with_audio {
        let audio = streams.first().ok_or("audio export has no audio stream")?;
        if audio.get("codec_name").and_then(Value::as_str) != Some("aac")
            || audio.get("sample_rate").and_then(Value::as_str) != Some("48000")
            || audio.get("channels").and_then(Value::as_u64) != Some(2)
        {
            return Err(format!("unexpected audio stream: {audio_probe}"));
        }
    } else if !streams.is_empty() {
        return Err("silent export contains an audio stream".into());
    }
    Ok(())
}

fn write_render_inputs(
    in_dir: &Path,
    out_dir: &Path,
    scene_bytes: &[u8],
    job: &Value,
) -> Result<(), String> {
    std::fs::create_dir_all(in_dir.join("stills"))
        .map_err(|err| format!("create input dir: {err}"))?;
    std::fs::create_dir_all(out_dir).map_err(|err| format!("create output dir: {err}"))?;
    std::fs::write(in_dir.join("scene.json"), scene_bytes)
        .map_err(|err| format!("write scene.json: {err}"))?;
    std::fs::write(in_dir.join("job.json"), job.to_string())
        .map_err(|err| format!("write job.json: {err}"))?;
    Ok(())
}

fn child_report(out_dir: &Path) -> Result<Value, String> {
    let raw = std::fs::read_to_string(out_dir.join("report.json"))
        .map_err(|_| "child report.json missing".to_owned())?;
    serde_json::from_str(&raw).map_err(|_| "child report.json invalid".to_owned())
}

#[allow(
    clippy::too_many_arguments,
    reason = "one parameter per negative fixture input and expected safe code"
)]
fn run_negative(
    binary: &Path,
    ffmpeg: &str,
    ffprobe: &str,
    work: &Path,
    name: &str,
    job_json: &str,
    scene_bytes: &[u8],
    stills: &[(&str, &[u8])],
    expected_code: &str,
) -> Result<Value, String> {
    let in_dir = work.join("negatives").join(format!("{name}-in"));
    let out_dir = work.join("negatives").join(format!("{name}-out"));
    std::fs::create_dir_all(in_dir.join("stills"))
        .map_err(|err| format!("create negative input: {err}"))?;
    std::fs::create_dir_all(&out_dir).map_err(|err| format!("create negative output: {err}"))?;
    std::fs::write(in_dir.join("scene.json"), scene_bytes)
        .map_err(|err| format!("write negative scene: {err}"))?;
    std::fs::write(in_dir.join("job.json"), job_json)
        .map_err(|err| format!("write negative job: {err}"))?;
    for (asset_id, bytes) in stills {
        std::fs::write(in_dir.join("stills").join(format!("{asset_id}.png")), bytes)
            .map_err(|err| format!("write negative still: {err}"))?;
    }
    let (ok, code, _stdout, stderr) = run_command(
        Command::new(binary)
            .env("MOTION_RENDER_IN", &in_dir)
            .env("MOTION_RENDER_OUT", &out_dir)
            .env("MOTION_RENDER_FFMPEG", ffmpeg)
            .env("MOTION_RENDER_FFPROBE", ffprobe)
            .env("MOTION_RENDER_SKIP_SELFTEST", "1"),
    )?;
    let actual = String::from_utf8_lossy(&stderr)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    if ok || actual != expected_code {
        return Err(format!(
            "negative {name}: expected {expected_code}, got ok={ok} exit={code} stderr={actual}"
        ));
    }
    Ok(json!({
        "name": name,
        "expectedCode": expected_code,
        "actualCode": actual,
        "exitCode": code,
    }))
}

fn run_negative_checks(
    binary: &Path,
    ffmpeg: &str,
    ffprobe: &str,
    work: &Path,
    scene_value: &Value,
) -> Result<Vec<Value>, String> {
    let job_ok = json!({
        "profile": "proof720",
        "frames": [0, 1],
        "audio": false,
        "outputs": ["film.mp4"],
    });
    let scene_json =
        serde_json::to_vec(scene_value).map_err(|_| "scene serialization failed".to_owned())?;
    let mut oversized = scene_json.clone();
    oversized.resize(512 * 1024 + 1, b' ');
    let asset_scene = json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack", "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mime": "image/png", "bytes": 10, "width": 2, "height": 2
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "photo", "type": "image", "name": "Photo", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [200, 100, 400, 400],
                "asset": "pack"
            }]
        }]
    });
    let asset_json = serde_json::to_vec(&asset_scene)
        .map_err(|_| "asset scene serialization failed".to_owned())?;
    let bad_job = r#"{"profile":"bogus","frames":[0,1],"audio":false,"outputs":["film.mp4"]}"#;
    let checks = vec![
        run_negative(
            binary,
            ffmpeg,
            ffprobe,
            work,
            "bad-job-profile",
            bad_job,
            &scene_json,
            &[],
            "invalid_request",
        )?,
        run_negative(
            binary,
            ffmpeg,
            ffprobe,
            work,
            "oversized-scene",
            &job_ok.to_string(),
            &oversized,
            &[],
            "motion_invalid",
        )?,
        run_negative(
            binary,
            ffmpeg,
            ffprobe,
            work,
            "corrupt-still",
            &job_ok.to_string(),
            &asset_json,
            &[("pack", b"not a png")],
            "asset_unavailable",
        )?,
        run_negative(
            binary,
            ffmpeg,
            ffprobe,
            work,
            "missing-still",
            &job_ok.to_string(),
            &asset_json,
            &[],
            "asset_unavailable",
        )?,
    ];
    Ok(checks)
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
    let scene_json = serde_json::to_vec_pretty(&scene_value)
        .map_err(|_| "scene serialization failed".to_owned())?;
    let suite_start = Instant::now();

    // Silent delivery1080 control (E07/M12).
    let in_dir = work.join("in");
    let out_dir = work.join("out");
    let job = json!({
        "profile": "delivery1080",
        "frames": [0, 360],
        "audio": false,
        "outputs": ["film.mp4", "report.json"],
    });
    write_render_inputs(&in_dir, &out_dir, &scene_json, &job)?;
    let (isolation_exit, child_wall_ms) =
        run_render_child(&binary, &in_dir, &out_dir, &ffmpeg, &ffprobe)?;
    let video = out_dir.join("film.mp4");
    verify_video_streams(&ffprobe, &video, 1920, 1080, false)?;
    let verify_start = Instant::now();
    let (first_psnr, last_psnr, decoded_bytes) =
        verify_decode_and_extremes(&ffmpeg, &video, &scene_value, 1920, 1080, 360, 38.0)?;
    let mut report = child_report(&out_dir)?;
    let min_psnr = report.get("minPsnr").and_then(Value::as_f64).unwrap_or(0.0);
    if min_psnr < 38.0 {
        return Err(format!("child report minPsnr {min_psnr:.2} below 38 dB"));
    }
    if report.get("frameCount").and_then(Value::as_u64) != Some(360)
        || report.get("durationMs").and_then(Value::as_u64) != Some(12_000)
        || report.get("codec").and_then(Value::as_str) != Some("h264")
        || report.get("pixFmt").and_then(Value::as_str) != Some("yuv420p")
        || !report.get("audioOffsetSamples").is_some_and(Value::is_null)
        || report.get("verified").and_then(Value::as_bool) != Some(true)
    {
        return Err("child report does not confirm 360 verified silent frames".into());
    }

    // Audio delivery control: 12 s bed with AAC alignment within one frame (M12).
    let audio_in = work.join("audio-in");
    let audio_out = work.join("audio-out");
    let audio_job = json!({
        "profile": "proof720",
        "frames": [0, 360],
        "audio": true,
        "outputs": ["film.mp4", "report.json"],
    });
    write_render_inputs(&audio_in, &audio_out, &scene_json, &audio_job)?;
    let audio_wav = sine_wav(360 * 1_600, 48_000);
    std::fs::write(audio_in.join("audio.wav"), &audio_wav)
        .map_err(|err| format!("write audio.wav: {err}"))?;
    let (audio_isolation_exit, audio_child_wall_ms) =
        run_render_child(&binary, &audio_in, &audio_out, &ffmpeg, &ffprobe)?;
    let audio_video = audio_out.join("film.mp4");
    verify_video_streams(&ffprobe, &audio_video, 1280, 720, true)?;
    let (_, audio_last_psnr, audio_decoded_bytes) =
        verify_decode_and_extremes(&ffmpeg, &audio_video, &scene_value, 1280, 720, 360, 34.0)?;
    let (audio_offset, audio_samples) =
        verify_audio_alignment(&ffmpeg, &audio_video, &audio_in.join("audio.wav"), 360)?;
    let audio_report = child_report(&audio_out)?;
    let audio_min_psnr = audio_report
        .get("minPsnr")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if audio_min_psnr < 34.0
        || audio_report.get("frameCount").and_then(Value::as_u64) != Some(360)
        || audio_report.get("durationMs").and_then(Value::as_u64) != Some(12_000)
        || audio_report.get("width").and_then(Value::as_u64) != Some(1280)
        || audio_report.get("height").and_then(Value::as_u64) != Some(720)
        || audio_report.get("profile").and_then(Value::as_str) != Some("proof720")
        || audio_report.get("verified").and_then(Value::as_bool) != Some(true)
        || audio_report
            .get("audioOffsetSamples")
            .and_then(Value::as_i64)
            .is_none_or(|offset| offset.abs() > 1_600)
    {
        return Err("child report does not confirm verified 360 audio frames".into());
    }

    // M11 negatives: malformed job, oversized scene, corrupt and missing stills.
    let negatives = run_negative_checks(&binary, &ffmpeg, &ffprobe, &work, &scene_value)?;

    let verify_ms = u64::try_from(verify_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let total_ms = u64::try_from(suite_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let video_bytes = std::fs::metadata(&video).map(|m| m.len()).unwrap_or(0);
    let audio_video_bytes = std::fs::metadata(&audio_video)
        .map(|m| m.len())
        .unwrap_or(0);
    if let Some(object) = report.as_object_mut() {
        object.insert(
            "suite".to_owned(),
            json!({
                "engineFingerprint": ENGINE_FINGERPRINT,
                "isolationSelfTestExit": isolation_exit,
                "audioIsolationSelfTestExit": audio_isolation_exit,
                "childWallMs": child_wall_ms,
                "audioChildWallMs": audio_child_wall_ms,
                "verifyMs": verify_ms,
                "totalMs": total_ms,
                "firstFramePsnr": first_psnr,
                "lastFramePsnr": last_psnr,
                "decodedBytes": decoded_bytes,
                "videoBytes": video_bytes,
                "audioReport": audio_report,
                "audioProfile": "proof720",
                "audioOffsetSamples": audio_offset,
                "audioSamples": audio_samples,
                "audioLastFramePsnr": audio_last_psnr,
                "audioDecodedBytes": audio_decoded_bytes,
                "audioVideoBytes": audio_video_bytes,
                "negativeChecks": negatives,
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
        "audioVideoPath": audio_video.to_string_lossy(),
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
