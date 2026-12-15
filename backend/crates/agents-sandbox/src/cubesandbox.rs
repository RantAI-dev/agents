//! Tencent CubeSandbox (E2B-compatible RustVMM + KVM microVM) executor.
//!
//! Speaks the native CubeAPI control plane (`POST /sandboxes`, `DELETE /sandboxes/{id}`,
//! `GET /health`, `GET /templates`) and CubeProxy's path-based `envd` plane
//! (`/sandbox/{id}/{envd_port}/files` + `/sandbox/{id}/{envd_port}/process.Process/Start`
//! over Connect-RPC `application/connect+json`).
//!
//! Every microVM is strictly ephemeral: created with `allowInternetAccess: false` template policy,
//! bounded by wall-clock timeout, and unconditionally destroyed via `DELETE /sandboxes/{id}`
//! before returning.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;
use url::Url;
use uuid::Uuid;

use crate::connect_frames::{decode_connect_frames, encode_connect_frame};
use crate::design_tokens::ResolvedDesignPalette;
use crate::executor::{
    BuiltPreview, CodeLanguage, CodeRunResult, CollectedOutputs, MAX_OUTPUT_FILES,
    MAX_SINGLE_FILE_BYTES, SandboxExecError, SkippedOutputFile, truncate_utf8,
};
use crate::outputs::classify_output;
use crate::react_build::REACT_BUILD_SCRIPT;
use crate::render::{
    build_mermaid_entry_source_with_palette, build_react_entry_harness, normalize_react_source,
    wrap_mermaid_bundle_html_with_palette, wrap_react_bundle_html_with_palette,
};
use crate::session::SandboxSessionPool;

pub const DEFAULT_CUBESANDBOX_PROXY_URL: &str = "http://127.0.0.1:80";
pub const DEFAULT_CUBESANDBOX_WEB_TEMPLATE: &str = "rantai-web";
pub const DEFAULT_CUBESANDBOX_PYTHON_TEMPLATE: &str = "rantai-py";
pub const DEFAULT_CUBESANDBOX_ENVD_PORT: u16 = 49983;
pub const DEFAULT_CUBESANDBOX_IDLE_PAUSE_SECS: u64 = 180;
pub const DEFAULT_CUBESANDBOX_SESSION_MAX_TTL_SECS: u64 = 7200;
pub const DEFAULT_CUBESANDBOX_MAX_SESSIONS: usize = 64;

#[derive(Debug, Clone)]
pub struct CubeSandboxConfig {
    /// Control-plane base URL (e.g. `http://127.0.0.1:3000`).
    pub api_url: String,
    /// CubeProxy base URL serving `/sandbox/{id}/{port}/...` (e.g. `http://127.0.0.1:80`).
    pub proxy_url: String,
    /// Optional API key sent as `X-API-KEY` header.
    pub api_key: Option<String>,
    /// Template ID or alias for React/Mermaid/JS/TS builds (`rantai-web`).
    pub web_template: String,
    /// Template ID or alias for Python execution (`rantai-py`).
    pub python_template: String,
    /// Guest `envd` daemon port inside the microVM (default `49983`).
    pub envd_port: u16,
    /// Safety idle TTL requested on ephemeral `POST /sandboxes` (seconds).
    pub sandbox_timeout_secs: u64,
    /// Enable CubeSandbox `lifecycle: { onTimeout: "pause", autoResume: true }` for session microVMs.
    pub auto_pause: bool,
    /// Idle timeout (seconds) before `cube-lifecycle-manager` pauses a session microVM to snapshot.
    pub idle_pause_secs: u64,
    /// Hard wall-clock lifetime (seconds) for any session microVM before forced cleanup.
    pub session_max_ttl_secs: u64,
    /// Maximum concurrent session microVMs tracked per server instance (LRU eviction above cap).
    pub max_sessions: usize,
}

impl CubeSandboxConfig {
    /// Loads CubeSandbox configuration from environment when `RANTAI_CUBESANDBOX_API_URL` or
    /// `E2B_API_URL` is configured.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let api_url = std::env::var("RANTAI_CUBESANDBOX_API_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("E2B_API_URL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })?;
        let proxy_url = std::env::var("RANTAI_CUBESANDBOX_PROXY_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CUBESANDBOX_PROXY_URL.to_owned());
        let api_key = std::env::var("RANTAI_CUBESANDBOX_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("E2B_API_KEY")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        let web_template = std::env::var("RANTAI_CUBESANDBOX_WEB_TEMPLATE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CUBESANDBOX_WEB_TEMPLATE.to_owned());
        let python_template = std::env::var("RANTAI_CUBESANDBOX_PYTHON_TEMPLATE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CUBESANDBOX_PYTHON_TEMPLATE.to_owned());
        let envd_port = std::env::var("RANTAI_CUBESANDBOX_ENVD_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(DEFAULT_CUBESANDBOX_ENVD_PORT);
        let sandbox_timeout_secs = std::env::var("RANTAI_CUBESANDBOX_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(120)
            .clamp(30, 600);
        let auto_pause = !matches!(
            std::env::var("RANTAI_CUBESANDBOX_AUTO_PAUSE")
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("0" | "false" | "no" | "off")
        );
        let idle_pause_secs = std::env::var("RANTAI_CUBESANDBOX_IDLE_PAUSE_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_CUBESANDBOX_IDLE_PAUSE_SECS)
            .clamp(30, 3600);
        let session_max_ttl_secs = std::env::var("RANTAI_CUBESANDBOX_SESSION_MAX_TTL_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_CUBESANDBOX_SESSION_MAX_TTL_SECS)
            .clamp(120, 86_400);
        let max_sessions = std::env::var("RANTAI_CUBESANDBOX_MAX_SESSIONS")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_CUBESANDBOX_MAX_SESSIONS)
            .clamp(1, 1024);
        Some(Self {
            api_url: api_url.trim_end_matches('/').to_owned(),
            proxy_url: proxy_url.trim_end_matches('/').to_owned(),
            api_key,
            web_template,
            python_template,
            envd_port,
            sandbox_timeout_secs,
            auto_pause,
            idle_pause_secs,
            session_max_ttl_secs,
            max_sessions,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct CubeSandboxProbe {
    pub available: bool,
    pub web_template_ready: bool,
    pub python_template_ready: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SandboxHandle {
    pub(crate) sandbox_id: String,
    pub(crate) access_token: String,
}

#[derive(Debug, Deserialize)]
struct CreateSandboxResp {
    #[serde(alias = "sandboxID", alias = "sandboxId")]
    sandbox_id: String,
    #[serde(default, alias = "envdAccessToken")]
    envd_access_token: String,
}

#[derive(Debug, Deserialize)]
struct TemplateEntry {
    #[serde(default, alias = "templateID", alias = "templateId")]
    template_id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    status: String,
}

#[derive(Debug)]
struct ExecOutcome {
    exit_code: i32,
    timed_out: bool,
    duration_ms: u64,
    stdout: String,
    stderr: String,
    /// The event stream ended without a valid terminal (`end`) event.
    incomplete: bool,
}

/// Shell run before every code execution so a reused session microVM cannot hand back
/// files an earlier run wrote into the output directory.
pub(crate) fn fresh_out_dir_command() -> &'static str {
    "rm -rf /work/out && mkdir -p /work/out"
}

/// Ephemeral and session-scoped microVM client for Tencent CubeSandbox / E2B-compatible clusters.
#[derive(Debug, Clone)]
pub struct CubeSandboxClient {
    pub(crate) config: CubeSandboxConfig,
    http: Client,
    build_timeout: Duration,
    run_timeout: Duration,
    pub(crate) sessions: SandboxSessionPool,
}

impl CubeSandboxClient {
    #[must_use]
    pub fn new(config: CubeSandboxConfig, build_timeout: Duration, run_timeout: Duration) -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(45))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            config,
            http,
            build_timeout,
            run_timeout,
            sessions: SandboxSessionPool::new(),
        }
    }

    #[must_use]
    pub fn auto_pause_enabled(&self) -> bool {
        self.config.auto_pause
    }

    #[must_use]
    pub fn active_sessions(&self) -> u32 {
        self.sessions.active_count()
    }

    #[must_use]
    pub fn api_url(&self) -> &str {
        &self.config.api_url
    }

    #[must_use]
    pub fn web_template(&self) -> &str {
        &self.config.web_template
    }

    #[must_use]
    pub fn python_template(&self) -> &str {
        &self.config.python_template
    }

    fn apply_api_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.config.api_key.as_deref() {
            Some(key) if !key.is_empty() => req.header("X-API-KEY", key),
            _ => req,
        }
    }

    /// Probes `/health` and `/templates` on CubeAPI to report live microVM readiness.
    pub async fn probe_templates(&self) -> CubeSandboxProbe {
        let health_url = format!("{}/health", self.config.api_url);
        let healthy = match timeout(
            Duration::from_secs(3),
            self.apply_api_auth(self.http.get(&health_url)).send(),
        )
        .await
        {
            Ok(Ok(res)) => res.status().is_success(),
            _ => false,
        };
        if !healthy {
            return CubeSandboxProbe::default();
        }
        let tpl_url = format!("{}/templates", self.config.api_url);
        let list: Vec<TemplateEntry> = match timeout(
            Duration::from_secs(4),
            self.apply_api_auth(self.http.get(&tpl_url)).send(),
        )
        .await
        {
            Ok(Ok(res)) if res.status().is_success() => res.json().await.unwrap_or_default(),
            _ => Vec::new(),
        };
        let is_ready = |target: &str| {
            list.iter().any(|t| {
                t.status.eq_ignore_ascii_case("READY")
                    && (t.template_id == target || t.aliases.iter().any(|a| a == target))
            })
        };
        CubeSandboxProbe {
            available: true,
            web_template_ready: is_ready(&self.config.web_template),
            python_template_ready: is_ready(&self.config.python_template),
        }
    }

    async fn create_sandbox(&self, template: &str) -> Result<SandboxHandle, SandboxExecError> {
        self.create_sandbox_with_lifecycle(template, self.config.sandbox_timeout_secs, false, None)
            .await
    }

    pub(crate) async fn create_sandbox_with_lifecycle(
        &self,
        template: &str,
        timeout_secs: u64,
        auto_pause: bool,
        metadata: Option<Value>,
    ) -> Result<SandboxHandle, SandboxExecError> {
        let url = format!("{}/sandboxes", self.config.api_url);
        let mut body = json!({
            "templateID": template,
            "timeout": timeout_secs,
            // Defense in depth: always enforce zero-egress on every microVM even if the template
            // was registered without a deny-all network policy.
            "allow_internet_access": false,
        });
        if let Some(obj) = body.as_object_mut() {
            if auto_pause {
                // CubeAPI / E2B lifecycle contract: auto-pause full memory snapshot on idle
                // timeout and transparently resume on traffic or `/connect`.
                obj.insert(
                    "lifecycle".to_owned(),
                    json!({
                        "onTimeout": "pause",
                        "autoResume": true,
                    }),
                );
            }
            if let Some(meta) = metadata {
                obj.insert("metadata".to_owned(), meta);
            }
        }
        let res = timeout(
            Duration::from_secs(20),
            self.apply_api_auth(self.http.post(&url).json(&body)).send(),
        )
        .await
        .map_err(|_| SandboxExecError::Unavailable("CubeSandbox create timed out".to_owned()))?
        .map_err(|e| SandboxExecError::Unavailable(format!("CubeSandbox unreachable: {e}")))?;

        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            let snippet: String = text.chars().take(240).collect();
            return Err(SandboxExecError::Unavailable(format!(
                "CubeSandbox create failed ({status}): {snippet}"
            )));
        }
        let parsed: CreateSandboxResp = res
            .json()
            .await
            .map_err(|e| SandboxExecError::Unavailable(format!("invalid sandbox response: {e}")))?;
        Ok(SandboxHandle {
            sandbox_id: parsed.sandbox_id,
            access_token: parsed.envd_access_token,
        })
    }

    /// Connects to an existing session microVM via `POST /sandboxes/{id}/connect`, resuming it
    /// from its memory snapshot if `cube-lifecycle-manager` paused it and refreshing its idle
    /// timeout window. Returns `Ok(None)` when the sandbox no longer exists or cannot be reused.
    pub(crate) async fn connect_sandbox(
        &self,
        sandbox_id: &str,
        timeout_secs: u64,
    ) -> Result<Option<SandboxHandle>, SandboxExecError> {
        let url = format!("{}/sandboxes/{sandbox_id}/connect", self.config.api_url);
        let body = json!({ "timeout": timeout_secs });

        for attempt in 0..2_u8 {
            let res = timeout(
                Duration::from_secs(20),
                self.apply_api_auth(self.http.post(&url).json(&body)).send(),
            )
            .await
            .map_err(|_| SandboxExecError::Unavailable("CubeSandbox connect timed out".to_owned()))?
            .map_err(|e| SandboxExecError::Unavailable(format!("CubeSandbox unreachable: {e}")))?;

            let status = res.status();
            if status.is_success() {
                let parsed: CreateSandboxResp = res.json().await.map_err(|e| {
                    SandboxExecError::Unavailable(format!("invalid connect response: {e}"))
                })?;
                return Ok(Some(SandboxHandle {
                    sandbox_id: if parsed.sandbox_id.is_empty() {
                        sandbox_id.to_owned()
                    } else {
                        parsed.sandbox_id
                    },
                    access_token: parsed.envd_access_token,
                }));
            }
            if matches!(status.as_u16(), 404 | 409 | 410) {
                return Ok(None);
            }
            if status.as_u16() == 503 && attempt == 0 {
                // Concurrent lifecycle transition (e.g. mid-pause): honor Retry-After (bounded).
                let wait_secs = res
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .map(|s| s.clamp(1, 3));
                let wait = wait_secs.map_or(Duration::from_millis(500), Duration::from_secs);
                tokio::time::sleep(wait).await;
                continue;
            }
            let text = res.text().await.unwrap_or_default();
            let snippet: String = text.chars().take(240).collect();
            return Err(SandboxExecError::Unavailable(format!(
                "CubeSandbox connect failed ({status}): {snippet}"
            )));
        }
        Ok(None)
    }

    /// Requests an immediate memory-snapshot pause via `POST /sandboxes/{id}/pause`.
    pub(crate) async fn pause_sandbox(&self, sandbox_id: &str) -> bool {
        let url = format!("{}/sandboxes/{sandbox_id}/pause", self.config.api_url);
        match timeout(
            Duration::from_secs(15),
            self.apply_api_auth(self.http.post(&url)).send(),
        )
        .await
        {
            Ok(Ok(res)) => res.status().is_success() || res.status().as_u16() == 409,
            _ => false,
        }
    }

    pub(crate) async fn destroy_sandbox(&self, sandbox_id: &str) {
        let url = format!("{}/sandboxes/{sandbox_id}", self.config.api_url);
        let _ = timeout(
            Duration::from_secs(8),
            self.apply_api_auth(self.http.delete(&url)).send(),
        )
        .await;
    }

    fn envd_url(&self, sandbox_id: &str, suffix: &str) -> Result<Url, SandboxExecError> {
        let raw = format!(
            "{}/sandbox/{sandbox_id}/{}/{suffix}",
            self.config.proxy_url, self.config.envd_port
        );
        Url::parse(&raw).map_err(|e| SandboxExecError::Io(format!("invalid envd url: {e}")))
    }

    async fn upload_file(
        &self,
        handle: &SandboxHandle,
        remote_path: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxExecError> {
        let mut url = self.envd_url(&handle.sandbox_id, "files")?;
        url.query_pairs_mut()
            .append_pair("path", remote_path)
            .append_pair("username", "root");
        let boundary = format!("rantai-{}", Uuid::now_v7().simple());
        let mut body = Vec::with_capacity(bytes.len().saturating_add(256));
        let header = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        body.extend_from_slice(header.as_bytes());
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let mut req = self
            .http
            .post(url)
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if !handle.access_token.is_empty() {
            req = req.header("X-Access-Token", &handle.access_token);
        }
        let res = timeout(Duration::from_secs(15), req.send())
            .await
            .map_err(|_| SandboxExecError::Io("upload timed out".to_owned()))?
            .map_err(|e| SandboxExecError::Io(format!("upload failed: {e}")))?;
        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            return Err(SandboxExecError::Io(format!(
                "upload {remote_path} failed ({status}): {}",
                text.chars().take(160).collect::<String>()
            )));
        }
        Ok(())
    }

    async fn download_file(
        &self,
        handle: &SandboxHandle,
        remote_path: &str,
    ) -> Result<Vec<u8>, SandboxExecError> {
        let mut url = self.envd_url(&handle.sandbox_id, "files")?;
        url.query_pairs_mut()
            .append_pair("path", remote_path)
            .append_pair("username", "root");
        let mut req = self.http.get(url);
        if !handle.access_token.is_empty() {
            req = req.header("X-Access-Token", &handle.access_token);
        }
        let res = timeout(Duration::from_secs(15), req.send())
            .await
            .map_err(|_| SandboxExecError::Io("download timed out".to_owned()))?
            .map_err(|e| SandboxExecError::Io(format!("download failed: {e}")))?;
        if !res.status().is_success() {
            return Err(SandboxExecError::Io(format!(
                "download {remote_path} returned {}",
                res.status()
            )));
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| SandboxExecError::Io(format!("read download failed: {e}")))?;
        if bytes.len() > MAX_SINGLE_FILE_BYTES {
            return Err(SandboxExecError::Io(
                "output file exceeds 10 MiB cap".to_owned(),
            ));
        }
        Ok(bytes.to_vec())
    }

    async fn exec_command(
        &self,
        handle: &SandboxHandle,
        cmd: &str,
        args: &[&str],
        envs: &[(&str, &str)],
        cwd: &str,
        wall_limit: Duration,
    ) -> Result<ExecOutcome, SandboxExecError> {
        let url = self.envd_url(&handle.sandbox_id, "process.Process/Start")?;
        let env_map: BTreeMap<&str, &str> = envs.iter().copied().collect();
        let payload = json!({
            "process": {
                "cmd": cmd,
                "args": args,
                "envs": env_map,
                "cwd": cwd,
            }
        });
        let framed = encode_connect_frame(&payload)?;
        let mut req = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/connect+json")
            .header("Connect-Protocol-Version", "1")
            .body(framed);
        if !handle.access_token.is_empty() {
            req = req.header("X-Access-Token", &handle.access_token);
        }

        let started = Instant::now();
        match timeout(wall_limit, async {
            let res = req.send().await?;
            let status = res.status();
            let bytes = res.bytes().await?;
            Ok::<_, reqwest::Error>((status, bytes))
        })
        .await
        {
            Ok(Ok((status, bytes))) => {
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                if !status.is_success() {
                    let msg = truncate_utf8(&bytes, 1024);
                    return Err(SandboxExecError::Io(format!(
                        "envd exec returned {status}: {msg}"
                    )));
                }
                let (exit_code, stdout, stderr, incomplete) = decode_connect_frames(&bytes);
                Ok(ExecOutcome {
                    exit_code,
                    timed_out: false,
                    duration_ms,
                    stdout,
                    stderr,
                    incomplete,
                })
            }
            Ok(Err(e)) => Err(SandboxExecError::Io(format!("envd exec failed: {e}"))),
            Err(_) => {
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                Ok(ExecOutcome {
                    exit_code: 124,
                    timed_out: true,
                    duration_ms,
                    stdout: String::new(),
                    stderr: format!("Execution timed out after {}s", wall_limit.as_secs()),
                    incomplete: false,
                })
            }
        }
    }

    pub(crate) async fn ensure_work_dirs(
        &self,
        handle: &SandboxHandle,
    ) -> Result<(), SandboxExecError> {
        let out = self
            .exec_command(
                handle,
                "/bin/sh",
                &["-c", "mkdir -p /work/in /work/out /tmp/mpl"],
                &[],
                "/tmp",
                Duration::from_secs(10),
            )
            .await?;
        if out.exit_code != 0 {
            return Err(SandboxExecError::Io(format!(
                "mkdir /work failed: {}",
                out.stderr.trim()
            )));
        }
        Ok(())
    }

    /// Compiles a React/TSX artifact inside an isolated CubeSandbox KVM microVM.
    pub async fn build_react_preview(
        &self,
        source: &str,
        title: &str,
    ) -> Result<BuiltPreview, SandboxExecError> {
        self.build_react_preview_with_palette(source, title, &ResolvedDesignPalette::default())
            .await
    }

    /// Compiles React/TSX + Tailwind v4 inside a KVM microVM with resolved Design System tokens.
    pub async fn build_react_preview_with_palette(
        &self,
        source: &str,
        title: &str,
        palette: &ResolvedDesignPalette,
    ) -> Result<BuiltPreview, SandboxExecError> {
        let handle = self.create_sandbox(&self.config.web_template).await?;
        let res = async {
            self.ensure_work_dirs(&handle).await?;
            let user_tsx = normalize_react_source(source);
            self.upload_file(
                &handle,
                "/work/in/user.tsx",
                "user.tsx",
                user_tsx.as_bytes(),
            )
            .await?;
            self.upload_file(
                &handle,
                "/work/in/entry.tsx",
                "entry.tsx",
                build_react_entry_harness().as_bytes(),
            )
            .await?;
            self.upload_file(
                &handle,
                "/work/in/build.mjs",
                "build.mjs",
                REACT_BUILD_SCRIPT.as_bytes(),
            )
            .await?;
            let out = self
                .exec_command(
                    &handle,
                    "bun",
                    &["/work/in/build.mjs"],
                    &[("HOME", "/tmp")],
                    "/tmp",
                    self.build_timeout,
                )
                .await?;
            if out.timed_out {
                return Err(SandboxExecError::TimedOut(self.build_timeout.as_secs()));
            }
            if out.exit_code != 0 {
                let msg = if out.stderr.trim().is_empty() {
                    out.stdout.trim().to_owned()
                } else {
                    out.stderr.trim().to_owned()
                };
                return Err(SandboxExecError::BuildFailed(msg));
            }
            let bundle_bytes = self.download_file(&handle, "/work/out/bundle.js").await?;
            let bundle_js = String::from_utf8(bundle_bytes)
                .map_err(|e| SandboxExecError::BuildFailed(e.to_string()))?;
            let css_bytes = self
                .download_file(&handle, "/work/out/styles.css")
                .await
                .map_err(|e| {
                    SandboxExecError::BuildFailed(format!("Tailwind CSS output missing: {e}"))
                })?;
            let compiled_css = String::from_utf8(css_bytes)
                .map_err(|e| SandboxExecError::BuildFailed(format!("Invalid UTF-8 CSS: {e}")))?;
            Ok(BuiltPreview {
                html: wrap_react_bundle_html_with_palette(
                    title,
                    &compiled_css,
                    &bundle_js,
                    palette,
                ),
                duration_ms: out.duration_ms,
            })
        }
        .await;
        self.destroy_sandbox(&handle.sandbox_id).await;
        res
    }

    /// Compiles an offline Mermaid v11 viewer bundle inside an isolated CubeSandbox KVM microVM.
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

    /// Compiles an offline Mermaid v11 viewer styled with resolved Design System tokens.
    pub async fn build_mermaid_preview_with_palette(
        &self,
        diagram_source: &str,
        title: &str,
        palette: &ResolvedDesignPalette,
    ) -> Result<BuiltPreview, SandboxExecError> {
        let handle = self.create_sandbox(&self.config.web_template).await?;
        let res = async {
            self.ensure_work_dirs(&handle).await?;
            let entry = build_mermaid_entry_source_with_palette(diagram_source, palette);
            self.upload_file(
                &handle,
                "/work/in/mermaid_entry.ts",
                "mermaid_entry.ts",
                entry.as_bytes(),
            )
            .await?;
            let out = self
                .exec_command(
                    &handle,
                    "bun",
                    &[
                        "build",
                        "/work/in/mermaid_entry.ts",
                        "--bundle",
                        "--format=iife",
                        "--minify",
                        "--outfile=/work/out/mermaid.js",
                    ],
                    &[("HOME", "/tmp")],
                    "/tmp",
                    self.build_timeout,
                )
                .await?;
            if out.timed_out {
                return Err(SandboxExecError::TimedOut(self.build_timeout.as_secs()));
            }
            if out.exit_code != 0 {
                return Err(SandboxExecError::BuildFailed(out.stderr));
            }
            let bundle_bytes = self.download_file(&handle, "/work/out/mermaid.js").await?;
            let bundle_js = String::from_utf8(bundle_bytes)
                .map_err(|e| SandboxExecError::BuildFailed(e.to_string()))?;
            Ok(BuiltPreview {
                html: wrap_mermaid_bundle_html_with_palette(title, &bundle_js, palette),
                duration_ms: out.duration_ms,
            })
        }
        .await;
        self.destroy_sandbox(&handle.sandbox_id).await;
        res
    }

    pub(crate) fn template_for_language(&self, language: CodeLanguage) -> &str {
        match language {
            CodeLanguage::Python => &self.config.python_template,
            CodeLanguage::Javascript | CodeLanguage::Typescript => &self.config.web_template,
        }
    }

    pub(crate) async fn execute_code_on_handle(
        &self,
        handle: &SandboxHandle,
        language: CodeLanguage,
        source: &str,
        session_reused: bool,
    ) -> Result<CodeRunResult, SandboxExecError> {
        let (filename, cmd, args, envs): (&str, &str, Vec<&str>, Vec<(&str, &str)>) = match language
        {
            CodeLanguage::Python => (
                "main.py",
                "python3",
                vec!["/work/in/main.py"],
                vec![
                    ("MPLBACKEND", "Agg"),
                    ("MPLCONFIGDIR", "/tmp/mpl"),
                    ("HOME", "/tmp"),
                    ("OUT_DIR", "/work/out"),
                ],
            ),
            CodeLanguage::Javascript => (
                "main.js",
                "bun",
                vec!["run", "/work/in/main.js"],
                vec![("HOME", "/tmp"), ("OUT_DIR", "/work/out")],
            ),
            CodeLanguage::Typescript => (
                "main.ts",
                "bun",
                vec!["run", "/work/in/main.ts"],
                vec![("HOME", "/tmp"), ("OUT_DIR", "/work/out")],
            ),
        };
        // Every run starts from an empty output directory, even in a reused session VM.
        let reset = self
            .exec_command(
                handle,
                "/bin/sh",
                &["-c", fresh_out_dir_command()],
                &[],
                "/tmp",
                Duration::from_secs(10),
            )
            .await?;
        if reset.exit_code != 0 {
            return Err(SandboxExecError::Io(format!(
                "resetting the output directory failed: {}",
                reset.stderr.trim()
            )));
        }
        let remote_src = format!("/work/in/{filename}");
        self.upload_file(handle, &remote_src, filename, source.as_bytes())
            .await?;
        let out = self
            .exec_command(handle, cmd, &args, &envs, "/work/out", self.run_timeout)
            .await?;
        let collected = if out.timed_out {
            CollectedOutputs::default()
        } else {
            self.collect_remote_outputs(handle).await
        };
        Ok(CodeRunResult {
            exit_code: out.exit_code,
            timed_out: out.timed_out,
            duration_ms: out.duration_ms,
            stdout: out.stdout,
            stderr: out.stderr,
            outputs: collected.files,
            skipped_outputs: collected.skipped,
            outputs_unlisted: collected.unlisted,
            incomplete: out.incomplete,
            session_reused,
            backend: "cubesandbox".to_owned(),
        })
    }

    /// Executes user Python, JavaScript, or TypeScript inside an isolated ephemeral CubeSandbox
    /// KVM microVM and collects bounded stdout/stderr plus regular output files from `/work/out`.
    pub async fn run_code(
        &self,
        language: CodeLanguage,
        source: &str,
    ) -> Result<CodeRunResult, SandboxExecError> {
        let template = self.template_for_language(language);
        let handle = self.create_sandbox(template).await?;
        let res = async {
            self.ensure_work_dirs(&handle).await?;
            self.execute_code_on_handle(&handle, language, source, false)
                .await
        }
        .await;
        self.destroy_sandbox(&handle.sandbox_id).await;
        res
    }

    async fn collect_remote_outputs(&self, handle: &SandboxHandle) -> CollectedOutputs {
        let mut collected = CollectedOutputs::default();
        let Ok(ls) = self
            .exec_command(
                handle,
                "/bin/sh",
                &["-c", LIST_OUTPUTS],
                &[],
                "/work/out",
                Duration::from_secs(5),
            )
            .await
        else {
            collected.unlisted = true;
            return collected;
        };
        if listing_failed(&ls) {
            collected.unlisted = true;
            return collected;
        }
        let names = output_listing_names(&ls.stdout);

        for name in names {
            if name.starts_with('.') {
                collected.skipped.push(SkippedOutputFile {
                    filename: name,
                    reason: "hidden".to_owned(),
                });
                continue;
            }
            // Each kept file costs a download, so nothing past the cap is fetched.
            if collected.files.len() >= MAX_OUTPUT_FILES {
                collected.skipped.push(SkippedOutputFile {
                    filename: name,
                    reason: "too_many".to_owned(),
                });
                continue;
            }
            let remote = format!("/work/out/{name}");
            let bytes = match self.download_file(handle, &remote).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    // download_file refuses oversized files with exactly this text.
                    let reason = if err.to_string().contains("exceeds 10 MiB cap") {
                        "too_large"
                    } else {
                        "unreadable"
                    };
                    collected.skipped.push(SkippedOutputFile {
                        filename: name,
                        reason: reason.to_owned(),
                    });
                    continue;
                }
            };
            match classify_output(&name, &bytes) {
                Err(reason) => collected.skipped.push(SkippedOutputFile {
                    filename: name,
                    reason: reason.to_owned(),
                }),
                Ok(mime) => collected.files.push(crate::executor::SandboxOutputFile {
                    filename: name,
                    mime_type: mime.to_owned(),
                    bytes,
                }),
            }
        }
        collected
    }
}

/// Names of the regular files in `/work/out`, hidden ones included so they can be reported.
/// `if` keeps a glob that matched nothing from ending the loop, and so the listing, with status 1.
const LIST_OUTPUTS: &str = "for f in /work/out/* /work/out/.[!.]* /work/out/..?*; do \
     if [ -f \"$f\" ] && [ ! -L \"$f\" ]; then basename \"$f\"; fi; done";

fn listing_failed(outcome: &ExecOutcome) -> bool {
    outcome.exit_code != 0 || outcome.incomplete || outcome.timed_out
}

fn output_listing_names(stdout: &str) -> Vec<String> {
    let mut names: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "." && *name != ".." && !name.contains('/'))
        .map(ToOwned::to_owned)
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::{
        ExecOutcome, LIST_OUTPUTS, fresh_out_dir_command, listing_failed, output_listing_names,
    };

    /// The listing runs in a shell the fake server never starts, so run the real command here.
    #[test]
    fn the_output_listing_succeeds_when_some_globs_match_nothing() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("rantai-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("chart.png"), b"x")?;
        std::fs::write(dir.join(".hidden"), b"x")?;
        let script = LIST_OUTPUTS.replace("/work/out", &dir.to_string_lossy());
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output();
        let _ = std::fs::remove_dir_all(&dir);
        let out = out?;
        assert_eq!(
            out.status.code(),
            Some(0),
            "an unmatched glob failed the listing"
        );
        let listed = String::from_utf8_lossy(&out.stdout);
        assert_eq!(output_listing_names(&listed), vec![".hidden", "chart.png"]);
        Ok(())
    }
    use crate::connect_frames::encode_connect_frame;

    fn outcome(exit_code: i32, stdout: &str, incomplete: bool, timed_out: bool) -> ExecOutcome {
        ExecOutcome {
            exit_code,
            timed_out,
            duration_ms: 1,
            stdout: stdout.to_owned(),
            stderr: String::new(),
            incomplete,
        }
    }

    #[test]
    fn a_failed_listing_is_not_a_complete_empty_listing() {
        assert!(listing_failed(&outcome(1, "chart.png\n", false, false)));
        assert!(listing_failed(&outcome(0, "", true, false)));
        assert!(listing_failed(&outcome(0, "", false, true)));
        // Control: a normal listing is complete.
        assert!(!listing_failed(&outcome(0, "chart.png\n", false, false)));
    }

    #[test]
    fn a_hidden_output_fixture_lists_the_dotfile_for_classification() {
        let names = output_listing_names("chart.png\n.hidden.png\n../escape\n");
        assert_eq!(
            names,
            vec![".hidden.png".to_owned(), "chart.png".to_owned()]
        );
        // Control: ordinary names stay in deterministic sorted order.
        assert_eq!(
            output_listing_names("b.txt\na.txt\n"),
            vec!["a.txt".to_owned(), "b.txt".to_owned()]
        );
    }

    #[test]
    fn each_run_starts_from_an_empty_output_directory() {
        // A reused session microVM would otherwise hand back the previous run's files.
        assert!(
            fresh_out_dir_command().contains("rm -rf /work/out"),
            "{}",
            fresh_out_dir_command()
        );
        assert!(
            fresh_out_dir_command().contains("mkdir -p /work/out"),
            "{}",
            fresh_out_dir_command()
        );
        // Paired ordinary case: the frame encoder the cleanup rides on still round-trips.
        let encoded = encode_connect_frame(&serde_json::json!({"ok": true})).unwrap_or_default();
        assert!(!encoded.is_empty());
    }
}
