//! Hardened ephemeral Docker sandbox executor for React/Mermaid builds, Python/JS/TS code
//! execution, and headless Chromium deck layout audits.
//!
//! Every job executes inside an isolated container with:
//! `--network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges
//!  --pids-limit=64 --memory=512m --cpus=1 --user 65532:65532 --tmpfs /tmp:rw,nosuid,size=64m`.
//! On wall-clock timeout, the container is forcibly removed (`docker rm -f`) so no orphan survives.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::fs;
use tokio::process::Command;
use tokio::time::timeout;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::cubesandbox::{CubeSandboxClient, CubeSandboxConfig, CubeSandboxProbe};
use crate::deck::DeckDocument;
use crate::design_tokens::ResolvedDesignPalette;
use crate::layout_guard::LayoutAuditReport;
use crate::outputs::collect_output_files;
pub use crate::outputs::{CollectedOutputs, SkippedOutputFile};
use crate::preview_check::PreviewCheckReport;
use crate::react_build::REACT_BUILD_SCRIPT;
use crate::render::{
    build_mermaid_entry_source_with_palette, build_react_entry_harness, normalize_react_source,
    wrap_mermaid_bundle_html_with_palette, wrap_react_bundle_html_with_palette,
};
use crate::session::SandboxSessionScope;

pub const DEFAULT_WEB_IMAGE: &str = "rantai-sandbox-web:v1";
pub const DEFAULT_PYTHON_IMAGE: &str = "rantai-sandbox-py:v1";
pub const DEFAULT_PLAYWRIGHT_IMAGE: &str = "mcr.microsoft.com/playwright:v1.56.1-noble";
pub const MAX_LOG_BYTES: usize = 256 * 1024;
pub const MAX_OUTPUT_FILES: usize = 8;
pub const MAX_SINGLE_FILE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxBackendMode {
    /// Prefer CubeSandbox KVM microVM when configured and schedulable; fall back to hardened Docker.
    #[default]
    Auto,
    /// Require CubeSandbox KVM microVM strictly (fail closed if unavailable).
    CubeSandbox,
    /// Use hardened ephemeral Docker containers only.
    Docker,
}

impl SandboxBackendMode {
    #[must_use]
    pub fn from_env() -> Self {
        match std::env::var("RANTAI_SANDBOX_MODE")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("cubesandbox" | "e2b" | "kvm" | "microvm") => Self::CubeSandbox,
            Some("docker") => Self::Docker,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SandboxRuntimeConfig {
    pub mode: SandboxBackendMode,
    pub cubesandbox: Option<CubeSandboxConfig>,
    pub docker_bin: String,
    pub web_image: String,
    pub python_image: String,
    pub playwright_image: String,
    pub build_timeout: Duration,
    pub run_timeout: Duration,
    pub memory_limit: String,
    pub cpus: String,
    pub pids_limit: u32,
}

impl Default for SandboxRuntimeConfig {
    fn default() -> Self {
        Self {
            mode: SandboxBackendMode::from_env(),
            cubesandbox: CubeSandboxConfig::from_env(),
            docker_bin: std::env::var("RANTAI_SANDBOX_DOCKER_BIN")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "docker".to_owned()),
            web_image: std::env::var("RANTAI_SANDBOX_WEB_IMAGE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_WEB_IMAGE.to_owned()),
            python_image: std::env::var("RANTAI_SANDBOX_PYTHON_IMAGE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_PYTHON_IMAGE.to_owned()),
            playwright_image: std::env::var("RANTAI_SANDBOX_PLAYWRIGHT_IMAGE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_PLAYWRIGHT_IMAGE.to_owned()),
            build_timeout: Duration::from_secs(20),
            run_timeout: Duration::from_secs(15),
            memory_limit: "512m".to_owned(),
            cpus: "1".to_owned(),
            pids_limit: 64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodeLanguage {
    Python,
    Javascript,
    Typescript,
}

impl CodeLanguage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Javascript => "javascript",
            Self::Typescript => "typescript",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxRuntimeStatus {
    pub backend: String,
    pub cubesandbox_available: bool,
    pub cubesandbox_web_template_ready: bool,
    pub cubesandbox_python_template_ready: bool,
    pub cubesandbox_auto_pause: bool,
    pub cubesandbox_active_sessions: u32,
    pub docker_available: bool,
    pub web_image_ready: bool,
    pub python_image_ready: bool,
    pub playwright_image_ready: bool,
    pub web_image: String,
    pub python_image: String,
    pub isolation: String,
}

#[derive(Debug, Clone)]
pub struct BuiltPreview {
    pub html: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub struct SandboxOutputFile {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CodeRunResult {
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub outputs: Vec<SandboxOutputFile>,
    pub skipped_outputs: Vec<SkippedOutputFile>,
    /// The output directory could not be read after the run.
    pub outputs_unlisted: bool,
    /// The run's event stream ended without a valid terminal event.
    pub incomplete: bool,
    pub session_reused: bool,
    pub backend: String,
}

impl CodeRunResult {
    /// True when some produced files were not kept, so `outputs` is not the whole result.
    #[must_use]
    pub fn is_partial(&self) -> bool {
        self.outputs_unlisted || !self.skipped_outputs.is_empty()
    }
}

#[derive(Debug, Error)]
pub enum SandboxExecError {
    #[error("sandbox container runtime unavailable: {0}")]
    Unavailable(String),
    #[error("sandbox build failed: {0}")]
    BuildFailed(String),
    #[error("sandbox execution timed out after {0}s")]
    TimedOut(u64),
    #[error("sandbox I/O error: {0}")]
    Io(String),
}

struct ContainerSpec<'a> {
    image: &'a str,
    in_dir: &'a Path,
    out_dir: &'a Path,
    workdir: &'a str,
    extra_env: &'a [(&'a str, &'a str)],
    cmd_args: &'a [&'a str],
    wall_limit: Duration,
}

struct ContainerOutput {
    exit_code: i32,
    timed_out: bool,
    duration_ms: u64,
    stdout: String,
    stderr: String,
}

/// Unified ephemeral sandbox executor supporting Tencent CubeSandbox KVM microVMs and
/// hardened ephemeral Docker containers.
#[derive(Debug, Clone)]
pub struct DockerSandboxExecutor {
    config: SandboxRuntimeConfig,
    cube: Option<CubeSandboxClient>,
}

impl Default for DockerSandboxExecutor {
    fn default() -> Self {
        Self::new(SandboxRuntimeConfig::default())
    }
}

impl DockerSandboxExecutor {
    #[must_use]
    pub fn new(config: SandboxRuntimeConfig) -> Self {
        let cube = if config.mode == SandboxBackendMode::Docker {
            None
        } else {
            config
                .cubesandbox
                .clone()
                .map(|c| CubeSandboxClient::new(c, config.build_timeout, config.run_timeout))
        };
        Self { config, cube }
    }

    async fn image_exists(&self, image: &str) -> bool {
        Command::new(&self.config.docker_bin)
            .args(["image", "inspect", image])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .is_ok_and(|s| s.success())
    }

    pub async fn probe_status(&self) -> SandboxRuntimeStatus {
        let cube_probe = match self.cube.as_ref() {
            Some(c) => c.probe_templates().await,
            None => CubeSandboxProbe::default(),
        };
        let docker_available = if self.config.mode == SandboxBackendMode::CubeSandbox {
            false
        } else {
            Command::new(&self.config.docker_bin)
                .args(["info", "--format", "{{.ServerVersion}}"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success())
        };
        let (web_image_ready, python_image_ready, playwright_image_ready) = if docker_available {
            tokio::join!(
                self.image_exists(&self.config.web_image),
                self.image_exists(&self.config.python_image),
                self.image_exists(&self.config.playwright_image),
            )
        } else {
            (false, false, false)
        };
        let cube_ready = cube_probe.available
            && (cube_probe.web_template_ready || cube_probe.python_template_ready);
        let (backend, isolation) = if cube_ready {
            (
                "cubesandbox".to_owned(),
                "cubesandbox-kvm-microvm".to_owned(),
            )
        } else if docker_available {
            (
                "docker".to_owned(),
                "docker-rootless-none-ro-capdrop".to_owned(),
            )
        } else {
            ("unavailable".to_owned(), "none".to_owned())
        };
        SandboxRuntimeStatus {
            backend,
            cubesandbox_available: cube_probe.available,
            cubesandbox_web_template_ready: cube_probe.web_template_ready,
            cubesandbox_python_template_ready: cube_probe.python_template_ready,
            cubesandbox_auto_pause: self
                .cube
                .as_ref()
                .is_some_and(CubeSandboxClient::auto_pause_enabled),
            cubesandbox_active_sessions: self
                .cube
                .as_ref()
                .map_or(0, CubeSandboxClient::active_sessions),
            docker_available,
            web_image_ready: web_image_ready || cube_probe.web_template_ready,
            python_image_ready: python_image_ready || cube_probe.python_template_ready,
            playwright_image_ready,
            web_image: self.config.web_image.clone(),
            python_image: self.config.python_image.clone(),
            isolation,
        }
    }

    async fn create_job_dirs() -> Result<(PathBuf, PathBuf, PathBuf), SandboxExecError> {
        let root = std::env::temp_dir().join(format!("rantai-sbx-{}", Uuid::now_v7().simple()));
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        fs::create_dir_all(&in_dir)
            .await
            .map_err(|e| SandboxExecError::Io(e.to_string()))?;
        fs::create_dir_all(&out_dir)
            .await
            .map_err(|e| SandboxExecError::Io(e.to_string()))?;
        // Container runs as unprivileged 65532:65532; in_dir is mounted `:ro`, out_dir `:rw`.
        let _ = fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).await;
        let _ = fs::set_permissions(&in_dir, std::fs::Permissions::from_mode(0o755)).await;
        let _ = fs::set_permissions(&out_dir, std::fs::Permissions::from_mode(0o777)).await;
        Ok((root, in_dir, out_dir))
    }

    async fn run_hardened_container(
        &self,
        spec: &ContainerSpec<'_>,
    ) -> Result<ContainerOutput, SandboxExecError> {
        let name = format!("rantai-sbx-{}", Uuid::now_v7().simple());
        let mut cmd = Command::new(&self.config.docker_bin);
        cmd.arg("run")
            .arg("--rm")
            .arg("--name")
            .arg(&name)
            .arg("--network=none")
            .arg("--read-only")
            .arg("--cap-drop=ALL")
            .arg("--security-opt=no-new-privileges")
            .arg(format!("--pids-limit={}", self.config.pids_limit))
            .arg(format!("--memory={}", self.config.memory_limit))
            .arg(format!("--cpus={}", self.config.cpus))
            .arg("--user")
            .arg("65532:65532")
            .arg("--tmpfs")
            .arg("/tmp:rw,nosuid,size=64m")
            .arg("-v")
            .arg(format!("{}:/work/in:ro", spec.in_dir.display()))
            .arg("-v")
            .arg(format!("{}:/work/out:rw", spec.out_dir.display()))
            .arg("-w")
            .arg(spec.workdir);
        for (k, v) in spec.extra_env {
            cmd.arg("-e").arg(format!("{k}={v}"));
        }
        cmd.arg(spec.image);
        for a in spec.cmd_args {
            cmd.arg(a);
        }

        let started = Instant::now();
        let fut = cmd.output();
        match timeout(spec.wall_limit, fut).await {
            Ok(Ok(output)) => {
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let stdout = truncate_utf8(&output.stdout, MAX_LOG_BYTES / 2);
                let stderr = truncate_utf8(&output.stderr, MAX_LOG_BYTES / 2);
                Ok(ContainerOutput {
                    exit_code: output.status.code().unwrap_or(-1),
                    timed_out: false,
                    duration_ms,
                    stdout,
                    stderr,
                })
            }
            Ok(Err(err)) => Err(SandboxExecError::Unavailable(err.to_string())),
            Err(_) => {
                // Force-kill and reap the container immediately so zero zombies survive.
                let _ = Command::new(&self.config.docker_bin)
                    .args(["rm", "-f", &name])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .await;
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                Ok(ContainerOutput {
                    exit_code: 124,
                    timed_out: true,
                    duration_ms,
                    stdout: String::new(),
                    stderr: format!("Execution timed out after {}s", spec.wall_limit.as_secs()),
                })
            }
        }
    }

    /// Compiles a React/TSX artifact + offline Tailwind v4 CSS into a single self-contained HTML
    /// document inside CubeSandbox KVM microVM (when configured) or `--network=none --read-only` Docker.
    pub async fn build_react_preview(
        &self,
        source: &str,
        title: &str,
    ) -> Result<BuiltPreview, SandboxExecError> {
        self.build_react_preview_with_palette(source, title, &ResolvedDesignPalette::default())
            .await
    }

    /// Compiles React/TSX + Tailwind v4 with a resolved editorial / Design System palette.
    pub async fn build_react_preview_with_palette(
        &self,
        source: &str,
        title: &str,
        palette: &ResolvedDesignPalette,
    ) -> Result<BuiltPreview, SandboxExecError> {
        if let Some(cube) = self.cube.as_ref() {
            match cube
                .build_react_preview_with_palette(source, title, palette)
                .await
            {
                Ok(preview) => return Ok(preview),
                Err(SandboxExecError::Unavailable(_))
                    if self.config.mode == SandboxBackendMode::Auto => {}
                Err(err) => return Err(err),
            }
        } else if self.config.mode == SandboxBackendMode::CubeSandbox {
            return Err(SandboxExecError::Unavailable(
                "RANTAI_CUBESANDBOX_API_URL is not configured".to_owned(),
            ));
        }
        let (root, in_dir, out_dir) = Self::create_job_dirs().await?;
        let result = async {
            let user_tsx = normalize_react_source(source);
            fs::write(in_dir.join("user.tsx"), &user_tsx)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            fs::write(in_dir.join("entry.tsx"), build_react_entry_harness())
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            fs::write(in_dir.join("build.mjs"), REACT_BUILD_SCRIPT)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;

            let out = self
                .run_hardened_container(&ContainerSpec {
                    image: &self.config.web_image,
                    in_dir: &in_dir,
                    out_dir: &out_dir,
                    workdir: "/tmp",
                    extra_env: &[("HOME", "/tmp")],
                    cmd_args: &["bun", "/work/in/build.mjs"],
                    wall_limit: self.config.build_timeout,
                })
                .await?;
            if out.timed_out {
                return Err(SandboxExecError::TimedOut(
                    self.config.build_timeout.as_secs(),
                ));
            }
            if out.exit_code != 0 {
                let msg = if out.stderr.trim().is_empty() {
                    out.stdout.trim().to_owned()
                } else {
                    out.stderr.trim().to_owned()
                };
                return Err(SandboxExecError::BuildFailed(msg));
            }
            let bundle_js = fs::read_to_string(out_dir.join("bundle.js"))
                .await
                .map_err(|e| SandboxExecError::BuildFailed(e.to_string()))?;
            let compiled_css = fs::read_to_string(out_dir.join("styles.css"))
                .await
                .map_err(|e| {
                    SandboxExecError::BuildFailed(format!("Tailwind CSS output missing: {e}"))
                })?;
            let html =
                wrap_react_bundle_html_with_palette(title, &compiled_css, &bundle_js, palette);
            Ok(BuiltPreview {
                html,
                duration_ms: out.duration_ms,
            })
        }
        .await;
        let _ = fs::remove_dir_all(&root).await;
        result
    }

    /// Compiles an offline interactive Mermaid v11 viewer HTML bundle inside CubeSandbox KVM
    /// microVM (when configured) or `--network=none` Docker.
    pub async fn build_mermaid_preview(
        &self,
        diagram_source: &str,
        title: &str,
    ) -> Result<BuiltPreview, SandboxExecError> {
        self.build_mermaid_preview_with_palette(
            diagram_source,
            title,
            &ResolvedDesignPalette::default(),
        )
        .await
    }

    /// Compiles an offline Mermaid v11 viewer styled with the resolved editorial / Design System palette.
    pub async fn build_mermaid_preview_with_palette(
        &self,
        diagram_source: &str,
        title: &str,
        palette: &ResolvedDesignPalette,
    ) -> Result<BuiltPreview, SandboxExecError> {
        if let Some(cube) = self.cube.as_ref() {
            match cube
                .build_mermaid_preview_with_palette(diagram_source, title, palette)
                .await
            {
                Ok(preview) => return Ok(preview),
                Err(SandboxExecError::Unavailable(_))
                    if self.config.mode == SandboxBackendMode::Auto => {}
                Err(err) => return Err(err),
            }
        } else if self.config.mode == SandboxBackendMode::CubeSandbox {
            return Err(SandboxExecError::Unavailable(
                "RANTAI_CUBESANDBOX_API_URL is not configured".to_owned(),
            ));
        }
        let (root, in_dir, out_dir) = Self::create_job_dirs().await?;
        let result = async {
            let entry = build_mermaid_entry_source_with_palette(diagram_source, palette);
            fs::write(in_dir.join("mermaid_entry.ts"), entry)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            let out = self
                .run_hardened_container(&ContainerSpec {
                    image: &self.config.web_image,
                    in_dir: &in_dir,
                    out_dir: &out_dir,
                    workdir: "/tmp",
                    extra_env: &[("HOME", "/tmp")],
                    cmd_args: &[
                        "bun",
                        "build",
                        "/work/in/mermaid_entry.ts",
                        "--bundle",
                        "--format=iife",
                        "--minify",
                        "--outfile=/work/out/mermaid.js",
                    ],
                    wall_limit: self.config.build_timeout,
                })
                .await?;
            if out.timed_out {
                return Err(SandboxExecError::TimedOut(
                    self.config.build_timeout.as_secs(),
                ));
            }
            if out.exit_code != 0 {
                return Err(SandboxExecError::BuildFailed(out.stderr));
            }
            let bundle_js = fs::read_to_string(out_dir.join("mermaid.js"))
                .await
                .map_err(|e| SandboxExecError::BuildFailed(e.to_string()))?;
            Ok(BuiltPreview {
                html: wrap_mermaid_bundle_html_with_palette(title, &bundle_js, palette),
                duration_ms: out.duration_ms,
            })
        }
        .await;
        let _ = fs::remove_dir_all(&root).await;
        result
    }

    /// Runs user Python, JavaScript, or TypeScript code inside a persistent, tenant-scoped
    /// CubeSandbox KVM microVM with auto-pause (`onTimeout: "pause"`, `autoResume: true`).
    /// Falls back to an ephemeral hardened Docker container in `Auto` mode when CubeSandbox is
    /// unavailable.
    pub async fn run_code_in_session(
        &self,
        scope: &SandboxSessionScope,
        language: CodeLanguage,
        source: &str,
        reset_session: bool,
    ) -> Result<CodeRunResult, SandboxExecError> {
        if let Some(cube) = self.cube.as_ref() {
            match cube
                .run_code_in_session(scope, language, source, reset_session)
                .await
            {
                Ok(res) => return Ok(res),
                Err(SandboxExecError::Unavailable(_))
                    if self.config.mode == SandboxBackendMode::Auto => {}
                Err(err) => return Err(err),
            }
        } else if self.config.mode == SandboxBackendMode::CubeSandbox {
            return Err(SandboxExecError::Unavailable(
                "RANTAI_CUBESANDBOX_API_URL is not configured".to_owned(),
            ));
        }
        self.run_code_in_docker(language, source).await
    }

    /// Immediately pauses any CubeSandbox microVM(s) belonging to the caller's session scope.
    pub async fn pause_session(&self, scope: &SandboxSessionScope) -> usize {
        match self.cube.as_ref() {
            Some(cube) => cube.pause_session(scope).await,
            None => 0,
        }
    }

    /// Destroys any CubeSandbox microVM(s) belonging to the caller's session scope.
    pub async fn destroy_session(&self, scope: &SandboxSessionScope) -> usize {
        match self.cube.as_ref() {
            Some(cube) => cube.destroy_session(scope).await,
            None => 0,
        }
    }

    /// Runs user Python, JavaScript, or TypeScript code inside CubeSandbox KVM microVM (when
    /// configured) or a hardened `--network=none` Docker container and collects bounded stdout/stderr
    /// plus regular output files (e.g. PNG charts).
    pub async fn run_code(
        &self,
        language: CodeLanguage,
        source: &str,
    ) -> Result<CodeRunResult, SandboxExecError> {
        if let Some(cube) = self.cube.as_ref() {
            match cube.run_code(language, source).await {
                Ok(res) => return Ok(res),
                Err(SandboxExecError::Unavailable(_))
                    if self.config.mode == SandboxBackendMode::Auto => {}
                Err(err) => return Err(err),
            }
        } else if self.config.mode == SandboxBackendMode::CubeSandbox {
            return Err(SandboxExecError::Unavailable(
                "RANTAI_CUBESANDBOX_API_URL is not configured".to_owned(),
            ));
        }
        self.run_code_in_docker(language, source).await
    }

    async fn run_code_in_docker(
        &self,
        language: CodeLanguage,
        source: &str,
    ) -> Result<CodeRunResult, SandboxExecError> {
        let (root, in_dir, out_dir) = Self::create_job_dirs().await?;
        let result = async {
            let (image, filename, env_pairs, args): (&str, &str, Vec<(&str, &str)>, Vec<&str>) =
                match language {
                    CodeLanguage::Python => (
                        &self.config.python_image,
                        "main.py",
                        vec![
                            ("MPLBACKEND", "Agg"),
                            ("MPLCONFIGDIR", "/tmp/mpl"),
                            ("HOME", "/tmp"),
                            ("OUT_DIR", "/work/out"),
                        ],
                        vec!["python3", "/work/in/main.py"],
                    ),
                    CodeLanguage::Javascript => (
                        &self.config.web_image,
                        "main.js",
                        vec![("HOME", "/tmp"), ("OUT_DIR", "/work/out")],
                        vec!["bun", "run", "/work/in/main.js"],
                    ),
                    CodeLanguage::Typescript => (
                        &self.config.web_image,
                        "main.ts",
                        vec![("HOME", "/tmp"), ("OUT_DIR", "/work/out")],
                        vec!["bun", "run", "/work/in/main.ts"],
                    ),
                };
            fs::write(in_dir.join(filename), source)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;

            let out = self
                .run_hardened_container(&ContainerSpec {
                    image,
                    in_dir: &in_dir,
                    out_dir: &out_dir,
                    workdir: "/work/out",
                    extra_env: &env_pairs,
                    cmd_args: &args,
                    wall_limit: self.config.run_timeout,
                })
                .await?;
            let collected = collect_output_files(&out_dir).await;
            Ok(CodeRunResult {
                exit_code: out.exit_code,
                timed_out: out.timed_out,
                duration_ms: out.duration_ms,
                stdout: out.stdout,
                stderr: out.stderr,
                outputs: collected.files,
                skipped_outputs: collected.skipped,
                outputs_unlisted: collected.unlisted,
                incomplete: false,
                session_reused: false,
                backend: "docker".to_owned(),
            })
        }
        .await;
        let _ = fs::remove_dir_all(&root).await;
        result
    }

    /// Runs a real headless Chromium layout audit of a rendered 16:9 `DeckDocument` inside
    /// `mcr.microsoft.com/playwright:v1.56.1-noble` with `--network=none`.
    pub async fn audit_deck_in_browser(
        &self,
        deck: &DeckDocument,
    ) -> Result<LayoutAuditReport, SandboxExecError> {
        self.audit_deck_in_browser_with_palette(deck, &ResolvedDesignPalette::default())
            .await
    }

    /// Runs the headless Chromium deck layout audit with the version's saved design palette.
    pub async fn audit_deck_in_browser_with_palette(
        &self,
        deck: &DeckDocument,
        palette: &ResolvedDesignPalette,
    ) -> Result<LayoutAuditReport, SandboxExecError> {
        let (root, in_dir, out_dir) = Self::create_job_dirs().await?;
        let result = async {
            let html = crate::render::render_deck_html_with_palette(deck, false, palette);
            fs::write(in_dir.join("deck.html"), &html)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            fs::write(in_dir.join("audit.mjs"), DECK_AUDIT_SCRIPT)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            let name = format!("rantai-audit-{}", Uuid::now_v7().simple());
            let mut cmd = Command::new(&self.config.docker_bin);
            cmd.args([
                "run",
                "--rm",
                "--name",
                &name,
                "--network=none",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--pids-limit=128",
                "--memory=1g",
                "--cpus=1",
                "--shm-size=256m",
                "-v",
                &format!("{}:/work/in:ro", in_dir.display()),
                "-v",
                &format!("{}:/work/out:rw", out_dir.display()),
                &self.config.playwright_image,
                "node",
                "/work/in/audit.mjs",
            ]);
            let output = match timeout(Duration::from_secs(20), cmd.output()).await {
                Ok(Ok(o)) => o,
                Ok(Err(e)) => return Err(SandboxExecError::Unavailable(e.to_string())),
                Err(_) => {
                    let _ = Command::new(&self.config.docker_bin)
                        .args(["rm", "-f", &name])
                        .status()
                        .await;
                    return Err(SandboxExecError::TimedOut(20));
                }
            };
            if !output.status.success() {
                let err = truncate_utf8(&output.stderr, 4096);
                return Err(SandboxExecError::BuildFailed(err));
            }
            let report_json = fs::read_to_string(out_dir.join("report.json"))
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            serde_json::from_str(&report_json)
                .map_err(|e| SandboxExecError::BuildFailed(e.to_string()))
        }
        .await;
        let _ = fs::remove_dir_all(&root).await;
        result
    }

    /// Opens a compiled preview in headless Chromium (offline, same CSP as the preview) and
    /// reports runtime errors and whether the page actually rendered something.
    pub async fn check_preview_in_browser(
        &self,
        html: &str,
    ) -> Result<PreviewCheckReport, SandboxExecError> {
        let (root, in_dir, out_dir) = Self::create_job_dirs().await?;
        let result = async {
            fs::write(in_dir.join("preview.html"), html)
                .await
                .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            fs::write(
                in_dir.join("check.mjs"),
                crate::preview_check::PREVIEW_CHECK_SCRIPT,
            )
            .await
            .map_err(|e| SandboxExecError::Io(e.to_string()))?;
            let name = format!("rantai-preview-{}", Uuid::now_v7().simple());
            let mut cmd = Command::new(&self.config.docker_bin);
            cmd.args([
                "run",
                "--rm",
                "--name",
                &name,
                "--network=none",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--pids-limit=128",
                "--memory=1g",
                "--cpus=1",
                "--shm-size=256m",
                "-v",
                &format!("{}:/work/in:ro", in_dir.display()),
                "-v",
                &format!("{}:/work/out:rw", out_dir.display()),
                &self.config.playwright_image,
                "node",
                "/work/in/check.mjs",
            ]);
            let output = match timeout(Duration::from_secs(20), cmd.output()).await {
                Ok(Ok(o)) => o,
                Ok(Err(e)) => return Err(SandboxExecError::Unavailable(e.to_string())),
                Err(_) => {
                    let _ = Command::new(&self.config.docker_bin)
                        .args(["rm", "-f", &name])
                        .status()
                        .await;
                    return Err(SandboxExecError::TimedOut(20));
                }
            };
            if !output.status.success() {
                let err = truncate_utf8(&output.stderr, 4096);
                return Err(SandboxExecError::Unavailable(err));
            }
            let report_json = fs::read_to_string(out_dir.join("report.json"))
                .await
                .map_err(|e| SandboxExecError::Unavailable(e.to_string()))?;
            serde_json::from_str(&report_json)
                .map_err(|e| SandboxExecError::Unavailable(e.to_string()))
        }
        .await;
        let _ = fs::remove_dir_all(&root).await;
        result
    }
}

pub(crate) fn truncate_utf8(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let slice = bytes.get(..max_bytes).unwrap_or(bytes);
    let mut s = String::from_utf8_lossy(slice).into_owned();
    s.push_str("\n...[output truncated]");
    s
}

const DECK_AUDIT_SCRIPT: &str = r#"import { spawn } from "child_process";
import { readdirSync, writeFileSync } from "fs";

function findChrome() {
  for (const dir of readdirSync("/ms-playwright")) {
    if (dir.startsWith("chromium-")) {
      return `/ms-playwright/${dir}/chrome-linux/chrome`;
    }
  }
  throw new Error("chromium binary not found under /ms-playwright");
}

const chrome = spawn(findChrome(), [
  "--headless=new",
  "--no-sandbox",
  "--disable-gpu",
  "--disable-dev-shm-usage",
  "--window-size=1280,720",
  "--remote-debugging-port=9222",
  "file:///work/in/deck.html",
], { stdio: "ignore" });

async function waitForTarget() {
  for (let i = 0; i < 40; i++) {
    try {
      const res = await fetch("http://127.0.0.1:9222/json/list");
      const list = await res.json();
      const page = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
      if (page) return page.webSocketDebuggerUrl;
    } catch {}
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error("timed out waiting for chromium CDP target");
}

try {
  const wsUrl = await waitForTarget();
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", reject, { once: true });
  });
  let id = 0;
  const pending = new Map();
  const consoleErrors = [];
  const uncaughtExceptions = [];
  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(String(ev.data));
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(new Error(msg.error.message));
      else resolve(msg.result);
    } else if (msg.method === "Runtime.exceptionThrown") {
      uncaughtExceptions.push(msg.params?.exceptionDetails?.text || "Uncaught exception");
    } else if (msg.method === "Runtime.consoleAPICalled" && msg.params?.type === "error") {
      const text = (msg.params.args || []).map((a) => a.value ?? a.description ?? "").join(" ");
      consoleErrors.push(text);
    }
  });
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    const reqId = ++id;
    pending.set(reqId, { resolve, reject });
    ws.send(JSON.stringify({ id: reqId, method, params }));
  });
  await send("Runtime.enable");
  await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false });
  await new Promise((r) => setTimeout(r, 350));
  const evalRes = await send("Runtime.evaluate", {
    awaitPromise: true,
    returnByValue: true,
    expression: `(async () => {
      await document.fonts.ready;
      const slides = Array.from(document.querySelectorAll(".slide"));
      let maxOverflow = 0;
      const clipped = [];
      for (let i = 0; i < slides.length; i++) {
        slides.forEach((s, idx) => s.classList.toggle("is-active", idx === i));
        const slide = slides[i];
        const rect = slide.getBoundingClientRect();
        const ov = Math.max(0, Math.round(slide.scrollWidth - slide.clientWidth));
        if (ov > maxOverflow) maxOverflow = ov;
        if (slide.scrollHeight > slide.clientHeight + 2) {
          clipped.push("slide-" + (i + 1) + ":vertical-overflow(" + Math.round(slide.scrollHeight - slide.clientHeight) + "px)");
        }
        for (const child of slide.querySelectorAll("h2,li,.metric-card")) {
          const cr = child.getBoundingClientRect();
          if (cr.right > rect.right + 2 || cr.bottom > rect.bottom + 2) {
            clipped.push("slide-" + (i + 1) + ":" + child.tagName.toLowerCase());
            break;
          }
        }
      }
      return { fontsReady: document.fonts.status === "loaded", horizontalOverflowPx: maxOverflow, clippedElements: clipped };
    })()`,
  });
  ws.close();
  const v = evalRes?.result?.value || { fontsReady: false, horizontalOverflowPx: 0, clippedElements: [] };
  writeFileSync("/work/out/report.json", JSON.stringify({
    fontsReady: Boolean(v.fontsReady),
    consoleErrors,
    uncaughtExceptions,
    horizontalOverflowPx: Number(v.horizontalOverflowPx || 0),
    clippedElements: Array.isArray(v.clippedElements) ? v.clippedElements : [],
  }));
} finally {
  chrome.kill("SIGKILL");
}
"#;
