//! Isolated render child of §7.6: renders a scene and pipes raw RGBA to ffmpeg.
//!
//! Fixed `ffmpeg` argument templates live in §7.8; no scene or request value reaches an
//! argument except the integer size, frame count, thread count and sample count.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use agents_motion::{
    ENGINE_FINGERPRINT, Film, Fonts, RenderTarget, Stills, ValidateOptions, validate_scene,
};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    Proof720,
    Delivery1080,
    Prepare,
}

impl Profile {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "proof720" => Some(Self::Proof720),
            "delivery1080" => Some(Self::Delivery1080),
            "prepare" => Some(Self::Prepare),
            _ => None,
        }
    }

    fn dimensions(self, comp_w: u32, comp_h: u32) -> Option<(u32, u32)> {
        let aspect = if comp_w == 1920 && comp_h == 1080 {
            0
        } else if comp_w == 1080 && comp_h == 1920 {
            1
        } else if comp_w == 1080 && comp_h == 1080 {
            2
        } else {
            return None;
        };
        match (self, aspect) {
            (Self::Proof720, 0) => Some((1280, 720)),
            (Self::Proof720, 1) => Some((720, 1280)),
            (Self::Proof720, 2) => Some((720, 720)),
            (Self::Delivery1080, 0) => Some((1920, 1080)),
            (Self::Delivery1080, 1) => Some((1080, 1920)),
            (Self::Delivery1080, 2) => Some((1080, 1080)),
            _ => None,
        }
    }

    fn preset(self) -> &'static str {
        match self {
            Self::Proof720 | Self::Prepare => "veryfast",
            Self::Delivery1080 => "medium",
        }
    }

    fn crf(self) -> &'static str {
        match self {
            Self::Proof720 | Self::Prepare => "23",
            Self::Delivery1080 => "18",
        }
    }

    fn max_mse(self) -> f64 {
        match self {
            Self::Proof720 | Self::Prepare => 25.886_918_765_241_163,
            Self::Delivery1080 => 10.305_767_983_978_393,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoder {
    X264,
    OpenH264,
}

impl Encoder {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "libx264" | "x264" => Some(Self::X264),
            "libopenh264" | "openh264" => Some(Self::OpenH264),
            _ => None,
        }
    }

    fn codec_name(self) -> &'static str {
        match self {
            Self::X264 => "libx264",
            Self::OpenH264 => "libopenh264",
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one parameter per profile, size, count and template path"
)]
fn ffmpeg_video_args(
    profile: Profile,
    width: u32,
    height: u32,
    frames: u32,
    threads: u32,
    with_audio: bool,
    encoder: Encoder,
    audio_input: &str,
    output: &str,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgba".into(),
        "-video_size".into(),
        format!("{width}x{height}"),
        "-framerate".into(),
        "30".into(),
        "-i".into(),
        "pipe:0".into(),
    ];
    if with_audio {
        args.push("-i".into());
        args.push(audio_input.to_owned());
    }
    args.push("-map".into());
    args.push("0:v:0".into());
    if with_audio {
        args.push("-map".into());
        args.push("1:a:0".into());
    }
    for value in [
        "-vf",
        "scale=in_range=full:out_range=tv:out_color_matrix=bt709:flags=accurate_rnd+full_chroma_int,format=yuv420p",
        "-c:v",
        encoder.codec_name(),
        "-preset",
        profile.preset(),
        "-crf",
        profile.crf(),
        "-profile:v",
        "high",
        "-g",
        "60",
        "-keyint_min",
        "60",
        "-sc_threshold",
        "0",
    ] {
        args.push(value.to_owned());
    }
    args.push("-threads".into());
    args.push(threads.to_string());
    for value in [
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
        "-fps_mode",
        "cfr",
        "-r",
        "30",
    ] {
        args.push(value.to_owned());
    }
    args.push("-frames:v".into());
    args.push(frames.to_string());
    if with_audio {
        let samples = u64::from(frames).saturating_mul(1_600);
        args.push("-af".into());
        args.push(format!(
            "apad=whole_len={samples},atrim=end_sample={samples}"
        ));
        for value in [
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-flags:a",
            "+bitexact",
        ] {
            args.push(value.to_owned());
        }
    }
    for value in [
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-fflags",
        "+bitexact",
        "-flags:v",
        "+bitexact",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
    ] {
        args.push(value.to_owned());
    }
    args.push(output.to_owned());
    args
}

fn still_normalize_args(input: &str, output: &str) -> Vec<String> {
    vec![
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-i",
        input,
        "-frames:v",
        "1",
        "-map_metadata",
        "-1",
        "-vf",
        "format=rgba",
        "-c:v",
        "png",
        "-f",
        "image2",
        output,
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn audio_normalize_args(input: &str, output: &str) -> Vec<String> {
    vec![
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-i",
        input,
        "-map",
        "0:a:0",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-c:a",
        "pcm_s16le",
        "-map_metadata",
        "-1",
        "-f",
        "wav",
        output,
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn decode_video_args(input: &str) -> Vec<String> {
    vec![
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-i",
        input,
        "-map",
        "0:v:0",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn decode_audio_args(input: &str) -> Vec<String> {
    vec![
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-i",
        input,
        "-map",
        "0:a:0",
        "-f",
        "s16le",
        "-ac",
        "2",
        "-ar",
        "48000",
        "pipe:1",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

fn isolation_breached() -> bool {
    let (sender, receiver) = std::sync::mpsc::channel::<bool>();
    let _ = std::thread::spawn(move || {
        let ok = std::net::ToSocketAddrs::to_socket_addrs(&("example.com", 80))
            .map(|mut iter| iter.next().is_some())
            .unwrap_or(false);
        let _ = sender.send(ok);
    });
    let dns_succeeded = receiver
        .recv_timeout(std::time::Duration::from_millis(700))
        .unwrap_or_default();
    let tcp_succeeded = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([1, 1, 1, 1], 443)),
        std::time::Duration::from_millis(400),
    )
    .is_ok();
    let path_in = Path::new("/in/.motion-selftest");
    let path_root = Path::new("/.motion-selftest");
    let write_in = std::fs::write(path_in, b"motion-selftest").is_ok();
    let write_root = std::fs::write(path_root, b"motion-selftest").is_ok();
    if write_in {
        let _ = std::fs::remove_file(path_in);
    }
    if write_root {
        let _ = std::fs::remove_file(path_root);
    }
    dns_succeeded || tcp_succeeded || write_in || write_root
}

fn env_path(name: &str, default: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

fn env_string(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

struct JobSpec {
    profile: Profile,
    start: u32,
    end: u32,
    audio: bool,
    outputs: Vec<String>,
}

fn parse_job(raw: &[u8]) -> Result<JobSpec, String> {
    let value: Value = serde_json::from_slice(raw).map_err(|_| "invalid_request".to_owned())?;
    let object = value
        .as_object()
        .ok_or_else(|| "invalid_request".to_owned())?;
    for key in object.keys() {
        if !matches!(key.as_str(), "profile" | "frames" | "audio" | "outputs") {
            return Err("invalid_request".into());
        }
    }
    let profile_name = object
        .get("profile")
        .and_then(Value::as_str)
        .ok_or_else(|| "invalid_request".to_owned())?;
    let profile = Profile::parse(profile_name).ok_or_else(|| "invalid_request".to_owned())?;
    let audio = object
        .get("audio")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let outputs = match object.get("outputs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let name = item.as_str().ok_or_else(|| "invalid_request".to_owned())?;
                if !matches!(
                    name,
                    "film.mp4" | "report.json" | "poster.png" | "stills" | "audio"
                ) {
                    return Err("invalid_request".into());
                }
                names.push(name.to_owned());
            }
            names
        }
        Some(_) => return Err("invalid_request".into()),
    };
    let (start, end_opt): (u32, Option<u32>) = match object.get("frames") {
        None | Some(Value::Null) => (0, None),
        Some(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| "invalid_request".to_owned())?;
            if items.len() != 2 {
                return Err("invalid_request".into());
            }
            let start = items
                .first()
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "invalid_request".to_owned())?;
            let end = items
                .get(1)
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "invalid_request".to_owned())?;
            (start, Some(end))
        }
    };
    let end = end_opt.unwrap_or(u32::MAX);
    if end <= start {
        return Err("invalid_request".into());
    }
    Ok(JobSpec {
        profile,
        start,
        end,
        audio,
        outputs,
    })
}

fn progress(stage: &str, completed: u32, total: u32) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "progress {stage} {completed} {total}");
    let _ = stdout.flush();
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

fn is_flat(frame: &[u8]) -> bool {
    let (pixels, _) = frame.as_chunks::<4>();
    let Some(first) = pixels.first() else {
        return true;
    };
    pixels.iter().all(|pixel| pixel == first)
}

fn luma_variance(luma: &[u8]) -> f64 {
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

fn luma_mse(a: &[u8], b: &[u8]) -> Option<f64> {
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

fn mse_to_psnr(mse: f64) -> f64 {
    if mse <= 0.0 {
        100.0
    } else {
        10.0 * log10_approx(65_025.0 / mse)
    }
}

fn run_ffmpeg_stdout(ffmpeg: &str, args: &[String]) -> Result<Vec<u8>, String> {
    let output = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|_| "encode_failed".to_owned())?;
    if !output.status.success() {
        return Err("verify_failed".into());
    }
    Ok(output.stdout)
}

fn run_ffprobe(ffprobe: &str, args: &[String]) -> Result<String, String> {
    let output = Command::new(ffprobe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|_| "encode_failed".to_owned())?;
    if !output.status.success() {
        return Err("verify_failed".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn peak_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let value = rest
                .split_whitespace()
                .next()
                .and_then(|part| part.parse::<u64>().ok())
                .unwrap_or(0);
            return value;
        }
    }
    0
}

#[allow(
    clippy::too_many_arguments,
    reason = "one argument per job report field"
)]
fn report(
    profile: Profile,
    width: u32,
    height: u32,
    frames: u32,
    min_psnr: f64,
    audio_offset: Option<i64>,
    timings: &[u64; 4],
    peak: u64,
) -> Value {
    json!({
        "engineFingerprint": ENGINE_FINGERPRINT,
        "profile": match profile { Profile::Proof720 => "proof720", Profile::Delivery1080 => "delivery1080", Profile::Prepare => "prepare" },
        "width": width,
        "height": height,
        "frameCount": frames,
        "durationMs": (u64::from(frames) * 1000) / 30,
        "codec": "h264",
        "pixFmt": "yuv420p",
        "minPsnr": min_psnr,
        "audioOffsetSamples": audio_offset,
        "timingsMs": {
            "render": timings.first().copied().unwrap_or(0),
            "encode": timings.get(1).copied().unwrap_or(0),
            "verify": timings.get(2).copied().unwrap_or(0),
            "total": timings.get(3).copied().unwrap_or(0),
        },
        "peakRssKiB": peak,
        "verified": true,
    })
}

fn prepare_child(
    in_dir: &Path,
    out_dir: &Path,
    ffmpeg: &str,
    spec: &JobSpec,
) -> Result<(), String> {
    let _ = std::fs::create_dir_all(out_dir);
    if spec.outputs.iter().any(|name| name == "audio") {
        let source = in_dir.join("source");
        if !source.is_file() {
            return Err("render_input_unavailable".into());
        }
        let output = out_dir.join("audio.wav");
        let status = Command::new(ffmpeg)
            .args(audio_normalize_args(
                &source.to_string_lossy(),
                &output.to_string_lossy(),
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "encode_failed".to_owned())?;
        if !status.success() || !output.is_file() {
            return Err("encode_failed".into());
        }
    }
    let wants_poster = spec.outputs.iter().any(|name| name == "poster.png");
    let wants_stills = spec.outputs.iter().any(|name| name == "stills");
    if !wants_poster && !wants_stills {
        return Ok(());
    }
    let scene_raw = std::fs::read(in_dir.join("scene.json"))
        .map_err(|_| "render_input_unavailable".to_owned())?;
    let scene = validate_scene(&scene_raw, ValidateOptions { max_schema: 2 })
        .map_err(|_| "motion_invalid".to_owned())?;
    let fonts = Fonts::packaged();
    let film = Film::prepare(scene, &fonts).map_err(|err| err.code().to_owned())?;
    let stills_dir = out_dir.join("stills");
    std::fs::create_dir_all(&stills_dir).map_err(|_| "verify_failed".to_owned())?;
    let mut stills = Stills::new();
    for asset in &film.scene().assets {
        let source = in_dir.join("sources").join(&asset.id);
        if !source.is_file() {
            return Err("asset_unavailable".into());
        }
        let output = stills_dir.join(format!("{}.png", asset.id));
        let status = Command::new(ffmpeg)
            .args(still_normalize_args(
                &source.to_string_lossy(),
                &output.to_string_lossy(),
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "asset_unavailable".to_owned())?;
        if !status.success() {
            return Err("asset_unavailable".into());
        }
        let png = std::fs::read(&output).map_err(|_| "asset_unavailable".to_owned())?;
        stills
            .insert_png(&asset.id, &png, asset.width, asset.height)
            .map_err(|_| "asset_unavailable".to_owned())?;
    }
    if !wants_poster {
        return Ok(());
    }
    let (width, height) = Profile::Proof720
        .dimensions(
            film.scene().width.max(1) as u32,
            film.scene().height.max(1) as u32,
        )
        .ok_or_else(|| "render_input_unavailable".to_owned())?;
    let image = film
        .render(0, &stills, RenderTarget { width, height })
        .map_err(|err| err.code().to_owned())?;
    let size = tiny_skia::IntSize::from_wh(width, height)
        .ok_or_else(|| "invalid_render_target".to_owned())?;
    let pixmap =
        tiny_skia::Pixmap::from_vec(image.data, size).ok_or_else(|| "verify_failed".to_owned())?;
    let poster = pixmap
        .encode_png()
        .map_err(|_| "encode_failed".to_owned())?;
    std::fs::write(out_dir.join("poster.png"), poster).map_err(|_| "verify_failed".to_owned())?;
    Ok(())
}

fn render_child() -> Result<(), String> {
    let total_start = Instant::now();
    let in_dir = env_path("MOTION_RENDER_IN", "/in");
    let out_dir = env_path("MOTION_RENDER_OUT", "/out");
    let ffmpeg = env_string("MOTION_RENDER_FFMPEG", "ffmpeg");
    let ffprobe = env_string("MOTION_RENDER_FFPROBE", "ffprobe");
    let encoder = Encoder::parse(&env_string("MOTION_ENCODER", "libx264"))
        .ok_or_else(|| "encode_failed".to_owned())?;
    let threads = env_string("MOTION_RENDER_CPUS", "4")
        .parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| "encode_failed".to_owned())?;
    let job_raw = std::fs::read(in_dir.join("job.json"))
        .map_err(|_| "render_input_unavailable".to_owned())?;
    let spec = parse_job(&job_raw)?;
    let profile = spec.profile;
    let start = spec.start;
    let audio = spec.audio;
    if profile == Profile::Prepare {
        return prepare_child(&in_dir, &out_dir, &ffmpeg, &spec);
    }
    let scene_raw = std::fs::read(in_dir.join("scene.json"))
        .map_err(|_| "render_input_unavailable".to_owned())?;
    let scene = validate_scene(&scene_raw, ValidateOptions { max_schema: 2 })
        .map_err(|_| "motion_invalid".to_owned())?;
    let fonts = Fonts::packaged();
    let film = Film::prepare(scene, &fonts).map_err(|err| err.code().to_owned())?;
    let duration = film.duration_frames();
    let end = spec.end.min(duration);
    if end <= start {
        return Err("invalid_request".into());
    }
    let (width, height) = profile
        .dimensions(
            film.scene().width.max(1) as u32,
            film.scene().height.max(1) as u32,
        )
        .ok_or_else(|| "invalid_render_target".to_owned())?;
    let frames = end - start;
    let mut stills = Stills::new();
    for asset in &film.scene().assets {
        let still_path = in_dir.join("stills").join(format!("{}.png", asset.id));
        let png = std::fs::read(&still_path).map_err(|_| "asset_unavailable".to_owned())?;
        stills
            .insert_png(&asset.id, &png, asset.width, asset.height)
            .map_err(|_| "asset_unavailable".to_owned())?;
    }
    let output_path = out_dir.join("film.mp4");
    let audio_path = in_dir.join("audio.wav");
    let with_audio = audio && audio_path.is_file();
    if audio && !with_audio {
        return Err("render_input_unavailable".into());
    }
    let _ = std::fs::create_dir_all(&out_dir);
    progress("rendering", 0, frames);
    let args = ffmpeg_video_args(
        profile,
        width,
        height,
        frames,
        threads,
        with_audio,
        encoder,
        &audio_path.to_string_lossy(),
        &output_path.to_string_lossy(),
    );
    let render_start = Instant::now();
    let mut child = Command::new(&ffmpeg)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "encode_failed".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "encode_failed".to_owned())?;
    let target = RenderTarget { width, height };
    let mut engine_luma: Vec<Vec<u8>> = Vec::with_capacity(frames as usize);
    let mut engine_flat: Vec<bool> = Vec::with_capacity(frames as usize);
    let mut write_failed = false;
    for frame in start..end {
        let image = film
            .render(frame, &stills, target)
            .map_err(|err| err.code().to_owned())?;
        engine_luma.push(quarter_luma(&image.data, width, height));
        engine_flat.push(is_flat(&image.data));
        if stdin.write_all(&image.data).is_err() {
            write_failed = true;
            break;
        }
        let completed = frame - start + 1;
        if completed % 15 == 0 || completed == frames {
            progress("rendering", completed, frames);
        }
    }
    drop(stdin);
    let render_ms = u64::try_from(render_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    progress("encoding", frames, frames);
    let status = child.wait().map_err(|_| "encode_failed".to_owned())?;
    let encode_ms = u64::try_from(render_start.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .saturating_sub(render_ms);
    if write_failed || !status.success() {
        return Err("encode_failed".into());
    }
    progress("verifying", frames, frames);
    let verify_start = Instant::now();
    // Verify dimensions/pixel format with ffprobe.
    let probe = run_ffprobe(
        &ffprobe,
        &[
            "-v".into(),
            "error".into(),
            "-select_streams".into(),
            "v:0".into(),
            "-show_entries".into(),
            "stream=width,height,codec_name,pix_fmt".into(),
            "-of".into(),
            "json".into(),
            output_path.to_string_lossy().into_owned(),
        ],
    )?;
    let probe_json: Value = serde_json::from_str(&probe).map_err(|_| "verify_failed".to_owned())?;
    let stream = probe_json
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .ok_or_else(|| "verify_failed".to_owned())?;
    if stream.get("width").and_then(Value::as_u64) != Some(u64::from(width))
        || stream.get("height").and_then(Value::as_u64) != Some(u64::from(height))
        || stream.get("codec_name").and_then(Value::as_str) != Some("h264")
        || stream.get("pix_fmt").and_then(Value::as_str) != Some("yuv420p")
    {
        return Err("verify_failed".into());
    }
    // Optional audio stream presence check.
    let audio_probe = run_ffprobe(
        &ffprobe,
        &[
            "-v".into(),
            "error".into(),
            "-select_streams".into(),
            "a".into(),
            "-show_entries".into(),
            "stream=index".into(),
            "-of".into(),
            "csv=p=0".into(),
            output_path.to_string_lossy().into_owned(),
        ],
    )?;
    if !with_audio && !audio_probe.trim().is_empty() {
        return Err("verify_failed".into());
    }
    let decoded = run_ffmpeg_stdout(&ffmpeg, &decode_video_args(&output_path.to_string_lossy()))?;
    let frame_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    let expected = frame_bytes.saturating_mul(frames as usize);
    if decoded.len() != expected || frame_bytes == 0 {
        return Err("verify_failed".into());
    }
    let mut min_psnr = f64::INFINITY;
    for index in 0..frames as usize {
        let start_byte = index.saturating_mul(frame_bytes);
        let end_byte = start_byte.saturating_add(frame_bytes);
        let Some(frame_bytes_slice) = decoded.get(start_byte..end_byte) else {
            return Err("verify_failed".into());
        };
        let decoded_luma = quarter_luma(frame_bytes_slice, width, height);
        let Some(expected_luma) = engine_luma.get(index) else {
            return Err("verify_failed".into());
        };
        let Some(mse) = luma_mse(expected_luma, &decoded_luma) else {
            return Err("verify_failed".into());
        };
        if mse > profile.max_mse() {
            return Err("verify_failed".into());
        }
        let flat = engine_flat.get(index).copied().unwrap_or(true);
        if !flat && luma_variance(&decoded_luma) < 1.0 {
            return Err("verify_failed".into());
        }
        let psnr = mse_to_psnr(mse);
        if psnr < min_psnr {
            min_psnr = psnr;
        }
    }
    let mut audio_offset = None;
    if with_audio {
        let decoded_audio =
            run_ffmpeg_stdout(&ffmpeg, &decode_audio_args(&output_path.to_string_lossy()))?;
        let samples = decoded_audio.len() / 4;
        let expected_samples = (u64::from(frames) * 1_600) as usize;
        if samples.abs_diff(expected_samples) > 1_600 {
            return Err("verify_failed".into());
        }
        let reference =
            run_ffmpeg_stdout(&ffmpeg, &decode_audio_args(&audio_path.to_string_lossy()))?;
        let mono = |bytes: &[u8]| -> Vec<i32> {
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
        };
        let reference_mono = mono(&reference);
        let decoded_mono = mono(&decoded_audio);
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
            return Err("verify_failed".into());
        }
        audio_offset = Some(best_lag);
    }
    let verify_ms = u64::try_from(verify_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let total_ms = u64::try_from(total_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let report_value = report(
        profile,
        width,
        height,
        frames,
        if min_psnr.is_finite() {
            min_psnr
        } else {
            100.0
        },
        audio_offset,
        &[render_ms, encode_ms, verify_ms, total_ms],
        peak_rss_kib(),
    );
    let report_json = serde_json::to_string_pretty(&report_value).unwrap_or_default();
    let _ = std::fs::write(out_dir.join("report.json"), format!("{report_json}\n"));
    Ok(())
}

fn main() {
    let skip_selftest = std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1");
    if !skip_selftest && isolation_breached() {
        eprintln!("sandbox_unavailable");
        std::process::exit(3);
    }
    if let Err(code) = render_child() {
        eprintln!("{code}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SILENT_TEMPLATE: &str = "-hide_banner -nostdin -nostats -loglevel error -y \
        -f rawvideo -pix_fmt rgba -video_size {W}x{H} -framerate 30 -i pipe:0 \
        -map 0:v:0 \
        -vf scale=in_range=full:out_range=tv:out_color_matrix=bt709:flags=accurate_rnd+full_chroma_int,format=yuv420p \
        -c:v libx264 -preset {PRESET} -crf {CRF} -profile:v high -g 60 -keyint_min 60 -sc_threshold 0 -threads {THREADS} \
        -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv \
        -fps_mode cfr -r 30 -frames:v {N} \
        -map_metadata -1 -map_chapters -1 -fflags +bitexact -flags:v +bitexact \
        -movflags +faststart -f mp4 /out/film.mp4";

    const AUDIO_TEMPLATE: &str = "-hide_banner -nostdin -nostats -loglevel error -y \
        -f rawvideo -pix_fmt rgba -video_size {W}x{H} -framerate 30 -i pipe:0 -i /in/audio.wav \
        -map 0:v:0 -map 1:a:0 \
        -vf scale=in_range=full:out_range=tv:out_color_matrix=bt709:flags=accurate_rnd+full_chroma_int,format=yuv420p \
        -c:v libx264 -preset {PRESET} -crf {CRF} -profile:v high -g 60 -keyint_min 60 -sc_threshold 0 -threads {THREADS} \
        -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv \
        -fps_mode cfr -r 30 -frames:v {N} \
        -af apad=whole_len={SAMPLES},atrim=end_sample={SAMPLES} -c:a aac -b:a 192k -ar 48000 -ac 2 -flags:a +bitexact \
        -map_metadata -1 -map_chapters -1 -fflags +bitexact -flags:v +bitexact \
        -movflags +faststart -f mp4 /out/film.mp4";

    fn template_names(
        template: &str,
        width: &str,
        height: &str,
        preset: &str,
        crf: &str,
        threads: &str,
        frames: &str,
    ) -> Vec<String> {
        let samples = frames.parse::<u64>().unwrap_or(0) * 1_600;
        template
            .replace("{W}", width)
            .replace("{H}", height)
            .replace("{PRESET}", preset)
            .replace("{CRF}", crf)
            .replace("{THREADS}", threads)
            .replace("{N}", frames)
            .replace("{SAMPLES}", &samples.to_string())
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect()
    }

    #[test]
    fn ffmpeg_video_vectors_match_section_7_8_for_all_four_combinations() {
        for (profile, width, height, preset, crf) in [
            (Profile::Proof720, 1280, 720, "veryfast", "23"),
            (Profile::Delivery1080, 1920, 1080, "medium", "18"),
        ] {
            let silent = ffmpeg_video_args(
                profile,
                width,
                height,
                360,
                4,
                false,
                Encoder::X264,
                "/in/audio.wav",
                "/out/film.mp4",
            );
            assert_eq!(
                silent,
                template_names(
                    SILENT_TEMPLATE,
                    &width.to_string(),
                    &height.to_string(),
                    preset,
                    crf,
                    "4",
                    "360"
                ),
                "silent {profile:?}"
            );
            let audio = ffmpeg_video_args(
                profile,
                width,
                height,
                360,
                4,
                true,
                Encoder::X264,
                "/in/audio.wav",
                "/out/film.mp4",
            );
            assert_eq!(
                audio,
                template_names(
                    AUDIO_TEMPLATE,
                    &width.to_string(),
                    &height.to_string(),
                    preset,
                    crf,
                    "4",
                    "360"
                ),
                "audio {profile:?}"
            );
        }
        let openh264 = ffmpeg_video_args(
            Profile::Delivery1080,
            1920,
            1080,
            360,
            4,
            true,
            Encoder::OpenH264,
            "/in/audio.wav",
            "/out/film.mp4",
        );
        assert!(
            openh264
                .windows(2)
                .any(|pair| pair == ["-c:v", "libopenh264"])
        );
    }

    #[test]
    fn normalization_and_decode_vectors_match_sections_7_5_and_7_9() {
        assert_eq!(
            still_normalize_args("/in/source", "/out/still.png"),
            vec![
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-i",
                "/in/source",
                "-frames:v",
                "1",
                "-map_metadata",
                "-1",
                "-vf",
                "format=rgba",
                "-c:v",
                "png",
                "-f",
                "image2",
                "/out/still.png",
            ]
        );
        assert_eq!(
            audio_normalize_args("/in/source", "/out/audio.wav"),
            vec![
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-i",
                "/in/source",
                "-map",
                "0:a:0",
                "-ac",
                "2",
                "-ar",
                "48000",
                "-c:a",
                "pcm_s16le",
                "-map_metadata",
                "-1",
                "-f",
                "wav",
                "/out/audio.wav",
            ]
        );
        assert_eq!(
            decode_video_args("/out/film.mp4"),
            vec![
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-i",
                "/out/film.mp4",
                "-map",
                "0:v:0",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ]
        );
        assert_eq!(
            decode_audio_args("/out/film.mp4"),
            vec![
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-i",
                "/out/film.mp4",
                "-map",
                "0:a:0",
                "-f",
                "s16le",
                "-ac",
                "2",
                "-ar",
                "48000",
                "pipe:1",
            ]
        );
        assert_eq!(Profile::Proof720.dimensions(1920, 1080), Some((1280, 720)));
        assert_eq!(Profile::Proof720.dimensions(1080, 1920), Some((720, 1280)));
        assert_eq!(Profile::Proof720.dimensions(1080, 1080), Some((720, 720)));
        assert_eq!(
            Profile::Delivery1080.dimensions(1920, 1080),
            Some((1920, 1080))
        );
        assert_eq!(
            Profile::Delivery1080.dimensions(1080, 1920),
            Some((1080, 1920))
        );
        assert_eq!(
            Profile::Delivery1080.dimensions(1080, 1080),
            Some((1080, 1080))
        );
        assert_eq!(Profile::Delivery1080.dimensions(100, 100), None);
        assert_eq!(Profile::parse("prepare"), Some(Profile::Prepare));
    }
}
