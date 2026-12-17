//! How the `motion-render` suite starts the render child: inside the digest-pinned render image
//! selected by engine fingerprint (`MOTION_RENDER_IMAGES`, the CI render job), or as a debug-only
//! host binary for local development. Also holds the supervisor fail-closed checks.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use agents_motion::ENGINE_FINGERPRINT;
use agents_sandbox::motion_boundary::{
    MOTION_OUTPUT_QUOTA_BYTES, MotionRenderBoundary, check_output_quota, container_name,
    is_digest_pinned, motion_limits_from_env, preflight_output_budget, prepare_private_dir,
    read_bounded_private, render_identity, render_image_map_from_env, write_input_file,
};
use agents_sandbox::motion_transfer::{
    MOTION_TRANSFER_MAX_LINE, MOTION_TRANSFER_PREFIX, OutputKind, TransferEntry, copy_exact_sync,
    create_output_entry, parse_manifest_line,
};
use serde_json::{Value, json};

static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn next_container_name() -> String {
    let sequence = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    container_name(&format!("eval-{}-{sequence}", std::process::id()), 0)
}

/// Where the render child runs.
pub(crate) enum ChildRunner {
    /// The hardened render image; the child self-test must pass, with no fallback.
    Image { image: String, docker: String },
    /// A debug-only host binary with host `ffmpeg`.
    Host {
        binary: PathBuf,
        ffmpeg: String,
        ffprobe: String,
    },
}

fn resolve_render_image() -> Result<Option<String>, String> {
    if let Some(map) = render_image_map_from_env()? {
        return match map.resolve(ENGINE_FINGERPRINT) {
            Some(image) => Ok(Some(image.to_owned())),
            None => Err(format!(
                "MOTION_RENDER_IMAGES has no digest for {ENGINE_FINGERPRINT}"
            )),
        };
    }
    let image = std::env::var("MOTION_RENDER_IMAGE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(image) = &image
        && !is_digest_pinned(image)
    {
        return Err(format!("MOTION_RENDER_IMAGE is not digest-pinned: {image}"));
    }
    if image.is_none() && !cfg!(debug_assertions) {
        return Err("MOTION_RENDER_IMAGES is required in release builds".into());
    }
    Ok(image)
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max: usize) -> Result<Option<String>, String> {
    let mut out = Vec::new();
    loop {
        let (take, newline, over) = {
            let buf = reader.fill_buf().map_err(|_| "verify_failed".to_owned())?;
            if buf.is_empty() {
                return if out.is_empty() {
                    Ok(None)
                } else {
                    Err("verify_failed".to_owned())
                };
            }
            let newline = buf.iter().position(|byte| *byte == b'\n');
            let take = newline.map_or(buf.len(), |index| index.saturating_add(1));
            let over = out.len().saturating_add(take) > max;
            if !over {
                out.extend_from_slice(buf.get(..take).ok_or("verify_failed")?);
            }
            (take, newline.is_some(), over)
        };
        if over {
            return Err("verify_failed".to_owned());
        }
        reader.consume(take);
        if newline {
            return String::from_utf8(out)
                .map(Some)
                .map_err(|_| "verify_failed".to_owned());
        }
    }
}

fn write_outputs<R: BufRead>(
    reader: &mut R,
    out_dir: &Path,
    entries: Vec<TransferEntry>,
) -> Result<(), String> {
    for entry in entries {
        let created = create_output_entry(out_dir, &entry).map_err(str::to_owned)?;
        let Some(mut file) = created else {
            continue;
        };
        copy_exact_sync(reader, &mut file, entry.size).map_err(str::to_owned)?;
    }
    Ok(())
}

fn run_transfer_command(
    command: &mut Command,
    out_dir: &Path,
    expected: BTreeMap<String, OutputKind>,
) -> Result<(bool, i32, Vec<u8>, Vec<u8>), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("spawn failed: {err}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stderr_task = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = std::io::Read::read_to_end(&mut stderr, &mut bytes);
        }
        bytes
    });
    let mut transfer_error: Option<String> = None;
    let mut saw_manifest = false;
    if let Some(stdout) = stdout {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_bounded_line(&mut reader, MOTION_TRANSFER_MAX_LINE) {
                Ok(Some(line)) => {
                    if line.starts_with(MOTION_TRANSFER_PREFIX) {
                        saw_manifest = true;
                        match parse_manifest_line(&line, &expected) {
                            Ok(entries) => {
                                if let Err(error) = write_outputs(&mut reader, out_dir, entries) {
                                    transfer_error = Some(error);
                                }
                            }
                            Err(error) => transfer_error = Some(error.to_owned()),
                        }
                        break;
                    }
                    if line.trim().is_empty() || line.starts_with("progress ") {
                        continue;
                    }
                    transfer_error = Some("verify_failed".to_owned());
                    break;
                }
                Ok(None) => break,
                Err(error) => {
                    transfer_error = Some(error);
                    break;
                }
            }
        }
    }
    if transfer_error.is_some() {
        let _ = child.kill();
        let _ = child.wait();
        let _ = stderr_task.join();
        return Ok((false, 1, Vec::new(), b"verify_failed\n".to_vec()));
    }
    let status = child.wait().map_err(|err| format!("wait failed: {err}"))?;
    let code = status.code().unwrap_or(-1);
    let stderr = stderr_task.join().unwrap_or_default();
    if status.success() && !saw_manifest {
        return Err("render child produced no output manifest".into());
    }
    Ok((status.success(), code, Vec::new(), stderr))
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

fn check_record(name: &str, expected: &str, actual: &str) -> Result<Value, String> {
    if actual != expected {
        return Err(format!(
            "supervisor check {name}: expected {expected}, got {actual}"
        ));
    }
    Ok(json!({ "name": name, "expectedCode": expected, "actualCode": actual }))
}

impl ChildRunner {
    pub(crate) fn from_env(ffmpeg: &str, ffprobe: &str) -> Result<Self, String> {
        if let Some(image) = resolve_render_image()? {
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

    /// The child command for one job. Both modes refuse a non-private/wrong-owner output dir.
    pub(crate) fn command(
        &self,
        in_dir: &Path,
        out_dir: &Path,
        skip_selftest: bool,
    ) -> Result<Command, String> {
        preflight_output_budget(out_dir, MOTION_OUTPUT_QUOTA_BYTES)
            .map_err(|_| "sandbox_unavailable".to_owned())?;
        match self {
            Self::Image { image, docker } => {
                let (uid, gid) = render_identity();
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
                        cpus: &cpus,
                        memory_mib: &memory_mib,
                        uid,
                        gid,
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
                if !cfg!(debug_assertions) {
                    return Err("sandbox_unavailable".into());
                }
                let mut command = Command::new(binary);
                command
                    .env("MOTION_RENDER_IN", in_dir)
                    .env("MOTION_RENDER_OUT", out_dir)
                    .env("MOTION_RENDER_FFMPEG", ffmpeg)
                    .env("MOTION_RENDER_FFPROBE", ffprobe)
                    .env_remove("MOTION_RENDER_STDOUT_TRANSFER")
                    .env_remove("MOTION_REQUIRE_OUT_TMPFS");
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
        let (ok, first_code, _stdout, first_stderr) = match self {
            Self::Image { .. } => run_transfer_command(
                &mut self.command(in_dir, out_dir, false)?,
                out_dir,
                BTreeMap::from([
                    ("film.mp4".to_owned(), OutputKind::File),
                    ("report.json".to_owned(), OutputKind::File),
                ]),
            )?,
            Self::Host { .. } => run_command(&mut self.command(in_dir, out_dir, false)?)?,
        };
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
        // Host only (debug): a reachable network trips the self-test, so render with the skip.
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

    /// Shared no-Docker supervisor checks: missing/unpinned image, unavailable runtime, wrong
    /// permissions, output quota overflow and symlink/forbidden output rejection.
    pub(crate) fn supervisor_checks(&self, work: &Path) -> Result<Vec<Value>, String> {
        let mut checks = Vec::new();
        let missing_refused = match agents_sandbox::motion_boundary::RenderImageMap::parse("{}") {
            Ok(map) => map.resolve(ENGINE_FINGERPRINT).is_none(),
            Err(_) => true,
        };
        let unpinned_refused = agents_sandbox::motion_boundary::RenderImageMap::parse(&format!(
            r#"{{"{ENGINE_FINGERPRINT}":"repo/image:latest"}}"#
        ))
        .is_err();
        checks.push(check_record(
            "missing-image",
            "sandbox_unavailable",
            if missing_refused && unpinned_refused {
                "sandbox_unavailable"
            } else {
                "accepted"
            },
        )?);

        let boundary_args: Vec<String> = MotionRenderBoundary {
            name: "motion-render-boundary-check",
            image: &format!("eval-render@sha256:{}", "a".repeat(64)),
            in_dir: Path::new("/j/in"),
            cpus: "4",
            memory_mib: "6144",
            uid: 65_534,
            gid: 65_534,
            env: &[],
        }
        .docker_args()
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        let boundary_joined = boundary_args.join(" ");
        let out_enforced = boundary_joined
            .contains("--tmpfs=/out:rw,nosuid,nodev,size=2147483648,mode=0700,uid=65534,gid=65534")
            && boundary_joined.contains("MOTION_RENDER_STDOUT_TRANSFER=1")
            && boundary_joined.contains("MOTION_REQUIRE_OUT_TMPFS=1")
            && !boundary_joined.contains(":/out:rw");
        checks.push(check_record(
            "output-boundary",
            "enforced",
            if out_enforced { "enforced" } else { "missing" },
        )?);

        let base = work.join("supervisor");
        prepare_private_dir(&base).map_err(|code| format!("supervisor dirs: {code}"))?;
        let in_dir = base.join("in");
        let out_dir = base.join("out");
        prepare_private_dir(&in_dir).map_err(|code| format!("supervisor in: {code}"))?;
        prepare_private_dir(&out_dir).map_err(|code| format!("supervisor out: {code}"))?;
        let job = json!({
            "profile": "proof720","frames":[0,1],"audio":false,"outputs":["film.mp4","report.json"]
        });
        write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())?;

        let missing_docker = ChildRunner::Image {
            image: format!("eval-render@sha256:{}", "a".repeat(64)),
            docker: format!("{}/no-such-docker", base.display()),
        };
        let mut runtime_command = missing_docker.command(&in_dir, &out_dir, false)?;
        let unavailable = match run_command(&mut runtime_command) {
            Ok(_) => "rendered",
            Err(_) => "sandbox_unavailable",
        };
        checks.push(check_record(
            "unavailable-runtime",
            "sandbox_unavailable",
            unavailable,
        )?);

        let wrong_in = base.join("wrong-in");
        let wrong_out = base.join("wrong-out");
        prepare_private_dir(&wrong_in).map_err(|code| format!("wrong-in: {code}"))?;
        prepare_private_dir(&wrong_out).map_err(|code| format!("wrong-out: {code}"))?;
        set_mode(&wrong_out, 0o755)?;
        let wrong_refused = self.command(&wrong_in, &wrong_out, false).is_err();
        checks.push(check_record(
            "wrong-permission",
            "sandbox_unavailable",
            if wrong_refused {
                "sandbox_unavailable"
            } else {
                "accepted"
            },
        )?);

        let quota_dir = base.join("quota");
        prepare_private_dir(&quota_dir).map_err(|code| format!("quota dir: {code}"))?;
        let sparse_path = quota_dir.join("film.mp4");
        let mut sparse = std::fs::File::create(&sparse_path)
            .map_err(|err| format!("create sparse output: {err}"))?;
        sparse
            .set_len(MOTION_OUTPUT_QUOTA_BYTES.saturating_add(1))
            .and_then(|()| sparse.flush())
            .map_err(|err| format!("set sparse output length: {err}"))?;
        let overflow_code = if check_output_quota(&quota_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
            "verify_failed"
        } else {
            "accepted"
        };
        let small_dir = base.join("quota-small");
        prepare_private_dir(&small_dir).map_err(|code| format!("small quota dir: {code}"))?;
        write_input_file(&small_dir.join("film.mp4"), b"ok")?;
        let small_ok = check_output_quota(&small_dir, MOTION_OUTPUT_QUOTA_BYTES).is_ok();
        checks.push(check_record(
            "overflow",
            "verify_failed",
            if overflow_code == "verify_failed" && small_ok {
                "verify_failed"
            } else {
                "accepted"
            },
        )?);

        let symlink_dir = base.join("symlink");
        prepare_private_dir(&symlink_dir).map_err(|code| format!("symlink dir: {code}"))?;
        write_input_file(&symlink_dir.join("real.mp4"), b"bytes")?;
        std::os::unix::fs::symlink(symlink_dir.join("real.mp4"), symlink_dir.join("film.mp4"))
            .map_err(|err| format!("create symlink: {err}"))?;
        let symlink_refused = read_bounded_private(&symlink_dir.join("film.mp4"), 1_024).is_err();
        let regular_ok = read_bounded_private(&symlink_dir.join("real.mp4"), 1_024).is_ok();
        checks.push(check_record(
            "forbidden-output",
            "verify_failed",
            if symlink_refused && regular_ok {
                "verify_failed"
            } else {
                "accepted"
            },
        )?);
        Ok(checks)
    }

    /// E07: with the network reachable, with `/in` writable, and with the skip override forced,
    /// the child must exit 3 with `sandbox_unavailable` before rendering.
    pub(crate) fn isolation_checks(&self, work: &Path, scene: &[u8]) -> Result<Value, String> {
        if matches!(self, Self::Host { .. }) {
            return Ok(json!({ "e07": "not run: render image is not configured" }));
        }
        let job = json!({
            "profile": "proof720",
            "frames": [0, 2],
            "audio": false,
            "outputs": ["film.mp4", "report.json"],
        });
        let cases: [(&str, &str, &str, bool); 3] = [
            (
                "network-reachable",
                "--network=none",
                "--network=bridge",
                false,
            ),
            ("writable-in", ":/in:ro", ":/in:rw", false),
            ("skip-override", "--network=none", "--network=bridge", true),
        ];
        let mut results = Vec::new();
        for (name, hardened, weakened, force_skip) in cases {
            let in_dir = work.join("isolation").join(format!("{name}-in"));
            let out_dir = work.join("isolation").join(format!("{name}-out"));
            prepare_private_dir(&in_dir).map_err(|code| format!("E07 {name} in: {code}"))?;
            prepare_private_dir(&in_dir.join("stills"))
                .map_err(|code| format!("E07 {name} stills: {code}"))?;
            prepare_private_dir(&out_dir).map_err(|code| format!("E07 {name} out: {code}"))?;
            write_input_file(&in_dir.join("scene.json"), scene)?;
            write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())?;
            let command = self.command(&in_dir, &out_dir, false)?;
            let docker = command.get_program().to_owned();
            let mut args: Vec<OsString> = command.get_args().map(ToOwned::to_owned).collect();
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
            if force_skip {
                let at = args.len().saturating_sub(1);
                args.insert(at, OsString::from("-e"));
                args.insert(
                    at.saturating_add(1),
                    OsString::from("MOTION_RENDER_SKIP_SELFTEST=1"),
                );
            }
            let mut weakened_command = Command::new(docker);
            weakened_command.args(args);
            let (ok, code, _stdout, stderr) = run_command(&mut weakened_command)?;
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

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, reason = "test assertions fail explicitly")]
    use super::*;

    #[test]
    fn supervisor_no_docker_checks_pass_with_dummy_host_runner() -> Result<(), String> {
        let work =
            std::env::temp_dir().join(format!("motion-supervisor-checks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        agents_sandbox::motion_boundary::prepare_private_root(&work)?;
        let runner = ChildRunner::Host {
            binary: PathBuf::from("/nonexistent/agents-motion-render"),
            ffmpeg: "ffmpeg".to_owned(),
            ffprobe: "ffprobe".to_owned(),
        };
        let checks = runner.supervisor_checks(&work)?;
        let names: Vec<&str> = checks
            .iter()
            .filter_map(|check| check.get("name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"missing-image"), "{names:?}");
        assert!(names.contains(&"output-boundary"), "{names:?}");
        assert!(names.contains(&"unavailable-runtime"), "{names:?}");
        assert!(names.contains(&"wrong-permission"), "{names:?}");
        assert!(names.contains(&"overflow"), "{names:?}");
        assert!(names.contains(&"forbidden-output"), "{names:?}");
        let _ = std::fs::remove_dir_all(&work);
        Ok(())
    }
}
