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

use agents_sandbox::motion_boundary::{
    MotionRenderBoundary, container_name, docker_remove_args, is_digest_pinned,
    motion_limits_from_env,
};
use serde_json::json;
use tokio::process::Command;
use uuid::Uuid;

/// Bound on `docker rm -f` after a timeout or cancellation so a stuck daemon cannot hold a worker.
pub(crate) const CONTAINER_REMOVE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct RenderCommand {
    pub(crate) command: Command,
    docker_bin: Option<String>,
    container_name: Option<String>,
}

impl RenderCommand {
    pub(crate) async fn remove_container(&self) {
        let (Some(docker), Some(name)) =
            (self.docker_bin.as_deref(), self.container_name.as_deref())
        else {
            return;
        };
        remove_container_with_timeout(docker, name, CONTAINER_REMOVE_TIMEOUT).await;
    }
}

async fn remove_container_with_timeout(docker_bin: &str, name: &str, timeout: Duration) {
    let mut command = Command::new(docker_bin);
    command
        .args(docker_remove_args(name))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let _ = tokio::time::timeout(timeout, command.status()).await;
}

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

async fn run_child(mut render: RenderCommand, timeout: Duration) -> Result<(), RenderFailure> {
    render
        .command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(timeout, render.command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return Err(RenderFailure::new("sandbox_unavailable")),
        Err(_) => {
            render.remove_container().await;
            return Err(RenderFailure::new("timeout"));
        }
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
pub(crate) fn render_command(
    in_dir: &Path,
    out_dir: &Path,
    job_id: &str,
    attempt: i32,
) -> Result<RenderCommand, RenderFailure> {
    let image = std::env::var("MOTION_RENDER_IMAGE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(image) = image {
        if !is_digest_pinned(&image) {
            return Err(RenderFailure::new("sandbox_unavailable"));
        }
        let (cpus, memory_mib) = motion_limits_from_env();
        let mut env = vec![
            (
                "MOTION_RENDER_FFMPEG",
                env_string("MOTION_RENDER_FFMPEG", "ffmpeg"),
            ),
            (
                "MOTION_RENDER_FFPROBE",
                env_string("MOTION_RENDER_FFPROBE", "ffprobe"),
            ),
            ("MOTION_RENDER_CPUS", cpus.clone()),
            ("MOTION_ENCODER", env_string("MOTION_ENCODER", "libx264")),
        ];
        if std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1") {
            env.push(("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()));
        }
        let name = container_name(job_id, attempt);
        let docker = docker_bin();
        let mut command = Command::new(&docker);
        command.args(
            MotionRenderBoundary {
                name: &name,
                image: &image,
                in_dir,
                out_dir,
                cpus: &cpus,
                memory_mib: &memory_mib,
                env: &env,
            }
            .docker_args(),
        );
        return Ok(RenderCommand {
            command,
            docker_bin: Some(docker),
            container_name: Some(name),
        });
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
    Ok(RenderCommand {
        command,
        docker_bin: None,
        container_name: None,
    })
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
    job_id: &str,
    attempt: i32,
) -> Result<PreparedArtifacts, RenderFailure> {
    const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
    let root = std::env::temp_dir().join(format!("rantai-motion-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&root).map_err(|_| RenderFailure::new("internal"))?;
    let result = async {
        let (in_dir, out_dir) = prepare_input(&root, scene_bytes, assets)?;
        let timeout = timeout_duration();
        let command = render_command(&in_dir, &out_dir, job_id, attempt)?;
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
    job_id: &str,
    attempt: i32,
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
        let command = render_command(&in_dir, &out_dir, job_id, attempt)?;
        run_child(command, timeout_duration()).await?;
        read_bounded(&out_dir.join("audio.wav"), MAX_AUDIO_BYTES)
    }
    .await;
    let _ = std::fs::remove_dir_all(&root);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn timeout_kill_path_runs_docker_rm_force_for_container_name() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rantai-motion-kill-test-{}",
            Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&root)?;
        let fake = root.join("fake-docker");
        let log_path = root.join("calls.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  run) exec sleep 10 ;;\n  rm) exit 0 ;;\nesac\n",
            log_path.display()
        );
        std::fs::write(&fake, script)?;
        set_permissions(&fake, 0o755);
        let name = container_name("Job_42/Test", 2);
        let mut command = Command::new(&fake);
        command.args(["run", "--name", &name]);
        let render = RenderCommand {
            command,
            docker_bin: Some(fake.to_string_lossy().into_owned()),
            container_name: Some(name.clone()),
        };
        let failure = run_child(render, Duration::from_millis(100))
            .await
            .err()
            .map(|failure| failure.code);
        assert_eq!(failure, Some("timeout"));
        let log = std::fs::read_to_string(&log_path)?;
        let mut lines = log.lines();
        assert_eq!(
            lines.next().map(str::to_owned),
            Some(format!("run --name {name}")),
            "run invocation"
        );
        assert_eq!(
            lines.next().map(str::to_owned),
            Some(format!("rm -f {name}")),
            "timeout must force-remove the named container"
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn remove_container_is_bounded() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rantai-motion-remove-test-{}",
            Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&root)?;
        let fake = root.join("slow-docker");
        std::fs::write(&fake, "#!/bin/sh\nexec sleep 10\n")?;
        set_permissions(&fake, 0o755);
        let started = Instant::now();
        remove_container_with_timeout(
            &fake.to_string_lossy(),
            "motion-render-job-1",
            Duration::from_millis(100),
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "container removal must be bounded"
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
