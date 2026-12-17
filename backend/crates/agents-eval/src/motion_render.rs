//! E07/M12: render the Sola film through the child process and verify the delivery MP4 (§7.9).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::motion_render_child::{ChildRunner, run_command};

use agents_motion::{
    ENGINE_FINGERPRINT, Film, Fonts, RenderTarget, Stills, ValidateOptions, validate_scene,
};
use agents_sandbox::motion_boundary::{
    prepare_private_dir, prepare_private_root, write_input_file,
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

fn noise_wav(samples: u64, rate: u32) -> Vec<u8> {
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
    let mut state = 0x2468_ace1_u32;
    for _ in 0..samples {
        // Deterministic noise, not a tone: a periodic bed's offset can't be measured (§7.9).
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let left = (((state >> 16) as u16 as i32 - 32_768) * 8_000 / 32_768) as i16;
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let right = (((state >> 16) as u16 as i32 - 32_768) * 8_000 / 32_768) as i16;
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

fn mono_samples(bytes: &[u8]) -> Vec<i32> {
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

/// Peaks closer than this are one peak (a correlation peak spans several samples).
const RIVAL_MIN_DISTANCE: i64 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioLag {
    Clear(i64),
    Ambiguous,
}

/// Rule: correlate over an informative 48,000-sample window starting at the first non-silent
/// reference sample. All-zero/silent reference is ambiguous and accepts lag 0 only when decoded
/// and reference stream timestamps agree (§7.9, audit F18).
fn best_audio_lag(reference: &[i32], decoded: &[i32]) -> Result<AudioLag, String> {
    let Some(start) = reference.iter().position(|sample| *sample != 0) else {
        return Ok(AudioLag::Ambiguous);
    };
    let end = start.saturating_add(48_000).min(reference.len());
    let window_len = end.saturating_sub(start);
    let step = if window_len < 8_192 { 1 } else { 4 };
    let mut best_lag = 0_i64;
    let mut best_score = i128::MIN;
    let mut scores = Vec::with_capacity(4_801);
    for lag in -2_400_i64..=2_400 {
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
        return Err("verify_failed".into());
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

fn timestamps_agree(encoded: Option<f64>, reference: Option<f64>) -> bool {
    match (encoded, reference) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() <= 0.5 / 48_000.0,
        _ => false,
    }
}

fn observed_timestamps_agree(encoded: Option<f64>, reference: Option<f64>) -> bool {
    match (encoded, reference) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => timestamps_agree(Some(a), Some(b)),
        _ => false,
    }
}

fn parse_audio_start(text: &str) -> Result<Option<f64>, String> {
    let value = text.trim();
    if value.is_empty() || value == "N/A" {
        return Ok(None);
    }
    let parsed = value
        .parse::<f64>()
        .map_err(|_| "invalid audio start_time".to_owned())?;
    if !parsed.is_finite() {
        return Err("nonfinite audio start_time".into());
    }
    Ok(Some(parsed))
}

fn probe_audio_start_time(ffprobe: &str, path: &Path) -> Result<Option<f64>, String> {
    let (ok, _code, stdout, _stderr) = run_command(Command::new(ffprobe).args([
        "-v",
        "error",
        "-select_streams",
        "a:0",
        "-show_entries",
        "stream=start_time",
        "-of",
        "default=nw=1:nk=1",
        &path.to_string_lossy(),
    ]))?;
    if !ok {
        return Err("ffprobe audio start_time failed".into());
    }
    let text = String::from_utf8_lossy(&stdout);
    let value = text.lines().next().map(str::trim).unwrap_or("");
    parse_audio_start(value)
}

fn probe_audio_packet_time(ffprobe: &str, path: &Path) -> Result<Option<f64>, String> {
    let (ok, _code, stdout, _stderr) = run_command(Command::new(ffprobe).args([
        "-v",
        "error",
        "-select_streams",
        "a:0",
        "-show_entries",
        "packet=pts_time",
        "-of",
        "default=nw=1:nk=1",
        "-read_intervals",
        "%+#1",
        &path.to_string_lossy(),
    ]))?;
    if !ok {
        return Err("ffprobe audio packet timestamp failed".into());
    }
    let text = String::from_utf8_lossy(&stdout);
    let Some(value) = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "N/A")
    else {
        return Ok(None);
    };
    parse_audio_start(value)
}

fn probe_observed_audio_start(
    ffprobe: &str,
    path: &Path,
    known_origin: Option<f64>,
) -> Result<Option<f64>, String> {
    let stream = probe_audio_start_time(ffprobe, path)?;
    if stream.is_some() {
        return Ok(stream);
    }
    let packet = probe_audio_packet_time(ffprobe, path)?;
    Ok(stream
        .or(packet)
        .or(known_origin)
        .filter(|value| value.is_finite()))
}

fn verify_audio_alignment(
    ffmpeg: &str,
    ffprobe: &str,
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
    let lag = best_audio_lag(&mono_samples(&reference), &mono_samples(&decoded))?;
    let best_lag = match lag {
        AudioLag::Clear(value) => value,
        AudioLag::Ambiguous => {
            let encoded_start = probe_observed_audio_start(ffprobe, video, None)?;
            let reference_start = probe_observed_audio_start(ffprobe, reference_wav, Some(0.0))?;
            if !observed_timestamps_agree(encoded_start, reference_start) {
                return Err("ambiguous audio alignment has no observed agreeing timestamps".into());
            }
            0
        }
    };
    if best_lag.abs() > 1_600 {
        return Err(format!(
            "audio offset {best_lag} samples exceeds one frame (1600)"
        ));
    }
    Ok((best_lag, samples))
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
    prepare_private_dir(in_dir)?;
    prepare_private_dir(&in_dir.join("stills"))?;
    prepare_private_dir(out_dir)?;
    write_input_file(&in_dir.join("scene.json"), scene_bytes)?;
    write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())?;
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
    runner: &ChildRunner,
    work: &Path,
    name: &str,
    job_json: &str,
    scene_bytes: &[u8],
    stills: &[(&str, &[u8])],
    expected_code: &str,
) -> Result<Value, String> {
    let in_dir = work.join("negatives").join(format!("{name}-in"));
    let out_dir = work.join("negatives").join(format!("{name}-out"));
    prepare_private_dir(&in_dir).map_err(|code| format!("negative input {name}: {code}"))?;
    prepare_private_dir(&in_dir.join("stills"))
        .map_err(|code| format!("negative stills {name}: {code}"))?;
    prepare_private_dir(&out_dir).map_err(|code| format!("negative output {name}: {code}"))?;
    write_input_file(&in_dir.join("scene.json"), scene_bytes)?;
    write_input_file(&in_dir.join("job.json"), job_json.as_bytes())?;
    for (asset_id, bytes) in stills {
        write_input_file(
            &in_dir.join("stills").join(format!("{asset_id}.png")),
            bytes,
        )?;
    }
    // The image passes its self-test; a host binary on a networked machine needs the skip.
    let skip_selftest = matches!(runner, ChildRunner::Host { .. });
    let (ok, code, _stdout, stderr) =
        run_command(&mut runner.command(&in_dir, &out_dir, skip_selftest)?)?;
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
    runner: &ChildRunner,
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
    let forbidden_job = json!({
        "profile": "proof720",
        "frames": [0, 1],
        "audio": false,
        "outputs": ["film.mp4", "extra.bin"],
    });
    let forbidden_prepare_job = json!({
        "profile": "prepare",
        "frames": [0, 1],
        "audio": false,
        "outputs": ["poster.png", "film.mp4"],
    });
    let checks = vec![
        run_negative(
            runner,
            work,
            "bad-job-profile",
            bad_job,
            &scene_json,
            &[],
            "invalid_request",
        )?,
        run_negative(
            runner,
            work,
            "oversized-scene",
            &job_ok.to_string(),
            &oversized,
            &[],
            "motion_invalid",
        )?,
        run_negative(
            runner,
            work,
            "corrupt-still",
            &job_ok.to_string(),
            &asset_json,
            &[("pack", b"not a png")],
            "asset_unavailable",
        )?,
        run_negative(
            runner,
            work,
            "missing-still",
            &job_ok.to_string(),
            &asset_json,
            &[],
            "asset_unavailable",
        )?,
        run_negative(
            runner,
            work,
            "forbidden-output",
            &forbidden_job.to_string(),
            &scene_json,
            &[],
            "invalid_request",
        )?,
        run_negative(
            runner,
            work,
            "forbidden-prepare-output",
            &forbidden_prepare_job.to_string(),
            &scene_json,
            &[],
            "invalid_request",
        )?,
    ];
    Ok(checks)
}

fn run_suite_inner() -> Result<(Value, PathBuf), String> {
    let ffmpeg = std::env::var("MOTION_RENDER_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_owned());
    let ffprobe = std::env::var("MOTION_RENDER_FFPROBE").unwrap_or_else(|_| "ffprobe".to_owned());
    let runner = ChildRunner::from_env(&ffmpeg, &ffprobe)?;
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
    prepare_private_root(&work).map_err(|code| format!("suite work root: {code}"))?;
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
    let (isolation_exit, child_wall_ms) = runner.render(&in_dir, &out_dir)?;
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
        || report.get("decodedFrames").and_then(Value::as_u64) != Some(360)
        || report.get("decodedBytes").and_then(Value::as_u64) != Some(360 * 1920 * 1080 * 4)
        || !report
            .get("decodedAudioSamples")
            .is_some_and(Value::is_null)
        || report.get("audioStreamCount").and_then(Value::as_u64) != Some(0)
        || report.get("unexpectedStreams").and_then(Value::as_u64) != Some(0)
        || report.get("blankFrames").and_then(Value::as_u64) != Some(0)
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
    let audio_wav = noise_wav(360 * 1_600, 48_000);
    write_input_file(&audio_in.join("audio.wav"), &audio_wav)?;
    let (audio_isolation_exit, audio_child_wall_ms) = runner.render(&audio_in, &audio_out)?;
    let audio_video = audio_out.join("film.mp4");
    verify_video_streams(&ffprobe, &audio_video, 1280, 720, true)?;
    let (_, audio_last_psnr, audio_decoded_bytes) =
        verify_decode_and_extremes(&ffmpeg, &audio_video, &scene_value, 1280, 720, 360, 34.0)?;
    let (audio_offset, audio_samples) = verify_audio_alignment(
        &ffmpeg,
        &ffprobe,
        &audio_video,
        &audio_in.join("audio.wav"),
        360,
    )?;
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
        || audio_report.get("decodedFrames").and_then(Value::as_u64) != Some(360)
        || audio_report.get("decodedBytes").and_then(Value::as_u64) != Some(360 * 1280 * 720 * 4)
        || audio_report
            .get("decodedAudioSamples")
            .and_then(Value::as_u64)
            .is_none_or(|samples| samples.abs_diff(360 * 1_600) > 1_600)
        || audio_report.get("audioStreamCount").and_then(Value::as_u64) != Some(1)
        || audio_report
            .get("unexpectedStreams")
            .and_then(Value::as_u64)
            != Some(0)
        || audio_report.get("blankFrames").and_then(Value::as_u64) != Some(0)
    {
        return Err("child report does not confirm verified 360 audio frames".into());
    }

    // M11 negatives: malformed job, oversized scene, corrupt/missing stills and forbidden outputs.
    let negatives = run_negative_checks(&runner, &work, &scene_value)?;
    let supervisor = runner.supervisor_checks(&work)?;
    // E07: weakened boundaries must fail closed; the hardened control is the Sola render above.
    let isolation = runner.isolation_checks(&work, &scene_json)?;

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
                "supervisorChecks": supervisor,
                "isolationChecks": isolation,
                "child": runner.describe(),
                "suitePeakRssKiB": peak_rss_kib(),
            }),
        );
    }
    let report_path = out_dir.join("report.json");
    let rendered = serde_json::to_string_pretty(&report)
        .map_err(|_| "report serialization failed".to_owned())?;
    // In image mode the child (uid 65534) owns its report.json; replace it rather than truncate.
    let _ = std::fs::remove_file(&report_path);
    std::fs::write(&report_path, format!("{rendered}\n"))
        .map_err(|err| format!("write report.json: {err}"))?;
    let details = json!({
        "report": report,
        "reportPath": report_path.to_string_lossy(),
        "workDir": work.to_string_lossy(),
        "videoPath": video.to_string_lossy(),
        "audioVideoPath": audio_video.to_string_lossy(),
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

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, reason = "test assertions fail explicitly")]
    use super::*;

    /// Deterministic noise: aperiodic, so its correlation has one clear peak.
    fn tone(start: usize, length: usize, total: usize) -> Vec<i32> {
        let mut out = vec![0_i32; total];
        let end = start.saturating_add(length).min(total);
        let mut state = 0x1234_5678_u32;
        for slot in out.iter_mut().take(end).skip(start) {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *slot = (i32::from((state >> 16) as u16) - 32_768) * 8_000 / 32_768;
        }
        out
    }

    /// A steady tone peaks once per period with near-equal scores: its offset is unreadable.
    fn sine(start: usize, length: usize, total: usize) -> Vec<i32> {
        let mut out = vec![0_i32; total];
        let end = start.saturating_add(length).min(total);
        for (index, slot) in out.iter_mut().enumerate().take(end).skip(start) {
            let t = index as f64 / 48_000.0;
            *slot = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 8_000.0).round() as i32;
        }
        out
    }

    #[test]
    fn periodic_bed_is_ambiguous_not_a_guessed_lag() {
        let reference = sine(0, 96_000, 96_000);
        assert_eq!(
            best_audio_lag(&reference, &reference),
            Ok(AudioLag::Ambiguous)
        );
    }

    #[test]
    fn silent_intro_uses_informative_window() {
        let reference = tone(48_000, 24_000, 96_000);
        assert_eq!(
            best_audio_lag(&reference, &reference),
            Ok(AudioLag::Clear(0))
        );
    }

    #[test]
    fn very_short_bed_aligns_at_zero() {
        let reference = tone(0, 100, 1_600);
        assert_eq!(
            best_audio_lag(&reference, &reference),
            Ok(AudioLag::Clear(0))
        );
    }

    #[test]
    fn offset_beyond_one_frame_is_clear_and_rejected_by_caller() {
        let reference = tone(4_800, 24_000, 96_000);
        let mut decoded = vec![0_i32; 96_000];
        for (index, sample) in reference.iter().copied().enumerate() {
            if let Some(slot) = decoded.get_mut(index + 2_000) {
                *slot = sample;
            }
        }
        match best_audio_lag(&reference, &decoded) {
            Ok(AudioLag::Clear(lag)) => assert!(lag.abs() > 1_600, "lag {lag} must exceed frame"),
            other => panic!("unexpected lag outcome: {other:?}"),
        }
    }

    #[test]
    fn silent_reference_is_ambiguous_and_requires_matching_timestamps() {
        let silent = vec![0_i32; 1_600];
        assert_eq!(best_audio_lag(&silent, &silent), Ok(AudioLag::Ambiguous));
        assert!(timestamps_agree(Some(0.0), Some(0.0)));
        assert!(timestamps_agree(None, None));
        assert!(!timestamps_agree(Some(0.0), Some(0.01)));
        assert!(!timestamps_agree(Some(0.0), None));
    }
    #[test]
    fn ambiguous_audio_requires_observed_alignment() {
        let silent = vec![0_i32; 1_600];
        assert_eq!(best_audio_lag(&silent, &silent), Ok(AudioLag::Ambiguous));
        let periodic = sine(0, 96_000, 96_000);
        assert_eq!(
            best_audio_lag(&periodic, &periodic),
            Ok(AudioLag::Ambiguous)
        );
        let reference = tone(4_800, 24_000, 96_000);
        let mut decoded = vec![0_i32; 96_000];
        for (index, sample) in reference.iter().copied().enumerate() {
            if let Some(slot) = decoded.get_mut(index + 2_000) {
                *slot = sample;
            }
        }
        assert!(matches!(
            best_audio_lag(&reference, &decoded),
            Ok(AudioLag::Clear(lag)) if lag.abs() > 1_600
        ));
        assert!(observed_timestamps_agree(Some(0.0), Some(0.0)));
        assert!(!observed_timestamps_agree(None, None));
        assert!(!observed_timestamps_agree(Some(0.0), None));
        assert!(!observed_timestamps_agree(Some(f64::NAN), Some(0.0)));
        assert!(!observed_timestamps_agree(Some(0.0), Some(f64::INFINITY)));
        assert!(!observed_timestamps_agree(Some(0.0), Some(0.01)));
        assert_eq!(parse_audio_start("N/A"), Ok(None));
        assert_eq!(parse_audio_start(""), Ok(None));
        assert!(parse_audio_start("NaN").is_err());
        assert!(parse_audio_start("inf").is_err());
        assert_eq!(parse_audio_start("0.02"), Ok(Some(0.02)));
        // Keep the legacy comparator test's equality behavior; call sites require evidence first.
        assert!(timestamps_agree(None, None));
        assert!(!observed_timestamps_agree(None, None));
    }

    fn fake_audio_tools(
        root: &Path,
        stream_line: &str,
        video_packet: &str,
        bed_packet: &str,
    ) -> Result<(String, String), String> {
        use std::os::unix::fs::PermissionsExt as _;
        let ffmpeg = root.join("fake-ffmpeg.sh");
        std::fs::write(
            &ffmpeg,
            "#!/bin/sh\ndd if=/dev/zero bs=6400 count=1 2>/dev/null\n",
        )
        .map_err(|err| format!("ffmpeg script: {err}"))?;
        std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("ffmpeg chmod: {err}"))?;
        let ffprobe = root.join("fake-ffprobe.sh");
        let script = format!(
            "#!/bin/sh\nentry=\"\"; path=\"\"; prev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-show_entries\" ]; then entry=\"$a\"; fi\n  prev=\"$a\"; path=\"$a\"\ndone\ncase \"$path\" in\n  *video*) if [ \"$entry\" = \"stream=start_time\" ]; then printf '%s\\n' \"{stream_line}\"; else printf '%s\\n' \"{video_packet}\"; fi ;;\n  *) if [ \"$entry\" = \"stream=start_time\" ]; then printf 'N/A\\n'; else printf '%s\\n' \"{bed_packet}\"; fi ;;\nesac\n"
        );
        std::fs::write(&ffprobe, script).map_err(|err| format!("ffprobe script: {err}"))?;
        std::fs::set_permissions(&ffprobe, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("ffprobe chmod: {err}"))?;
        Ok((
            ffmpeg.to_string_lossy().into_owned(),
            ffprobe.to_string_lossy().into_owned(),
        ))
    }

    #[test]
    fn ambiguous_audio_call_site_requires_observed_agreement() -> Result<(), String> {
        let cases = [
            ("N/A", "N/A", "N/A", Err("no observed agreeing timestamps")),
            ("N/A", "0.000000", "0.000000", Ok((0, 1600))),
            (
                "N/A",
                "0.000000",
                "0.010000",
                Err("no observed agreeing timestamps"),
            ),
            (
                "NaN",
                "0.000000",
                "0.000000",
                Err("nonfinite audio start_time"),
            ),
        ];
        for (index, (stream, video_packet, bed_packet, expected)) in cases.into_iter().enumerate() {
            let root = std::env::temp_dir().join(format!(
                "motion-audio-eval-case-{}-{index}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).map_err(|err| format!("case dir: {err}"))?;
            let (ffmpeg, ffprobe) = fake_audio_tools(&root, stream, video_packet, bed_packet)?;
            let video = root.join("video.mp4");
            let bed = root.join("bed.wav");
            std::fs::write(&video, b"video").map_err(|err| format!("video: {err}"))?;
            std::fs::write(&bed, b"bed").map_err(|err| format!("bed: {err}"))?;
            let actual = verify_audio_alignment(&ffmpeg, &ffprobe, &video, &bed, 1);
            match expected {
                Ok((lag, samples)) => {
                    assert_eq!(actual, Ok((lag, samples)), "case {index}");
                }
                Err(fragment) => {
                    let message = actual.err().unwrap_or_default();
                    assert!(message.contains(fragment), "case {index}: {message}");
                }
            }
            let _ = std::fs::remove_dir_all(&root);
        }
        Ok(())
    }
}
