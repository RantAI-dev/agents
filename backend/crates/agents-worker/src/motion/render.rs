//! Runs the isolated `agents-motion-render` child in `prepare` mode: normalize source assets to
//! canonical PNG and render the version poster inside the render boundary (§7.5, §7.6).
//!
//! Production builds require a digest-pinned image resolved by engine fingerprint. Direct host
//! child and self-test skip modes exist only in debug builds (`cfg(debug_assertions)`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agents_motion::{ENGINE_FINGERPRINT, Stills};
use agents_sandbox::motion_boundary::{
    MOTION_OUTPUT_QUOTA_BYTES, MotionRenderBoundary, RenderImageMap, check_output_quota,
    container_name, docker_remove_args, is_digest_pinned, motion_limits_from_env,
    preflight_output_budget, prepare_private_dir, prepare_private_root, read_bounded_private,
    render_identity, render_image_map_from_env, write_input_file,
};
use agents_sandbox::motion_transfer::OutputKind;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use super::child_transfer::{settle_transfer, stream_docker_output};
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
    cleanup_armed: bool,
}

impl RenderCommand {
    pub(crate) async fn remove_container(&mut self) {
        self.cleanup_armed = false;
        let (Some(docker), Some(name)) =
            (self.docker_bin.as_deref(), self.container_name.as_deref())
        else {
            return;
        };
        remove_container_with_timeout(docker, name, CONTAINER_REMOVE_TIMEOUT).await;
    }

    pub(crate) fn disarm_cleanup(&mut self) {
        self.cleanup_armed = false;
    }

    pub(crate) fn uses_stdout_transfer(&self) -> bool {
        self.docker_bin.is_some()
    }
}

impl Drop for RenderCommand {
    fn drop(&mut self) {
        if !self.cleanup_armed {
            return;
        }
        let (Some(docker), Some(name)) = (self.docker_bin.clone(), self.container_name.clone())
        else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("motion-rm".to_owned())
            .spawn(move || {
                let mut command = std::process::Command::new(&docker);
                command
                    .args(docker_remove_args(&name))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let Ok(mut child) = command.spawn() else {
                    return;
                };
                let started = std::time::Instant::now();
                while started.elapsed() < CONTAINER_REMOVE_TIMEOUT {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => return,
                        Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            });
    }
}

pub(crate) use super::temp_root::TempRoot;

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

const OUTPUT_QUOTA_POLL_INTERVAL: Duration = Duration::from_millis(20);

async fn collect_stderr(task: Option<tokio::task::JoinHandle<String>>) -> String {
    match task {
        Some(task) => tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    }
}

fn spawn_stderr(child: &mut tokio::process::Child) -> Option<tokio::task::JoinHandle<String>> {
    child.stderr.take().map(|stderr| {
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
    })
}

async fn kill_isolated(render: &mut RenderCommand, child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
    render.remove_container().await;
}

async fn run_child(
    mut render: RenderCommand,
    out_dir: &Path,
    expected: BTreeMap<String, OutputKind>,
    timeout: Duration,
) -> Result<(), RenderFailure> {
    let expect_transfer = render.uses_stdout_transfer();
    render
        .command
        .stdin(Stdio::null())
        .stdout(if expect_transfer {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match render.command.spawn() {
        Ok(child) => child,
        Err(_) => return Err(RenderFailure::new("sandbox_unavailable")),
    };
    let stderr_task = spawn_stderr(&mut child);
    let (transfer_tx, mut transfer_rx) =
        tokio::sync::mpsc::unbounded_channel::<Result<(), &'static str>>();
    let transfer_task = if expect_transfer {
        match child.stdout.take() {
            Some(stdout) => {
                let out_path = out_dir.to_path_buf();
                Some(tokio::spawn(async move {
                    let result = stream_docker_output(stdout, out_path, expected).await;
                    let _ = transfer_tx.send(result);
                }))
            }
            None => {
                kill_isolated(&mut render, &mut child).await;
                return Err(RenderFailure::new("verify_failed"));
            }
        }
    } else {
        None
    };
    let mut transfer_done = false;
    let mut transfer_ok = false;
    let mut transfer_failed = false;
    let mut quota = tokio::time::interval(OUTPUT_QUOTA_POLL_INTERVAL);
    quota.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    enum Outcome {
        Exited(Option<(bool, i32)>),
        Failed(RenderFailure),
    }
    let outcome = loop {
        tokio::select! {
            waited = child.wait() => {
                render.disarm_cleanup();
                let status = waited.ok().map(|status| {
                    (status.success(), status.code().unwrap_or(-1))
                });
                break Outcome::Exited(status);
            }
            result = transfer_rx.recv(), if !transfer_done => {
                transfer_done = true;
                match result {
                    Some(Ok(())) => transfer_ok = true,
                    Some(Err("missing_manifest")) => {
                        match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
                            Ok(Ok(status)) => {
                                render.disarm_cleanup();
                                transfer_failed = true;
                                break Outcome::Exited(Some((
                                    status.success(),
                                    status.code().unwrap_or(-1),
                                )));
                            }
                            _ => {
                                kill_isolated(&mut render, &mut child).await;
                                transfer_failed = true;
                                break Outcome::Failed(RenderFailure::new("verify_failed"));
                            }
                        }
                    }
                    Some(Err(_)) | None => {
                        kill_isolated(&mut render, &mut child).await;
                        transfer_failed = true;
                        break Outcome::Failed(RenderFailure::new("verify_failed"));
                    }
                }
            }
            _ = quota.tick() => {
                if check_output_quota(out_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
                    kill_isolated(&mut render, &mut child).await;
                    break Outcome::Failed(RenderFailure::new("verify_failed"));
                }
            }
            () = &mut deadline => {
                kill_isolated(&mut render, &mut child).await;
                break Outcome::Failed(RenderFailure::new("timeout"));
            }
        }
    };
    let outcome_failed = matches!(outcome, Outcome::Failed(_));
    let (transfer_ok, transfer_failed) = if outcome_failed {
        if let Some(task) = transfer_task {
            task.abort();
            let _ = task.await;
        }
        (transfer_ok, transfer_failed)
    } else {
        settle_transfer(
            expect_transfer,
            transfer_done,
            transfer_ok,
            transfer_failed,
            &mut transfer_rx,
            transfer_task,
        )
        .await
    };
    let stderr = collect_stderr(stderr_task).await;
    let Some((success, code)) = (match outcome {
        Outcome::Exited(status) => status,
        Outcome::Failed(failure) => return Err(failure),
    }) else {
        return Err(RenderFailure::new("internal"));
    };
    if check_output_quota(out_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
        return Err(RenderFailure::new("verify_failed"));
    }
    if success {
        if expect_transfer && (!transfer_ok || transfer_failed) {
            return Err(RenderFailure::new("verify_failed"));
        }
        return Ok(());
    }
    if code == 3 || code == 125 {
        return Err(RenderFailure::new("sandbox_unavailable"));
    }
    Err(RenderFailure::new(child_code(stderr.as_bytes())))
}

async fn run_child_controlled(
    mut render: RenderCommand,
    control: &AttemptControl<'_>,
    out_dir: &Path,
    expected: BTreeMap<String, OutputKind>,
) -> Result<(), RenderFailure> {
    let expect_transfer = render.uses_stdout_transfer();
    render
        .command
        .stdin(Stdio::null())
        .stdout(if expect_transfer {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match render.command.spawn() {
        Ok(child) => child,
        Err(_) => return Err(RenderFailure::new("sandbox_unavailable")),
    };
    let stderr_task = spawn_stderr(&mut child);
    let (transfer_tx, mut transfer_rx) =
        tokio::sync::mpsc::unbounded_channel::<Result<(), &'static str>>();
    let transfer_task = if expect_transfer {
        match child.stdout.take() {
            Some(stdout) => {
                let out_path = out_dir.to_path_buf();
                Some(tokio::spawn(async move {
                    let result = stream_docker_output(stdout, out_path, expected).await;
                    let _ = transfer_tx.send(result);
                }))
            }
            None => {
                kill_isolated(&mut render, &mut child).await;
                return Err(RenderFailure::new("verify_failed"));
            }
        }
    } else {
        None
    };
    let mut transfer_done = false;
    let mut transfer_ok = false;
    let mut transfer_failed = false;
    let mut interval = tokio::time::interval(Duration::from_millis(
        super::export::EXPORT_HEARTBEAT_INTERVAL_MS,
    ));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut quota = tokio::time::interval(OUTPUT_QUOTA_POLL_INTERVAL);
    quota.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let deadline = tokio::time::sleep_until(control.deadline);
    tokio::pin!(deadline);
    let outcome = loop {
        tokio::select! {
            waited = child.wait() => {
                render.disarm_cleanup();
                let status = match waited {
                    Ok(status) => Some((status.success(), status.code().unwrap_or(-1))),
                    Err(_) => Some((false, -1)),
                };
                break Ok(status);
            }
            result = transfer_rx.recv(), if !transfer_done => {
                transfer_done = true;
                match result {
                    Some(Ok(())) => transfer_ok = true,
                    Some(Err("missing_manifest")) => {
                        match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
                            Ok(Ok(status)) => {
                                render.disarm_cleanup();
                                transfer_failed = true;
                                break Ok(Some((
                                    status.success(),
                                    status.code().unwrap_or(-1),
                                )));
                            }
                            _ => {
                                kill_isolated(&mut render, &mut child).await;
                                transfer_failed = true;
                                break Err(RenderFailure::new("verify_failed"));
                            }
                        }
                    }
                    Some(Err(_)) | None => {
                        kill_isolated(&mut render, &mut child).await;
                        transfer_failed = true;
                        break Err(RenderFailure::new("verify_failed"));
                    }
                }
            }
            _ = quota.tick() => {
                if check_output_quota(out_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
                    kill_isolated(&mut render, &mut child).await;
                    break Err(RenderFailure::new("verify_failed"));
                }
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
    let (transfer_ok, transfer_failed) = if outcome.is_err() {
        if let Some(task) = transfer_task {
            task.abort();
            let _ = task.await;
        }
        (transfer_ok, transfer_failed)
    } else {
        settle_transfer(
            expect_transfer,
            transfer_done,
            transfer_ok,
            transfer_failed,
            &mut transfer_rx,
            transfer_task,
        )
        .await
    };
    let stderr = collect_stderr(stderr_task).await;
    let Some((success, code)) = outcome? else {
        return Err(RenderFailure::new("internal"));
    };
    if check_output_quota(out_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
        return Err(RenderFailure::new("verify_failed"));
    }
    if success {
        if expect_transfer && (!transfer_ok || transfer_failed) {
            return Err(RenderFailure::new("verify_failed"));
        }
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

pub(crate) fn preflight_output_dir(out_dir: &Path) -> Result<(), RenderFailure> {
    preflight_output_budget(out_dir, MOTION_OUTPUT_QUOTA_BYTES)
        .map_err(|_| RenderFailure::new("sandbox_unavailable"))
}

fn container_command(
    image: &str,
    in_dir: &Path,
    out_dir: &Path,
    job_id: &str,
    attempt: i32,
) -> Result<RenderCommand, RenderFailure> {
    preflight_output_dir(out_dir)?;
    if !is_digest_pinned(image) {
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
    if DEV_RENDER_MODES && std::env::var("MOTION_RENDER_SKIP_SELFTEST").ok().as_deref() == Some("1")
    {
        env.push(("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()));
    }
    let name = container_name(job_id, attempt);
    let docker = docker_bin();
    let mut command = Command::new(&docker);
    command.args(
        MotionRenderBoundary {
            name: &name,
            image,
            in_dir,
            cpus: &cpus,
            memory_mib: &memory_mib,
            uid,
            gid,
            env: &env,
        }
        .docker_args(),
    );
    Ok(RenderCommand {
        command,
        docker_bin: Some(docker),
        container_name: Some(name),
        cleanup_armed: true,
    })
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
    preflight_output_dir(out_dir)?;
    let image = configured_image(engine_fingerprint)?;
    if let Some(image) = image {
        return container_command(&image, in_dir, out_dir, job_id, attempt);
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
        cleanup_armed: false,
    })
}

pub(crate) fn read_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, RenderFailure> {
    read_bounded_private(path, max_bytes).map_err(|_| RenderFailure::new("verify_failed"))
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
    let root = TempRoot::new(
        std::env::temp_dir().join(format!("rantai-motion-{}", Uuid::now_v7().simple())),
    );
    let result = {
        let root_path = root.path();
        async {
            let (in_dir, out_dir) = prepare_input(root_path, scene_bytes, assets)?;
            let timeout = timeout_duration();
            let command = render_command(&in_dir, &out_dir, job_id, attempt, engine_fingerprint)?;
            let mut expected = BTreeMap::new();
            expected.insert("poster.png".to_owned(), OutputKind::File);
            expected.insert("stills".to_owned(), OutputKind::Dir);
            for (asset_id, _) in assets {
                expected.insert(format!("stills/{asset_id}.png"), OutputKind::File);
            }
            run_child(command, &out_dir, expected, timeout).await?;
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
        .await
    };
    drop(root);
    result
}

/// Decodes one untrusted JPEG/WebP source to PNG inside the same digest-pinned container boundary
/// as Motion renders (§7.6). Missing or invalid image configuration returns `sandbox_unavailable`.
pub(crate) async fn normalize_media_in_boundary(
    bytes: &[u8],
    job_id: &str,
    attempt: i32,
) -> Result<Vec<u8>, &'static str> {
    const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
    let image = configured_image(ENGINE_FINGERPRINT)
        .map_err(|failure| failure.code)?
        .ok_or("sandbox_unavailable")?;
    let root = TempRoot::new(std::env::temp_dir().join(format!(
        "rantai-asset-normalize-{}",
        Uuid::now_v7().simple()
    )));
    let result: Result<Vec<u8>, RenderFailure> = {
        let root_path = root.path();
        async {
            prepare_private_root(root_path).map_err(|_| RenderFailure::new("internal"))?;
            let in_dir = root_path.join("in");
            let out_dir = root_path.join("out");
            prepare_private_dir(&in_dir).map_err(|_| RenderFailure::new("internal"))?;
            prepare_private_dir(&out_dir).map_err(|_| RenderFailure::new("internal"))?;
            write_input_file(&in_dir.join("source"), bytes)
                .map_err(|_| RenderFailure::new("internal"))?;
            let job = json!({
                "profile": "normalize",
                "audio": false,
                "outputs": ["normalized.png"],
            });
            write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())
                .map_err(|_| RenderFailure::new("internal"))?;
            let command = container_command(&image, &in_dir, &out_dir, job_id, attempt)?;
            let mut expected = BTreeMap::new();
            expected.insert("normalized.png".to_owned(), OutputKind::File);
            let timeout = timeout_duration().min(Duration::from_secs(120));
            run_child(command, &out_dir, expected.clone(), timeout).await?;
            check_output_quota(&out_dir, MOTION_OUTPUT_QUOTA_BYTES)
                .map_err(|_| RenderFailure::new("verify_failed"))?;
            let entries = list_output_entries(&out_dir)?;
            if entries != expected {
                return Err(RenderFailure::new("verify_failed"));
            }
            read_bounded(&out_dir.join("normalized.png"), MAX_OUTPUT_BYTES)
        }
        .await
    };
    drop(root);
    result.map_err(|failure| failure.code)
}

/// Renders one confirmed proof frame through the retained digest-matched child (§7.6).
#[allow(
    clippy::too_many_arguments,
    reason = "the proof request names scene, stills, frame, size, job and retained engine identity"
)]
pub async fn render_motion_proof_frame(
    scene_bytes: &[u8],
    stills: &[(String, Vec<u8>)],
    frame: u32,
    width: u32,
    height: u32,
    job_id: &str,
    attempt: i32,
    engine_fingerprint: &str,
) -> Result<Vec<u8>, &'static str> {
    const MAX_PROOF_BYTES: usize = 64 * 1024 * 1024;
    let root = TempRoot::new(
        std::env::temp_dir().join(format!("rantai-motion-proof-{}", Uuid::now_v7().simple())),
    );
    let frame_name = format!("frame-{frame}.png");
    let result = {
        let root_path = root.path();
        let frame_name = frame_name.clone();
        async move {
            prepare_private_root(root_path).map_err(|_| "internal")?;
            let in_dir = root_path.join("in");
            let out_dir = root_path.join("out");
            let stills_dir = in_dir.join("stills");
            prepare_private_dir(&in_dir).map_err(|_| "internal")?;
            prepare_private_dir(&out_dir).map_err(|_| "internal")?;
            prepare_private_dir(&stills_dir).map_err(|_| "internal")?;
            write_input_file(&in_dir.join("scene.json"), scene_bytes).map_err(|_| "internal")?;
            for (asset_id, png) in stills {
                write_input_file(&stills_dir.join(format!("{asset_id}.png")), png)
                    .map_err(|_| "internal")?;
            }
            let job = json!({
                "profile": "prepare",
                "frames": [0, 1],
                "frame": frame,
                "audio": false,
                "outputs": [frame_name],
            });
            write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())
                .map_err(|_| "internal")?;
            let command = render_command(&in_dir, &out_dir, job_id, attempt, engine_fingerprint)
                .map_err(|failure| failure.code)?;
            let mut expected = BTreeMap::new();
            expected.insert(frame_name.clone(), OutputKind::File);
            run_child(command, &out_dir, expected.clone(), timeout_duration())
                .await
                .map_err(|failure| failure.code)?;
            check_output_quota(&out_dir, MOTION_OUTPUT_QUOTA_BYTES).map_err(|_| "verify_failed")?;
            let entries = list_output_entries(&out_dir).map_err(|failure| failure.code)?;
            if entries != expected {
                return Err("verify_failed");
            }
            let png = read_bounded(&out_dir.join(&frame_name), MAX_PROOF_BYTES)
                .map_err(|failure| failure.code)?;
            let mut check = Stills::new();
            check
                .insert_png("__proof__", &png, width, height)
                .map_err(|_| "verify_failed")?;
            Ok(png)
        }
        .await
    };
    drop(root);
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
    let root = TempRoot::new(
        std::env::temp_dir().join(format!("rantai-motion-audio-{}", Uuid::now_v7().simple())),
    );
    let result = {
        let root_path = root.path();
        async {
            prepare_private_root(root_path).map_err(|_| RenderFailure::new("internal"))?;
            let in_dir = root_path.join("in");
            let out_dir = root_path.join("out");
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
            let mut expected = BTreeMap::new();
            expected.insert("audio.wav".to_owned(), OutputKind::File);
            run_child_controlled(command, control, &out_dir, expected.clone()).await?;
            check_output_quota(&out_dir, MOTION_OUTPUT_QUOTA_BYTES)
                .map_err(|_| RenderFailure::new("verify_failed"))?;
            let entries = list_output_entries(&out_dir)?;
            if entries != expected {
                return Err(RenderFailure::new("verify_failed"));
            }
            read_bounded(&out_dir.join("audio.wav"), MAX_AUDIO_BYTES)
        }
        .await
    };
    drop(root);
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
            cleanup_armed: true,
        };
        prepare_private_dir(&root.join("out")).expect("output dir");
        let failure = run_child(
            render,
            &root.join("out"),
            BTreeMap::new(),
            Duration::from_millis(100),
        )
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
    #[test]
    fn output_dir_preflight_denies_oversized_setup_and_accepts_small() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rantai-preflight-quota-test-{}",
            Uuid::now_v7().simple()
        ));
        prepare_private_root(&root).map_err(std::io::Error::other)?;
        let out = root.join("out");
        prepare_private_dir(&out).map_err(std::io::Error::other)?;
        preflight_output_dir(&out).expect("empty private output passes");
        let sparse = out.join("film.mp4");
        let handle = std::fs::File::create(&sparse)?;
        handle.set_len(MOTION_OUTPUT_QUOTA_BYTES.saturating_add(1))?;
        assert_eq!(
            preflight_output_dir(&out).err().map(|f| f.code),
            Some("sandbox_unavailable")
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn dropped_render_command_cleans_container_and_temp_root() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rantai-motion-drop-test-{}",
            Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&root)?;
        let fake = root.join("fake-docker");
        let log_path = root.join("calls.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log_path.display()
        );
        std::fs::write(&fake, script)?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))?;
        let name = container_name("Drop_Test", 1);
        let render = RenderCommand {
            command: Command::new(&fake),
            docker_bin: Some(fake.to_string_lossy().into_owned()),
            container_name: Some(name.clone()),
            cleanup_armed: true,
        };
        let temp = TempRoot::new(root.join("job-root"));
        std::fs::create_dir_all(temp.path())?;
        drop(render);
        drop(temp);
        assert!(!root.join("job-root").exists(), "temp root must be removed");
        let mut cleaned = false;
        for _ in 0..100 {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            if log.lines().any(|line| line == format!("rm -f {name}")) {
                cleaned = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(cleaned, "dropped command must force-remove its container");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
