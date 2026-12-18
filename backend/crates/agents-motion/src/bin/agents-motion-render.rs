//! Isolated render child of §7.6: renders a scene and pipes raw RGBA to ffmpeg.
//!
//! Fixed `ffmpeg` argument templates live in §7.8; no scene or request value reaches an
//! argument except the integer size, frame count, thread count and sample count.

#[path = "agents-motion-render/audio.rs"]
mod audio;
#[path = "agents-motion-render/metrics.rs"]
mod metrics;
#[path = "agents-motion-render/prepare.rs"]
mod prepare;
#[path = "agents-motion-render/report.rs"]
mod report;
#[path = "agents-motion-render/transfer.rs"]
mod transfer;

use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use agents_motion::frame_pool::{render_frames_ordered, render_workers};
use agents_motion::{Film, Fonts, RenderTarget, Stills, ValidateOptions, validate_scene};
use metrics::{is_flat, luma_mse, luma_variance, mse_to_psnr, quarter_luma};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    Proof720,
    Delivery1080,
    Prepare,
    Normalize,
}

impl Profile {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "proof720" => Some(Self::Proof720),
            "delivery1080" => Some(Self::Delivery1080),
            "prepare" => Some(Self::Prepare),
            "normalize" => Some(Self::Normalize),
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
            Self::Proof720 | Self::Prepare | Self::Normalize => "veryfast",
            Self::Delivery1080 => "medium",
        }
    }

    fn crf(self) -> &'static str {
        match self {
            Self::Proof720 | Self::Prepare | Self::Normalize => "23",
            Self::Delivery1080 => "18",
        }
    }

    fn max_mse(self) -> f64 {
        match self {
            Self::Proof720 | Self::Prepare | Self::Normalize => 25.886_918_765_241_163,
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

fn dns_probe_failed_closed(result: Option<bool>) -> bool {
    // A timeout, disconnect or panic is indeterminate and fails closed like a resolved name.
    result.unwrap_or(true)
}

fn isolation_breached() -> bool {
    let (sender, receiver) = std::sync::mpsc::channel::<bool>();
    let _ = std::thread::spawn(move || {
        let ok = std::net::ToSocketAddrs::to_socket_addrs(&("example.com", 80))
            .map(|mut iter| iter.next().is_some())
            .unwrap_or(false);
        let _ = sender.send(ok);
    });
    let dns_succeeded = dns_probe_failed_closed(
        receiver
            .recv_timeout(std::time::Duration::from_millis(700))
            .ok(),
    );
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
    frame: Option<u32>,
}

fn parse_job(raw: &[u8]) -> Result<JobSpec, String> {
    let value: Value = serde_json::from_slice(raw).map_err(|_| "invalid_request".to_owned())?;
    let object = value
        .as_object()
        .ok_or_else(|| "invalid_request".to_owned())?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "profile" | "frames" | "audio" | "outputs" | "frame"
        ) {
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
    let frame = match object.get("frame") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|frame| u32::try_from(frame).ok())
                .ok_or_else(|| "invalid_request".to_owned())?,
        ),
    };
    let frame_output = frame.map(|frame| format!("frame-{frame}.png"));
    let outputs = match object.get("outputs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let name = item.as_str().ok_or_else(|| "invalid_request".to_owned())?;
                let allowed = match profile {
                    Profile::Prepare => {
                        matches!(name, "poster.png" | "stills" | "audio")
                            || frame_output.as_deref() == Some(name)
                    }
                    Profile::Normalize => name == "normalized.png",
                    Profile::Proof720 | Profile::Delivery1080 => {
                        matches!(name, "film.mp4" | "report.json")
                    }
                };
                if !allowed || names.iter().any(|seen| seen == name) {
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
    if frame.is_some()
        != frame_output
            .as_deref()
            .is_some_and(|expected| outputs.iter().any(|name| name == expected))
        || (frame.is_some() && profile != Profile::Prepare)
    {
        return Err("invalid_request".into());
    }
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
        frame,
    })
}

fn progress(stage: &str, completed: u32, total: u32) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "progress {stage} {completed} {total}");
    let _ = stdout.flush();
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

fn stream_start_time(ffprobe: &str, path: &Path, select: &str) -> Result<Option<f64>, String> {
    let output = run_ffprobe(
        ffprobe,
        &[
            "-v".into(),
            "error".into(),
            "-select_streams".into(),
            select.into(),
            "-show_entries".into(),
            "stream=start_time".into(),
            "-of".into(),
            "default=nw=1:nk=1".into(),
            path.to_string_lossy().into_owned(),
        ],
    )?;
    let value = output.lines().next().map(str::trim).unwrap_or("");
    audio::parse_start(value).map_err(str::to_owned)
}

fn packet_start_time(ffprobe: &str, path: &Path, select: &str) -> Result<Option<f64>, String> {
    let output = run_ffprobe(
        ffprobe,
        &[
            "-v".into(),
            "error".into(),
            "-select_streams".into(),
            select.into(),
            "-show_entries".into(),
            "packet=pts_time".into(),
            "-of".into(),
            "default=nw=1:nk=1".into(),
            "-read_intervals".into(),
            "%+#1".into(),
            path.to_string_lossy().into_owned(),
        ],
    )?;
    let Some(value) = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "N/A")
    else {
        return Ok(None);
    };
    audio::parse_start(value).map_err(str::to_owned)
}

fn observed_audio_start(
    ffprobe: &str,
    path: &Path,
    select: &str,
    known_origin: Option<f64>,
) -> Result<Option<f64>, String> {
    let stream = stream_start_time(ffprobe, path, select)?;
    if stream.is_some() {
        return Ok(stream);
    }
    let packet = packet_start_time(ffprobe, path, select)?;
    Ok(audio::choose_observed_start(stream, packet, known_origin))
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

fn fail_child(child: &mut std::process::Child, code: &str) -> String {
    let _ = child.kill();
    let _ = child.wait();
    code.to_owned()
}

#[allow(
    clippy::too_many_arguments,
    reason = "one parameter per verified frame source and target size"
)]
fn decode_and_verify_video(
    ffmpeg: &str,
    output_path: &Path,
    width: u32,
    height: u32,
    frames: u32,
    profile: Profile,
    engine_luma: &[Vec<u8>],
    engine_flat: &[bool],
) -> Result<(f64, u32, u64), String> {
    let frame_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|value| value.checked_mul(4))
        .filter(|value| *value > 0)
        .ok_or_else(|| "verify_failed".to_owned())?;
    let mut child = Command::new(ffmpeg)
        .args(decode_video_args(&output_path.to_string_lossy()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "encode_failed".to_owned())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "verify_failed".to_owned())?;
    let mut buffer = vec![0_u8; frame_bytes];
    let mut decoded_frames = 0_u32;
    let mut decoded_bytes = 0_u64;
    let mut min_psnr = f64::INFINITY;
    loop {
        let mut filled = 0usize;
        while filled < frame_bytes {
            let Some(destination) = buffer.get_mut(filled..) else {
                return Err(fail_child(&mut child, "verify_failed"));
            };
            match stdout.read(destination) {
                Ok(0) => break,
                Ok(count) => filled = filled.saturating_add(count),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(fail_child(&mut child, "verify_failed")),
            }
        }
        if filled == 0 {
            break;
        }
        if filled != frame_bytes || decoded_frames >= frames {
            return Err(fail_child(&mut child, "verify_failed"));
        }
        let index = decoded_frames as usize;
        decoded_frames = decoded_frames.saturating_add(1);
        decoded_bytes = decoded_bytes.saturating_add(frame_bytes as u64);
        let decoded_luma = quarter_luma(&buffer, width, height);
        let Some(expected_luma) = engine_luma.get(index) else {
            return Err(fail_child(&mut child, "verify_failed"));
        };
        let Some(mse) = luma_mse(expected_luma, &decoded_luma) else {
            return Err(fail_child(&mut child, "verify_failed"));
        };
        if mse > profile.max_mse() {
            return Err(fail_child(&mut child, "verify_failed"));
        }
        let flat = engine_flat.get(index).copied().unwrap_or(true);
        if !flat && luma_variance(&decoded_luma) < 1.0 {
            return Err(fail_child(&mut child, "verify_failed"));
        }
        let psnr = mse_to_psnr(mse);
        if psnr < min_psnr {
            min_psnr = psnr;
        }
    }
    let mut extra = [0_u8; 1];
    let eof = loop {
        match stdout.read(&mut extra) {
            Ok(0) => break true,
            Ok(_) => break false,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(fail_child(&mut child, "verify_failed")),
        }
    };
    if !eof {
        return Err(fail_child(&mut child, "verify_failed"));
    }
    drop(stdout);
    let status = child.wait().map_err(|_| "encode_failed".to_owned())?;
    if !status.success() || decoded_frames != frames {
        return Err("verify_failed".into());
    }
    Ok((
        if min_psnr.is_finite() {
            min_psnr
        } else {
            100.0
        },
        decoded_frames,
        decoded_bytes,
    ))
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
        prepare::prepare_child(&in_dir, &out_dir, &ffmpeg, &spec)?;
        return transfer::emit_outputs(&out_dir, &spec);
    }
    if profile == Profile::Normalize {
        prepare::normalize_child(&in_dir, &out_dir, &ffmpeg, &spec)?;
        return transfer::emit_outputs(&out_dir, &spec);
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
    let workers = render_workers(usize::try_from(threads).unwrap_or(1));
    let mut engine_luma: Vec<Vec<u8>> = Vec::with_capacity(frames as usize);
    let mut engine_flat: Vec<bool> = Vec::with_capacity(frames as usize);
    let mut write_failed = false;
    render_frames_ordered(
        &film,
        &stills,
        target,
        start..end,
        workers,
        |_frame, image| {
            let luma = quarter_luma(&image.data, width, height);
            let flat = is_flat(&image.data);
            (image.data, luma, flat)
        },
        |frame, (data, luma, flat)| {
            if stdin.write_all(&data).is_err() {
                write_failed = true;
                return false;
            }
            engine_luma.push(luma);
            engine_flat.push(flat);
            let completed = frame - start + 1;
            if completed % 15 == 0 || completed == frames {
                progress("rendering", completed, frames);
            }
            true
        },
    )
    .map_err(|err| err.code().to_owned())?;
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
    // Every stream must be exactly the expected video (and optional audio), with no extras.
    let stream_probe = run_ffprobe(
        &ffprobe,
        &[
            "-v".into(),
            "error".into(),
            "-show_entries".into(),
            "stream=codec_type".into(),
            "-of".into(),
            "json".into(),
            output_path.to_string_lossy().into_owned(),
        ],
    )?;
    let stream_json: Value =
        serde_json::from_str(&stream_probe).map_err(|_| "verify_failed".to_owned())?;
    let streams = stream_json
        .get("streams")
        .and_then(Value::as_array)
        .ok_or_else(|| "verify_failed".to_owned())?;
    let video_streams = streams
        .iter()
        .filter(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
        .count();
    let audio_streams = streams
        .iter()
        .filter(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"))
        .count();
    let unexpected_streams = streams.len().saturating_sub(video_streams + audio_streams);
    let expected_audio_streams = usize::from(with_audio);
    if video_streams != 1 || audio_streams != expected_audio_streams || unexpected_streams != 0 {
        return Err("verify_failed".into());
    }
    let (min_psnr, decoded_frames, decoded_bytes) = decode_and_verify_video(
        &ffmpeg,
        &output_path,
        width,
        height,
        frames,
        profile,
        &engine_luma,
        &engine_flat,
    )?;
    let mut audio_offset = None;
    let mut decoded_audio_samples = None;
    if with_audio {
        let decoded_audio =
            run_ffmpeg_stdout(&ffmpeg, &decode_audio_args(&output_path.to_string_lossy()))?;
        let reference =
            run_ffmpeg_stdout(&ffmpeg, &decode_audio_args(&audio_path.to_string_lossy()))?;
        let (lag, samples) = audio::verify_audio_samples(&decoded_audio, &reference, frames)?;
        let best_lag = match lag {
            audio::AudioLag::Clear(value) => value,
            audio::AudioLag::Ambiguous => {
                let encoded_start = observed_audio_start(&ffprobe, &output_path, "a:0", None)?;
                let reference_start =
                    observed_audio_start(&ffprobe, &audio_path, "a:0", Some(0.0))?;
                if !audio::observed_timestamps_agree(encoded_start, reference_start) {
                    return Err("verify_failed".into());
                }
                0
            }
        };
        if !audio::lag_within_one_frame(best_lag) {
            return Err("verify_failed".into());
        }
        audio_offset = Some(best_lag);
        decoded_audio_samples = Some(samples);
    }
    let verify_ms = u64::try_from(verify_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let total_ms = u64::try_from(total_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let report_value = report::report(&report::ReportFacts {
        profile: match profile {
            Profile::Proof720 => "proof720",
            Profile::Delivery1080 => "delivery1080",
            Profile::Prepare => "prepare",
            Profile::Normalize => "normalize",
        },
        width,
        height,
        frames,
        min_psnr: if min_psnr.is_finite() {
            min_psnr
        } else {
            100.0
        },
        audio_offset,
        timings: [render_ms, encode_ms, verify_ms, total_ms],
        peak_rss_kib: peak_rss_kib(),
        decoded_frames,
        decoded_bytes,
        decoded_audio_samples,
        audio_stream_count: u32::try_from(audio_streams).unwrap_or(u32::MAX),
        unexpected_streams: u32::try_from(unexpected_streams).unwrap_or(u32::MAX),
        blank_frames: 0,
    });
    let report_json = serde_json::to_string_pretty(&report_value).unwrap_or_default();
    let _ = std::fs::write(out_dir.join("report.json"), format!("{report_json}\n"));
    transfer::emit_outputs(&out_dir, &spec)
}

fn main() {
    let skip_requested = std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1");
    // Production release binaries refuse the test-only skip override outright.
    if skip_requested && !cfg!(debug_assertions) {
        eprintln!("sandbox_unavailable");
        std::process::exit(3);
    }
    let skip_selftest = skip_requested && cfg!(debug_assertions);
    if !skip_selftest && isolation_breached() {
        eprintln!("sandbox_unavailable");
        std::process::exit(3);
    }
    if let Err(code) = transfer::require_out_boundary(&env_path("MOTION_RENDER_OUT", "/out")) {
        eprintln!("{code}");
        std::process::exit(3);
    }
    if let Err(code) = render_child() {
        eprintln!("{code}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "unit tests unwrap fixed job JSON fixtures"
    )]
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

    #[test]
    fn parse_job_allowlists_outputs_by_profile_and_rejects_duplicates() {
        let ok = parse_job(
            br#"{"profile":"proof720","frames":[0,1],"audio":false,"outputs":["film.mp4","report.json"]}"#,
        )
        .expect("export outputs allowed");
        assert_eq!(ok.outputs, ["film.mp4", "report.json"]);
        assert_eq!(
            parse_job(
                br#"{"profile":"proof720","frames":[0,1],"audio":false,"outputs":["film.mp4","poster.png"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        assert_eq!(
            parse_job(
                br#"{"profile":"prepare","frames":[0,1],"audio":false,"outputs":["poster.png","film.mp4"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        assert_eq!(
            parse_job(
                br#"{"profile":"prepare","frames":[0,1],"audio":false,"outputs":["poster.png","poster.png"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        let prepare = parse_job(
            br#"{"profile":"prepare","frames":[0,1],"audio":false,"outputs":["poster.png","stills"]}"#,
        )
        .expect("prepare outputs allowed");
        assert_eq!(prepare.profile, Profile::Prepare);
        let frame = parse_job(
            br#"{"profile":"prepare","frames":[0,1],"frame":72,"audio":false,"outputs":["frame-72.png"]}"#,
        )
        .expect("frame output allowed");
        assert_eq!(frame.frame, Some(72));
        assert_eq!(frame.outputs, ["frame-72.png"]);
        assert_eq!(
            parse_job(
                br#"{"profile":"prepare","frames":[0,1],"audio":false,"outputs":["frame-72.png"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        assert_eq!(
            parse_job(
                br#"{"profile":"prepare","frames":[0,1],"frame":72,"audio":false,"outputs":["frame-73.png"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        assert_eq!(
            parse_job(
                br#"{"profile":"prepare","frames":[0,1],"frame":72,"audio":false,"outputs":["frame.png"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        assert_eq!(
            parse_job(
                br#"{"profile":"prepare","frames":[0,1],"frame":72,"audio":false,"outputs":["frame-72.png","frame-73.png"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        assert_eq!(
            parse_job(
                br#"{"profile":"proof720","frames":[0,1],"frame":72,"audio":false,"outputs":["film.mp4"]}"#,
            )
            .err()
            .as_deref(),
            Some("invalid_request")
        );
        let normalize =
            parse_job(br#"{"profile":"normalize","audio":false,"outputs":["normalized.png"]}"#)
                .expect("normalize output allowed");
        assert_eq!(normalize.profile, Profile::Normalize);
        assert_eq!(normalize.outputs, ["normalized.png"]);
        assert_eq!(
            parse_job(br#"{"profile":"normalize","audio":false,"outputs":["poster.png"]}"#)
                .err()
                .as_deref(),
            Some("invalid_request")
        );
    }

    #[test]
    fn observed_audio_start_requires_packet_or_known_origin() -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt as _;
        let root =
            std::env::temp_dir().join(format!("motion-audio-start-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).map_err(|err| err.to_string())?;
        let probe = root.join("fake-ffprobe.sh");
        std::fs::write(
            &probe,
            "#!/bin/sh\nentry=\"\"; path=\"\"; prev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-show_entries\" ]; then entry=\"$a\"; fi\n  prev=\"$a\"; path=\"$a\"\ndone\ncase \"$path\" in\n  *video*) if [ \"$entry\" = \"stream=start_time\" ]; then printf 'N/A\\n'; else printf '0.000000\\n'; fi ;;\n  *bed*) if [ \"$entry\" = \"stream=start_time\" ]; then printf 'N/A\\n'; else printf '0.000000\\n'; fi ;;\n  *missing*) printf 'N/A\\n' ;;\n  *shifted*) if [ \"$entry\" = \"stream=start_time\" ]; then printf 'N/A\\n'; else printf '0.020000\\n'; fi ;;\n  *nan*) printf 'NaN\\n' ;;\n  *) printf 'N/A\\n' ;;\nesac\n",
        ).map_err(|err| err.to_string())?;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| err.to_string())?;
        let probe_text = probe.to_string_lossy().into_owned();
        let video = root.join("video.mp4");
        let bed = root.join("bed.wav");
        let missing = root.join("missing.wav");
        let shifted = root.join("shifted.wav");
        let nan = root.join("nan.mp4");
        for path in [&video, &bed, &missing, &shifted, &nan] {
            std::fs::write(path, b"x").map_err(|err| err.to_string())?;
        }
        let encoded = observed_audio_start(&probe_text, &video, "a:0", None)
            .map_err(|err| err.to_string())?;
        let reference = observed_audio_start(&probe_text, &bed, "a:0", Some(0.0))
            .map_err(|err| err.to_string())?;
        assert!(audio::observed_timestamps_agree(encoded, reference));
        assert_eq!(
            observed_audio_start(&probe_text, &missing, "a:0", None)
                .map_err(|err| err.to_string())?,
            None
        );
        assert_eq!(
            observed_audio_start(&probe_text, &missing, "a:0", Some(0.0))
                .map_err(|err| err.to_string())?,
            Some(0.0)
        );
        assert!(!audio::observed_timestamps_agree(None, Some(0.0)));
        assert!(!audio::observed_timestamps_agree(
            Some(0.0),
            observed_audio_start(&probe_text, &shifted, "a:0", Some(0.0))
                .map_err(|err| err.to_string())?
        ));
        assert!(observed_audio_start(&probe_text, &nan, "a:0", None).is_err());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn isolation_probe_timeout_and_disconnect_fail_closed() {
        assert!(dns_probe_failed_closed(None));
        assert!(dns_probe_failed_closed(Some(true)));
        assert!(!dns_probe_failed_closed(Some(false)));
    }
}
