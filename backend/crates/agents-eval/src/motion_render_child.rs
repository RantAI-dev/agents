//! How the `motion-render` suite starts the render child: inside the digest-pinned render image
//! with the worker's hardened arguments (`MOTION_RENDER_IMAGE`, the CI render job), or as a host
//! binary for local development. Also holds E07, which only means something against the image.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use agents_sandbox::motion_boundary::{
    MotionRenderBoundary, container_name, is_digest_pinned, motion_limits_from_env,
};

static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn next_container_name() -> String {
    let sequence = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    container_name(&format!("eval-{}-{sequence}", std::process::id()), 0)
}
use serde_json::{Value, json};

/// Where the render child runs.
pub(crate) enum ChildRunner {
    /// The hardened render image; the child self-test must pass, with no fallback.
    Image { image: String, docker: String },
    /// A host binary with host `ffmpeg`; a failed self-test falls back to the test-only skip.
    Host {
        binary: PathBuf,
        ffmpeg: String,
        ffprobe: String,
    },
}

pub(crate) fn run_command(command: &mut Command) -> Result<(bool, i32, Vec<u8>, Vec<u8>), String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn failed: {err}"))?;
    let code = output.status.code().unwrap_or(-1);
    Ok((output.status.success(), code, output.stdout, output.stderr))
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|err| format!("chmod {}: {err}", path.display()))
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl ChildRunner {
    pub(crate) fn from_env(ffmpeg: &str, ffprobe: &str) -> Result<Self, String> {
        let image = std::env::var("MOTION_RENDER_IMAGE")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if let Some(image) = image {
            if !is_digest_pinned(&image) {
                return Err(format!("MOTION_RENDER_IMAGE is not digest-pinned: {image}"));
            }
            let docker =
                std::env::var("RANTAI_SANDBOX_DOCKER_BIN").unwrap_or_else(|_| "docker".to_owned());
            return Ok(Self::Image { image, docker });
        }
        Ok(Self::Host {
            binary: find_child_binary()?,
            ffmpeg: ffmpeg.to_owned(),
            ffprobe: ffprobe.to_owned(),
        })
    }

    pub(crate) fn describe(&self) -> Value {
        match self {
            Self::Image { image, .. } => json!({ "mode": "image", "image": image }),
            Self::Host { binary, .. } => {
                json!({ "mode": "host", "binary": binary.to_string_lossy() })
            }
        }
    }

    /// The child command for one job. In image mode the job directories get the worker's modes,
    /// because the container user (65534) is not the owner of the host directories.
    pub(crate) fn command(
        &self,
        in_dir: &Path,
        out_dir: &Path,
        skip_selftest: bool,
    ) -> Result<Command, String> {
        match self {
            Self::Image { image, docker } => {
                set_mode(in_dir, 0o755)?;
                set_mode(out_dir, 0o777)?;
                let (cpus, memory_mib) = motion_limits_from_env();
                let env = [
                    ("MOTION_RENDER_FFMPEG", "ffmpeg".to_owned()),
                    ("MOTION_RENDER_FFPROBE", "ffprobe".to_owned()),
                    ("MOTION_RENDER_CPUS", cpus.clone()),
                    ("MOTION_ENCODER", "libx264".to_owned()),
                ];
                let name = next_container_name();
                let mut command = Command::new(docker);
                command.args(
                    MotionRenderBoundary {
                        name: &name,
                        image,
                        in_dir,
                        out_dir,
                        cpus: &cpus,
                        memory_mib: &memory_mib,
                        env: &env,
                    }
                    .docker_args(),
                );
                Ok(command)
            }
            Self::Host {
                binary,
                ffmpeg,
                ffprobe,
            } => {
                let mut command = Command::new(binary);
                command
                    .env("MOTION_RENDER_IN", in_dir)
                    .env("MOTION_RENDER_OUT", out_dir)
                    .env("MOTION_RENDER_FFMPEG", ffmpeg)
                    .env("MOTION_RENDER_FFPROBE", ffprobe);
                if skip_selftest {
                    command.env("MOTION_RENDER_SKIP_SELFTEST", "1");
                } else {
                    command.env_remove("MOTION_RENDER_SKIP_SELFTEST");
                }
                Ok(command)
            }
        }
    }

    /// Runs one render job; returns the self-test exit seen first and the wall time of the run
    /// that produced `film.mp4`.
    pub(crate) fn render(&self, in_dir: &Path, out_dir: &Path) -> Result<(i32, u64), String> {
        let start = Instant::now();
        let (ok, first_code, _stdout, first_stderr) =
            run_command(&mut self.command(in_dir, out_dir, false)?)?;
        let video = out_dir.join("film.mp4");
        if ok && video.is_file() {
            return Ok((0, elapsed_ms(start)));
        }
        if first_code != 3 || matches!(self, Self::Image { .. }) {
            return Err(format!(
                "render child failed with code {first_code}: {}",
                String::from_utf8_lossy(&first_stderr).trim()
            ));
        }
        // Host only: a reachable network trips the self-test, so render with the test-only skip.
        let fallback_start = Instant::now();
        let (ok, code, _stdout, stderr) = run_command(&mut self.command(in_dir, out_dir, true)?)?;
        if !ok {
            return Err(format!(
                "render child failed ({code}): {}",
                String::from_utf8_lossy(&stderr).trim()
            ));
        }
        if !video.is_file() {
            return Err("film.mp4 was not produced".into());
        }
        Ok((3, elapsed_ms(fallback_start)))
    }

    /// E07: with the network reachable, and with `/in` writable, the child must exit 3 with
    /// `sandbox_unavailable` before rendering. The hardened control is the suite's Sola render.
    pub(crate) fn isolation_checks(&self, work: &Path, scene: &[u8]) -> Result<Value, String> {
        if matches!(self, Self::Host { .. }) {
            return Ok(json!({ "e07": "not run: MOTION_RENDER_IMAGE is not set" }));
        }
        let job = json!({
            "profile": "proof720",
            "frames": [0, 2],
            "audio": false,
            "outputs": ["film.mp4", "report.json"],
        });
        let cases: [(&str, &str, &str); 2] = [
            ("network-reachable", "--network=none", "--network=bridge"),
            ("writable-in", ":/in:ro", ":/in:rw"),
        ];
        let mut results = Vec::new();
        for (name, hardened, weakened) in cases {
            let in_dir = work.join("isolation").join(format!("{name}-in"));
            let out_dir = work.join("isolation").join(format!("{name}-out"));
            std::fs::create_dir_all(in_dir.join("stills"))
                .and_then(|()| std::fs::create_dir_all(&out_dir))
                .and_then(|()| std::fs::write(in_dir.join("scene.json"), scene))
                .and_then(|()| std::fs::write(in_dir.join("job.json"), job.to_string()))
                .map_err(|err| format!("E07 {name} inputs: {err}"))?;
            let mut command = self.command(&in_dir, &out_dir, false)?;
            let docker = command.get_program().to_owned();
            let mut args: Vec<_> = command.get_args().map(ToOwned::to_owned).collect();
            let mut replaced = 0;
            for arg in &mut args {
                let text = arg.to_string_lossy().into_owned();
                if text.ends_with(hardened) {
                    *arg = text.replace(hardened, weakened).into();
                    replaced += 1;
                }
            }
            if replaced != 1 {
                return Err(format!(
                    "E07 {name}: boundary has no `{hardened}` to weaken"
                ));
            }
            if name == "writable-in" {
                // A rw mount the container user cannot write to would not test anything.
                set_mode(&in_dir, 0o777)?;
            }
            command = Command::new(docker);
            command.args(args);
            let (ok, code, _stdout, stderr) = run_command(&mut command)?;
            let first = String::from_utf8_lossy(&stderr)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            if ok || code != 3 || first != "sandbox_unavailable" {
                return Err(format!(
                    "E07 {name}: expected exit 3 sandbox_unavailable, got exit {code} `{first}`"
                ));
            }
            if out_dir.join("film.mp4").exists() {
                return Err(format!("E07 {name}: child wrote film.mp4 before failing"));
            }
            results.push(json!({ "name": name, "exitCode": code, "code": first }));
        }
        Ok(Value::Array(results))
    }
}

fn repo_backend() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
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
    let fallback = repo_backend().join("target/debug/agents-motion-render");
    candidates.push(fallback.clone());
    if let Some(found) = candidates.iter().find(|candidate| candidate.is_file()) {
        return Ok(found.clone());
    }
    let status = Command::new("cargo")
        .current_dir(repo_backend())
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
