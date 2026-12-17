//! Runs the isolated `agents-motion-render` child in `prepare` mode: normalize source assets to
//! canonical PNG and render the version poster inside the render boundary (§7.5, §7.6).
//!
//! Production builds require a digest-pinned image resolved by engine fingerprint. Direct host
//! child and self-test skip modes exist only in debug builds (`cfg(debug_assertions)`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agents_motion::ENGINE_FINGERPRINT;
use agents_sandbox::motion_boundary::{
    MOTION_OUTPUT_QUOTA_BYTES, MotionRenderBoundary, RenderImageMap, check_output_quota,
    container_name, docker_remove_args, is_digest_pinned, motion_limits_from_env,
    prepare_private_dir, prepare_private_root, read_bounded_private, render_identity,
    render_image_map_from_env, validate_private_output_dir, write_input_file,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use super::export_claim::{AttemptControl, AttemptPoll};

/// Bound on `docker rm -f` after a timeout or cancellation so a stuck daemon cannot hold a worker.
pub(crate) const CONTAINER_REMOVE_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(debug_assertions)]
const DEV_RENDER_MODES: bool = true;
#[cfg(not(debug_assertions))]
const DEV_RENDER_MODES: bool = false;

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

fn resolve_image_for_fingerprint(
    engine_fingerprint: &str,
    map: Option<RenderImageMap>,
    legacy_image: Option<String>,
) -> Result<Option<String>, RenderFailure> {
    if let Some(map) = map {
        return map
            .resolve(engine_fingerprint)
            .map(|image| Some(image.to_owned()))
            .ok_or_else(|| RenderFailure::new("sandbox_unavailable"));
    }
    if engine_fingerprint != ENGINE_FINGERPRINT {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
    Ok(legacy_image
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty()))
}

fn configured_image(engine_fingerprint: &str) -> Result<Option<String>, RenderFailure> {
    let map = render_image_map_from_env().map_err(|_| RenderFailure::new("sandbox_unavailable"))?;
    let legacy = std::env::var("MOTION_RENDER_IMAGE").ok();
    resolve_image_for_fingerprint(engine_fingerprint, map, legacy)
}

/// Whether this worker configuration can currently route `engine_fingerprint` to a renderer, plus
/// a stable key for that availability. Mirrors [`render_command`] without starting a container.
pub(crate) fn renderer_availability(engine_fingerprint: &str) -> (bool, String) {
    match render_image_map_from_env() {
        Ok(Some(map)) => match map.resolve(engine_fingerprint) {
            Some(image) if is_digest_pinned(image) => (true, format!("image:{image}")),
            _ => (false, format!("absent:{engine_fingerprint}")),
        },
        Err(_) => (false, "invalid-map".to_owned()),
        Ok(None) => {
            if engine_fingerprint != ENGINE_FINGERPRINT {
                return (false, format!("absent:{engine_fingerprint}"));
            }
            if let Some(image) = std::env::var("MOTION_RENDER_IMAGE")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
            {
                return if is_digest_pinned(&image) {
                    (true, format!("legacy:{image}"))
                } else {
                    (false, "invalid-legacy-image".to_owned())
                };
            }
            if DEV_RENDER_MODES {
                let explicit_bin = std::env::var("MOTION_RENDER_BIN")
                    .ok()
                    .is_some_and(|value| !value.trim().is_empty());
                let skip_selftest =
                    std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1");
                if (explicit_bin || skip_selftest) && direct_child_binary().is_some() {
                    return (true, "direct".to_owned());
                }
            }
            (false, format!("absent:{engine_fingerprint}"))
        }
    }
}

fn prepare_input(
    root: &Path,
    scene_bytes: &[u8],
    assets: &[(String, Vec<u8>)],
) -> Result<(PathBuf, PathBuf), RenderFailure> {
    prepare_private_root(root).map_err(|_| RenderFailure::new("internal"))?;
    let in_dir = root.join("in");
    let out_dir = root.join("out");
    let sources = in_dir.join("sources");
    prepare_private_dir(&in_dir).map_err(|_| RenderFailure::new("internal"))?;
    prepare_private_dir(&out_dir).map_err(|_| RenderFailure::new("internal"))?;
    prepare_private_dir(&sources).map_err(|_| RenderFailure::new("internal"))?;
    write_input_file(&in_dir.join("scene.json"), scene_bytes)
        .map_err(|_| RenderFailure::new("internal"))?;
    for (asset_id, bytes) in assets {
        write_input_file(&sources.join(asset_id), bytes)
            .map_err(|_| RenderFailure::new("internal"))?;
    }
    let job = json!({
        "profile": "prepare",
        "frames": [0, 1],
        "audio": false,
        "outputs": ["poster.png", "stills"],
    });
    write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())
        .map_err(|_| RenderFailure::new("internal"))?;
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
    if code == 3 || code == 125 {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
    Err(RenderFailure::new(child_code(&output.stderr)))
}

async fn kill_isolated(render: &mut RenderCommand, child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
    render.remove_container().await;
}

async fn run_child_controlled(
    mut render: RenderCommand,
    control: &AttemptControl<'_>,
) -> Result<(), RenderFailure> {
    render
        .command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match render.command.spawn() {
        Ok(child) => child,
        Err(_) => return Err(RenderFailure::new("sandbox_unavailable")),
    };
    let stderr = child.stderr.take();
    let stderr_task = stderr.map(|stderr| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut collected = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if collected.len() < 4_096 {
                    collected.push_str(&line);
                    collected.push('\n');
                }
            }
            collected
        })
    });
    let mut interval = tokio::time::interval(Duration::from_millis(
        super::export::EXPORT_HEARTBEAT_INTERVAL_MS,
    ));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let deadline = tokio::time::sleep_until(control.deadline);
    tokio::pin!(deadline);
    let outcome = loop {
        tokio::select! {
            waited = child.wait() => {
                let status = match waited {
                    Ok(status) => Some((status.success(), status.code().unwrap_or(-1))),
                    Err(_) => Some((false, -1)),
                };
                break Ok(status);
            }
            _ = interval.tick() => {
                match control.poll().await {
                    Ok(AttemptPoll::Live) => {}
                    Ok(AttemptPoll::CancelledOrLost) => {
                        kill_isolated(&mut render, &mut child).await;
                        break Err(RenderFailure::new("cancelled"));
                    }
                    Ok(AttemptPoll::TimedOut) => {
                        kill_isolated(&mut render, &mut child).await;
                        break Err(RenderFailure::new("timeout"));
                    }
                    Err(_) => {
                        kill_isolated(&mut render, &mut child).await;
                        break Err(RenderFailure::new("internal"));
                    }
                }
            }
            () = &mut deadline => {
                kill_isolated(&mut render, &mut child).await;
                break Err(RenderFailure::new("timeout"));
            }
        }
    };
    let stderr = match stderr_task {
        Some(task) => tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    };
    let Some((success, code)) = outcome? else {
        return Err(RenderFailure::new("internal"));
    };
    if success {
        return Ok(());
    }
    if code == 3 || code == 125 {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
    Err(RenderFailure::new(child_code(stderr.as_bytes())))
}

fn docker_bin() -> String {
    env_string("RANTAI_SANDBOX_DOCKER_BIN", "docker")
}

/// Builds the isolated render child command, either inside the retained digest-pinned image for
/// `engine_fingerprint` or through a debug-only development binary override.
pub(crate) fn render_command(
    in_dir: &Path,
    out_dir: &Path,
    job_id: &str,
    attempt: i32,
    engine_fingerprint: &str,
) -> Result<RenderCommand, RenderFailure> {
    validate_private_output_dir(out_dir).map_err(|_| RenderFailure::new("sandbox_unavailable"))?;
    let image = configured_image(engine_fingerprint)?;
    if let Some(image) = image {
        if !is_digest_pinned(&image) {
            return Err(RenderFailure::new("sandbox_unavailable"));
        }
        let (uid, gid) = render_identity();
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
        if DEV_RENDER_MODES
            && std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1")
        {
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
                uid,
                gid,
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
    if !DEV_RENDER_MODES {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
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
    read_bounded_private(path, max_bytes).map_err(|_| RenderFailure::new("verify_failed"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputKind {
    File,
    Dir,
}

fn list_output_entries(dir: &Path) -> Result<BTreeMap<String, OutputKind>, RenderFailure> {
    let mut entries = BTreeMap::new();
    let iter = std::fs::read_dir(dir).map_err(|_| RenderFailure::new("verify_failed"))?;
    for entry in iter {
        let entry = entry.map_err(|_| RenderFailure::new("verify_failed"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| RenderFailure::new("verify_failed"))?;
        let kind = if entry
            .file_type()
            .map_err(|_| RenderFailure::new("verify_failed"))?
            .is_file()
        {
            OutputKind::File
        } else if entry
            .file_type()
            .map_err(|_| RenderFailure::new("verify_failed"))?
            .is_dir()
        {
            OutputKind::Dir
        } else {
            return Err(RenderFailure::new("verify_failed"));
        };
        entries.insert(name, kind);
    }
    Ok(entries)
}

fn verify_prepare_outputs(
    out_dir: &Path,
    assets: &[(String, Vec<u8>)],
) -> Result<(), RenderFailure> {
    check_output_quota(out_dir, MOTION_OUTPUT_QUOTA_BYTES)
        .map_err(|_| RenderFailure::new("verify_failed"))?;
    let entries = list_output_entries(out_dir)?;
    let mut expected = BTreeMap::new();
    expected.insert("poster.png".to_owned(), OutputKind::File);
    expected.insert("stills".to_owned(), OutputKind::Dir);
    if entries != expected {
        return Err(RenderFailure::new("verify_failed"));
    }
    let still_entries = list_output_entries(&out_dir.join("stills"))?;
    let mut expected_stills = BTreeMap::new();
    for (asset_id, _) in assets {
        expected_stills.insert(format!("{asset_id}.png"), OutputKind::File);
    }
    if still_entries != expected_stills {
        return Err(RenderFailure::new("verify_failed"));
    }
    Ok(())
}

/// Runs one `prepare` child job and returns the poster plus every normalized still.
pub(crate) async fn render_prepare(
    scene_bytes: &[u8],
    assets: &[(String, Vec<u8>)],
    job_id: &str,
    attempt: i32,
    engine_fingerprint: &str,
) -> Result<PreparedArtifacts, RenderFailure> {
    const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
    let root = std::env::temp_dir().join(format!("rantai-motion-{}", Uuid::now_v7().simple()));
    let result = async {
        let (in_dir, out_dir) = prepare_input(&root, scene_bytes, assets)?;
        let timeout = timeout_duration();
        let command = render_command(&in_dir, &out_dir, job_id, attempt, engine_fingerprint)?;
        run_child(command, timeout).await?;
        verify_prepare_outputs(&out_dir, assets)?;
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
    engine_fingerprint: &str,
    control: &AttemptControl<'_>,
) -> Result<Vec<u8>, RenderFailure> {
    const MAX_AUDIO_BYTES: usize = 256 * 1024 * 1024;
    let root =
        std::env::temp_dir().join(format!("rantai-motion-audio-{}", Uuid::now_v7().simple()));
    let result = async {
        prepare_private_root(&root).map_err(|_| RenderFailure::new("internal"))?;
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        prepare_private_dir(&in_dir).map_err(|_| RenderFailure::new("internal"))?;
        prepare_private_dir(&out_dir).map_err(|_| RenderFailure::new("internal"))?;
        write_input_file(&in_dir.join("scene.json"), scene_bytes)
            .map_err(|_| RenderFailure::new("internal"))?;
        write_input_file(&in_dir.join("source"), audio_bytes)
            .map_err(|_| RenderFailure::new("internal"))?;
        let job = json!({
            "profile": "prepare",
            "frames": [0, 1],
            "audio": true,
            "outputs": ["audio"],
        });
        write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())
            .map_err(|_| RenderFailure::new("internal"))?;
        let command = render_command(&in_dir, &out_dir, job_id, attempt, engine_fingerprint)?;
        run_child_controlled(command, control).await?;
        check_output_quota(&out_dir, MOTION_OUTPUT_QUOTA_BYTES)
            .map_err(|_| RenderFailure::new("verify_failed"))?;
        let entries = list_output_entries(&out_dir)?;
        let mut expected = BTreeMap::new();
        expected.insert("audio.wav".to_owned(), OutputKind::File);
        if entries != expected {
            return Err(RenderFailure::new("verify_failed"));
        }
        read_bounded(&out_dir.join("audio.wav"), MAX_AUDIO_BYTES)
    }
    .await;
    let _ = std::fs::remove_dir_all(&root);
    result
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "test assertions unwrap fixed local filesystem fixtures"
    )]
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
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
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))?;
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
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))?;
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

    #[test]
    fn image_config_resolves_per_fingerprint_and_refuses_unknown() {
        let n = format!("motion-engine/{}", "n");
        let map = RenderImageMap::parse(&format!(
            r#"{{"{n}":"repo/render@sha256:{}","motion-engine/n+1":"repo/render@sha256:{}"}}"#,
            "a".repeat(64),
            "b".repeat(64)
        ))
        .expect("valid multi-fingerprint map");
        let n_image = resolve_image_for_fingerprint(&n, Some(map.clone()), None)
            .expect("configured fingerprint resolves");
        assert_eq!(
            n_image.as_deref(),
            Some(format!("repo/render@sha256:{}", "a".repeat(64)).as_str())
        );
        assert_eq!(
            resolve_image_for_fingerprint("motion-engine/n+1", Some(map.clone()), None)
                .expect("next fingerprint resolves")
                .as_deref(),
            Some(format!("repo/render@sha256:{}", "b".repeat(64)).as_str())
        );
        assert_eq!(
            resolve_image_for_fingerprint("motion-engine/unknown", Some(map), None)
                .err()
                .map(|failure| failure.code),
            Some("sandbox_unavailable")
        );
        let legacy = Some(format!("repo/legacy@sha256:{}", "c".repeat(64)));
        assert_eq!(
            resolve_image_for_fingerprint("motion-engine/old", None, legacy.clone())
                .err()
                .map(|failure| failure.code),
            Some("sandbox_unavailable")
        );
        assert!(
            resolve_image_for_fingerprint(ENGINE_FINGERPRINT, None, legacy)
                .ok()
                .flatten()
                .is_some()
        );
    }

    #[tokio::test]
    async fn prepare_output_allowlist_rejects_extra_and_symlink_entries() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rantai-prepare-allowlist-test-{}",
            Uuid::now_v7().simple()
        ));
        prepare_private_root(&root).map_err(std::io::Error::other)?;
        let out = root.join("out");
        prepare_private_dir(&out).map_err(std::io::Error::other)?;
        write_input_file(&out.join("poster.png"), b"poster").map_err(std::io::Error::other)?;
        let stills = out.join("stills");
        prepare_private_dir(&stills).map_err(std::io::Error::other)?;
        write_input_file(&stills.join("pack.png"), b"png").map_err(std::io::Error::other)?;
        let assets = vec![("pack".to_owned(), b"source".to_vec())];
        verify_prepare_outputs(&out, &assets).expect("expected outputs pass allowlist");
        let extra = out.join("extra.bin");
        write_input_file(&extra, b"x").map_err(std::io::Error::other)?;
        assert_eq!(
            verify_prepare_outputs(&out, &assets).err().map(|f| f.code),
            Some("verify_failed")
        );
        std::fs::remove_file(&extra)?;
        std::fs::remove_file(stills.join("pack.png"))?;
        std::os::unix::fs::symlink(out.join("poster.png"), stills.join("pack.png"))?;
        assert_eq!(
            verify_prepare_outputs(&out, &assets).err().map(|f| f.code),
            Some("verify_failed")
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
