//! Runs the isolated `agents-motion-render` child in `prepare` mode: normalize source assets to
//! canonical PNG and render the version poster inside the render boundary (§7.5, §7.6).
//!
//! The API server never rasterises the engine itself. When the hardened image/child is not
//! available the call fails closed with `sandbox_unavailable`; `MOTION_RENDER_SKIP_SELFTEST=1`
//! is the explicit existing development skip for the child's isolation self-test.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use tokio::process::Command;
use uuid::Uuid;

pub(crate) struct PreparedArtifacts {
    pub poster: Vec<u8>,
    pub stills: Vec<NormalizedStill>,
}

pub(crate) struct NormalizedStill {
    pub asset_id: String,
    pub png: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct RenderFailure {
    pub code: &'static str,
}

impl RenderFailure {
    fn new(code: &'static str) -> Self {
        Self { code }
    }
}

pub(crate) fn child_code(stderr: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(stderr);
    let first = text.lines().next().unwrap_or("").trim();
    match first {
        "asset_unavailable" => "asset_unavailable",
        "font_unavailable" => "font_unavailable",
        "encode_failed" => "encode_failed",
        "render_input_unavailable" => "render_input_unavailable",
        "invalid_request" => "invalid_request",
        "verify_failed" => "verify_failed",
        "timeout" => "timeout",
        _ => "internal",
    }
}

pub(crate) fn env_string(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

pub(crate) fn timeout_duration() -> Duration {
    let millis = std::env::var("MOTION_RENDER_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(600_000);
    Duration::from_millis(millis)
}

fn has_digest(image: &str) -> bool {
    image.split_once("@sha256:").is_some_and(|(_, digest)| {
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn direct_child_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MOTION_RENDER_BIN").map(PathBuf::from) {
        return path.is_file().then_some(path);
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
    candidates.into_iter().find(|candidate| candidate.is_file())
}

pub(crate) fn set_permissions(path: &Path, mode: u32) {
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

fn prepare_input(
    root: &Path,
    scene_bytes: &[u8],
    assets: &[(String, Vec<u8>)],
) -> Result<(PathBuf, PathBuf), RenderFailure> {
    let in_dir = root.join("in");
    let out_dir = root.join("out");
    let sources = in_dir.join("sources");
    std::fs::create_dir_all(&sources).map_err(|_| RenderFailure::new("internal"))?;
    std::fs::create_dir_all(out_dir.join("stills")).map_err(|_| RenderFailure::new("internal"))?;
    std::fs::write(in_dir.join("scene.json"), scene_bytes)
        .map_err(|_| RenderFailure::new("internal"))?;
    for (asset_id, bytes) in assets {
        std::fs::write(sources.join(asset_id), bytes)
            .map_err(|_| RenderFailure::new("internal"))?;
    }
    let job = json!({
        "profile": "prepare",
        "frames": [0, 1],
        "audio": false,
        "outputs": ["poster.png", "stills"],
    });
    std::fs::write(in_dir.join("job.json"), job.to_string())
        .map_err(|_| RenderFailure::new("internal"))?;
    set_permissions(root, 0o755);
    set_permissions(&in_dir, 0o755);
    set_permissions(&sources, 0o755);
    set_permissions(&out_dir, 0o777);
    set_permissions(&out_dir.join("stills"), 0o777);
    Ok((in_dir, out_dir))
}

async fn run_child(mut command: Command, timeout: Duration) -> Result<(), RenderFailure> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return Err(RenderFailure::new("sandbox_unavailable")),
        Err(_) => return Err(RenderFailure::new("timeout")),
    };
    if output.status.success() {
        return Ok(());
    }
    let code = output.status.code().unwrap_or(-1);
    if code == 3 {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
    Err(RenderFailure::new(child_code(&output.stderr)))
}

fn docker_bin() -> String {
    env_string("RANTAI_SANDBOX_DOCKER_BIN", "docker")
}

/// Builds the isolated render child command, either inside the digest-pinned hardened image or
/// through the explicit development/test binary override. Production refuses anything else.
pub(crate) fn render_command(in_dir: &Path, out_dir: &Path) -> Result<Command, RenderFailure> {
    let image = std::env::var("MOTION_RENDER_IMAGE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(image) = image {
        if !has_digest(&image) {
            return Err(RenderFailure::new("sandbox_unavailable"));
        }
        let cpus = env_string("MOTION_RENDER_CPUS", "4");
        let memory_mib = env_string("MOTION_RENDER_MEMORY_MIB", "6144");
        let mut command = Command::new(docker_bin());
        command
            .args([
                "run",
                "--rm",
                "--network=none",
                "--read-only",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--pids-limit=256",
                "--user=65534:65534",
                "--tmpfs=/work:rw,nosuid,size=2g",
            ])
            .arg(format!("--memory={memory_mib}m"))
            .arg(format!("--cpus={cpus}"))
            .arg("-v")
            .arg(format!("{}:/in:ro", in_dir.display()))
            .arg("-v")
            .arg(format!("{}:/out:rw", out_dir.display()))
            .arg("-e")
            .arg("MOTION_RENDER_IN=/in")
            .arg("-e")
            .arg("MOTION_RENDER_OUT=/out")
            .arg("-e")
            .arg(format!(
                "MOTION_RENDER_FFMPEG={}",
                env_string("MOTION_RENDER_FFMPEG", "ffmpeg")
            ))
            .arg("-e")
            .arg(format!(
                "MOTION_RENDER_FFPROBE={}",
                env_string("MOTION_RENDER_FFPROBE", "ffprobe")
            ))
            .arg("-e")
            .arg(format!("MOTION_RENDER_CPUS={cpus}"))
            .arg("-e")
            .arg(format!(
                "MOTION_ENCODER={}",
                env_string("MOTION_ENCODER", "libx264")
            ));
        if std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1") {
            command.arg("-e").arg("MOTION_RENDER_SKIP_SELFTEST=1");
        }
        command.arg(image);
        return Ok(command);
    }
    // Production must use the hardened digest-pinned image. A direct child is only the explicit
    // development/test path (`MOTION_RENDER_BIN` or `MOTION_RENDER_SKIP_SELFTEST=1`).
    let explicit_bin = std::env::var("MOTION_RENDER_BIN")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let skip_selftest = std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1");
    if !explicit_bin && !skip_selftest {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
    let binary = direct_child_binary().ok_or_else(|| RenderFailure::new("sandbox_unavailable"))?;
    let mut command = Command::new(binary);
    command
        .env("MOTION_RENDER_IN", in_dir)
        .env("MOTION_RENDER_OUT", out_dir)
        .env(
            "MOTION_RENDER_FFMPEG",
            env_string("MOTION_RENDER_FFMPEG", "ffmpeg"),
        )
        .env(
            "MOTION_RENDER_FFPROBE",
            env_string("MOTION_RENDER_FFPROBE", "ffprobe"),
        )
        .env("MOTION_RENDER_CPUS", env_string("MOTION_RENDER_CPUS", "4"))
        .env("MOTION_ENCODER", env_string("MOTION_ENCODER", "libx264"));
    if skip_selftest {
        command.env("MOTION_RENDER_SKIP_SELFTEST", "1");
    }
    Ok(command)
}

pub(crate) fn read_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, RenderFailure> {
    let metadata = std::fs::metadata(path).map_err(|_| RenderFailure::new("verify_failed"))?;
    let len = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    if len == 0 || len > max_bytes {
        return Err(RenderFailure::new("verify_failed"));
    }
    std::fs::read(path).map_err(|_| RenderFailure::new("verify_failed"))
}

/// Runs one `prepare` child job and returns the poster plus every normalized still.
pub(crate) async fn render_prepare(
    scene_bytes: &[u8],
    assets: &[(String, Vec<u8>)],
) -> Result<PreparedArtifacts, RenderFailure> {
    const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
    let root = std::env::temp_dir().join(format!("rantai-motion-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).map_err(|_| RenderFailure::new("internal"))?;
    let result = async {
        let (in_dir, out_dir) = prepare_input(&root, scene_bytes, assets)?;
        let timeout = timeout_duration();
        let command = render_command(&in_dir, &out_dir)?;
        run_child(command, timeout).await?;
        let poster = read_bounded(&out_dir.join("poster.png"), MAX_OUTPUT_BYTES)?;
        let mut stills = Vec::with_capacity(assets.len());
        for (asset_id, _) in assets {
            let png = read_bounded(
                &out_dir.join("stills").join(format!("{asset_id}.png")),
                MAX_OUTPUT_BYTES,
            )?;
            stills.push(NormalizedStill {
                asset_id: asset_id.clone(),
                png,
            });
        }
        Ok(PreparedArtifacts { poster, stills })
    }
    .await;
    let _ = std::fs::remove_dir_all(&root);
    result
}

/// Runs the isolated prepare child to normalize one raw audio bed to 48 kHz stereo PCM WAV
/// (§7.5). The render child then receives the normalized bytes at its fixed `/in/audio.wav` path.
pub(crate) async fn render_audio_normalize(
    scene_bytes: &[u8],
    audio_bytes: &[u8],
) -> Result<Vec<u8>, RenderFailure> {
    const MAX_AUDIO_BYTES: usize = 256 * 1024 * 1024;
    let root =
        std::env::temp_dir().join(format!("rantai-motion-audio-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).map_err(|_| RenderFailure::new("internal"))?;
    let result = async {
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        std::fs::create_dir_all(&in_dir).map_err(|_| RenderFailure::new("internal"))?;
        std::fs::create_dir_all(&out_dir).map_err(|_| RenderFailure::new("internal"))?;
        std::fs::write(in_dir.join("scene.json"), scene_bytes)
            .map_err(|_| RenderFailure::new("internal"))?;
        std::fs::write(in_dir.join("source"), audio_bytes)
            .map_err(|_| RenderFailure::new("internal"))?;
        let job = json!({
            "profile": "prepare",
            "frames": [0, 1],
            "audio": true,
            "outputs": ["audio"],
        });
        std::fs::write(in_dir.join("job.json"), job.to_string())
            .map_err(|_| RenderFailure::new("internal"))?;
        set_permissions(&root, 0o755);
        set_permissions(&in_dir, 0o755);
        set_permissions(&out_dir, 0o777);
        let command = render_command(&in_dir, &out_dir)?;
        run_child(command, timeout_duration()).await?;
        read_bounded(&out_dir.join("audio.wav"), MAX_AUDIO_BYTES)
    }
    .await;
    let _ = std::fs::remove_dir_all(&root);
    result
}
