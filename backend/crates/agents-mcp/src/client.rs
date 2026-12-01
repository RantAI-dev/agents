//! Hardened Streamable-HTTP JSON-RPC 2.0 MCP client (`initialize`, `tools/list`, `tools/call`).
//!
//! Public HTTPS endpoints are pinned through `agents-egress` (`EgressPolicy::default()`),
//! refusing private IPs, redirects, and DNS rebinding. Literal loopback URLs (`127.0.0.1` /
//! `localhost` / `[::1]`) are permitted ONLY when `allow_loopback_for_tests` is explicitly enabled.
//!
//! Protocol surface implemented here (MCP 2025-06-18 Streamable HTTP):
//! - `initialize` handshake, validating the JSON-RPC result before the session is marked usable;
//! - negotiated `MCP-Protocol-Version` header (`2025-06-18`, falling back to `2025-03-26`);
//! - `notifications/initialized`, tolerated against servers that do not implement it (`-32601`);
//! - a `404` on a read re-initializes the session once (the server expired `Mcp-Session-Id`);
//! - `close_session()` sends the spec's `DELETE` so a short-lived client does not leak sessions;
//! - streaming response reads capped at [`MAX_MCP_RESPONSE_BYTES`] *before* allocation;
//! - SSE framing that joins consecutive `data:` lines and validates the JSON-RPC `id`;
//! - `tools/list` cursor pagination that reports whether the walk was complete.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use agents_egress::{EgressError, EgressPolicy, build_pinned_client};
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, InvalidHeaderName,
    InvalidHeaderValue,
};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use uuid::Uuid;

use crate::sse::{jsonrpc_id_matches, read_capped, read_capped_json, read_sse_until_id};
use crate::tool::{McpRemoteTool, ToolListPageResult};

const MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Hard cap on one MCP response body (4 MiB). Large enough for real-world vendor catalogs (Notion,
/// GitHub, Atlassian `tools/list` and full-page `tools/call` payloads), while still enforced while
/// streaming so a hostile server cannot trigger unbounded allocation.
pub const MAX_MCP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Bound on `tools/list` cursor pages so a server cannot keep a sync loop alive forever.
const MAX_TOOL_LIST_PAGES: usize = 20;
/// Newest protocol revision this client implements; advertised in `initialize`.
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
/// Older revision still accepted from servers that have not upgraded.
const MCP_PROTOCOL_VERSION_FALLBACK: &str = "2025-03-26";
const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";

/// Header names that must never be forwarded to an MCP upstream. They either break framing
/// (`content-length`, `transfer-encoding`), smuggle ambient cookies/proxy credentials, or let a
/// caller rewrite the transport's own hop-by-hop headers and forwarded-for chain.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "proxy-authorization",
    "transfer-encoding",
    "content-length",
    "connection",
    "upgrade",
    "forwarded",
    "te",
    "trailer",
];

/// Optional authentication material attached to every MCP request.
///
/// This type is deliberately not `Serialize`/`Debug`: it carries bearer tokens and custom header
/// values that must never be logged, echoed in an error, or serialized into a DTO.
#[derive(Clone, Default)]
pub struct McpAuthHeaders {
    pub bearer_token: Option<String>,
    pub custom_headers: Vec<(String, String)>,
}

impl std::fmt::Debug for McpAuthHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpAuthHeaders")
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "custom_headers",
                &self
                    .custom_headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl McpAuthHeaders {
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn bearer(token: impl Into<String>) -> Self {
        Self {
            bearer_token: Some(token.into()),
            custom_headers: Vec::new(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bearer_token
            .as_deref()
            .is_none_or(|token| token.is_empty())
            && self.custom_headers.is_empty()
    }

    /// Rejects forbidden hop-by-hop / ambient-credential header names and malformed values.
    ///
    /// # Errors
    /// Returns [`McpClientError::InvalidHeader`] when a name or value is malformed or forbidden.
    pub fn validate(&self) -> Result<(), McpClientError> {
        if self.custom_headers.len() > 32 {
            return Err(McpClientError::InvalidConfig("too many custom headers"));
        }
        for (name, value) in &self.custom_headers {
            if is_forbidden_header(name) {
                return Err(McpClientError::InvalidHeader(name.clone()));
            }
            let parsed_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_: InvalidHeaderName| McpClientError::InvalidHeader(name.clone()))?;
            // `HeaderValue::from_str` also rejects embedded CR/LF, blocking header injection.
            HeaderValue::from_str(value).map_err(|_: InvalidHeaderValue| {
                McpClientError::InvalidHeader(parsed_name.as_str().to_owned())
            })?;
        }
        if self
            .bearer_token
            .as_deref()
            .is_some_and(|token| HeaderValue::from_str(&format!("Bearer {token}")).is_err())
        {
            return Err(McpClientError::InvalidConfig("invalid bearer token"));
        }
        Ok(())
    }
}

fn is_forbidden_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty()
        || FORBIDDEN_HEADERS.contains(&lower.as_str())
        || lower.starts_with("x-forwarded-")
}

#[derive(Debug, Error)]
pub enum McpClientError {
    #[error("egress policy rejected MCP endpoint")]
    Egress,
    #[error("MCP request timed out")]
    Timeout,
    #[error("MCP response exceeded {MAX_MCP_RESPONSE_BYTES} bytes")]
    ResponseTooLarge,
    #[error("MCP transport error: {0}")]
    Transport(String),
    #[error("MCP server returned HTTP {0}")]
    UpstreamStatus(u16),
    #[error("MCP JSON-RPC error: {0}")]
    JsonRpc(String),
    #[error("MCP server does not implement this JSON-RPC method")]
    JsonRpcMethodNotFound,
    #[error("invalid MCP response payload")]
    Decode,
    #[error("invalid MCP configuration")]
    InvalidConfig(&'static str),
    #[error("forbidden or malformed MCP header: {0}")]
    InvalidHeader(String),
}

impl From<EgressError> for McpClientError {
    fn from(_: EgressError) -> Self {
        Self::Egress
    }
}

pub(crate) fn map_transport(err: reqwest::Error) -> McpClientError {
    if err.is_timeout() {
        McpClientError::Timeout
    } else {
        McpClientError::Transport(err.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpCallOutput {
    /// `content` exactly as the server returned it.
    pub content: Value,
    /// MCP `structuredContent`, when the server provides one alongside `content`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    pub is_error: bool,
}

#[derive(Debug)]
pub struct McpHttpClient {
    endpoint: String,
    http: reqwest::Client,
    auth: McpAuthHeaders,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    initialized: AtomicBool,
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    let authority = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
        .unwrap_or(endpoint);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// What the transport should do when an upstream answers `404`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reinit {
    /// A safe read may re-run `initialize` once: the server expired our session.
    Allowed,
    /// A mutating call must never be replayed implicitly.
    Never,
}

impl McpHttpClient {
    /// Connects to a remote MCP endpoint with connection-time egress enforcement.
    ///
    /// # Errors
    /// Returns [`McpClientError::InvalidHeader`] for unsafe custom headers, and
    /// [`McpClientError::Egress`] when the endpoint fails the egress policy.
    pub async fn connect(
        endpoint: &str,
        auth: Option<McpAuthHeaders>,
        allow_loopback_for_tests: bool,
    ) -> Result<Self, McpClientError> {
        let auth = auth.unwrap_or_default();
        auth.validate()?;
        let trimmed = endpoint.trim().to_owned();
        let http = if allow_loopback_for_tests && is_loopback_endpoint(&trimmed) {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(MCP_REQUEST_TIMEOUT)
                .build()
                .map_err(|err| McpClientError::Transport(err.to_string()))?
        } else {
            let (pinned, _) = build_pinned_client(&trimmed, &EgressPolicy::default()).await?;
            pinned
        };
        Ok(Self {
            endpoint: trimmed,
            http,
            auth,
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            initialized: AtomicBool::new(false),
        })
    }

    fn session_id(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|guard| guard.clone())
    }

    fn set_session_id(&self, value: Option<String>) {
        if let Ok(mut guard) = self.session_id.lock() {
            *guard = value;
        }
    }

    fn protocol_version(&self) -> Option<String> {
        self.protocol_version
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    fn set_protocol_version(&self, value: Option<String>) {
        if let Ok(mut guard) = self.protocol_version.lock() {
            *guard = value;
        }
    }

    fn base_headers(&self) -> Result<HeaderMap, McpClientError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(version) = self.protocol_version()
            && let Ok(value) = HeaderValue::from_str(&version)
        {
            headers.insert(PROTOCOL_VERSION_HEADER, value);
        }
        if let Some(token) = self.auth.bearer_token.as_deref().filter(|t| !t.is_empty()) {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| McpClientError::InvalidConfig("invalid bearer token"))?;
            headers.insert(AUTHORIZATION, value);
        }
        for (name, value) in &self.auth.custom_headers {
            if is_forbidden_header(name) {
                return Err(McpClientError::InvalidHeader(name.clone()));
            }
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| McpClientError::InvalidHeader(name.clone()))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| McpClientError::InvalidHeader(name.as_str().to_owned()))?;
            headers.insert(name, value);
        }
        Ok(headers)
    }

    fn apply_session(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(session) = self.session_id()
            && let Ok(value) = HeaderValue::from_str(&session)
        {
            request = request.header(SESSION_HEADER, value);
        }
        request
    }

    /// Performs the MCP Streamable HTTP handshake exactly once and reports session support.
    ///
    /// The `initialize` result is validated before the client is marked initialized: a payload
    /// without a `result` object (or carrying a JSON-RPC error) is a decode error, not a session.
    /// Servers that answer `-32601 Method not found` are tolerated: the call falls back to legacy
    /// behaviour and still forwards `Mcp-Session-Id` if one was issued.
    ///
    /// # Errors
    /// Returns a transport/status/decode error; JSON-RPC `-32601` is intentionally not an error.
    pub async fn initialize(&self) -> Result<bool, McpClientError> {
        if self.initialized.load(Ordering::Acquire) {
            return Ok(self.session_id().is_some());
        }
        let id = Uuid::now_v7().to_string();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "rantai-agents", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let (headers, payload) = self.post_rpc(&body, Some(&id)).await?;
        let session = headers
            .get(SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let session_supported = session.is_some();
        let Some(payload) = payload else {
            return Err(McpClientError::Decode);
        };
        if let Some(error) = payload.get("error") {
            if error.get("code").and_then(Value::as_i64) == Some(-32601) {
                self.set_session_id(session);
                self.set_protocol_version(Some(MCP_PROTOCOL_VERSION.to_owned()));
                self.initialized.store(true, Ordering::Release);
                return Ok(session_supported);
            }
            return Err(McpClientError::JsonRpc(jsonrpc_message(error)));
        }
        // The result must be an object: a bare `{}` from a minimal server is accepted (and
        // negotiated down), but a missing or non-object result is a decode failure, and the
        // session is never marked initialized on it.
        let result = payload
            .get("result")
            .filter(|result| result.is_object())
            .ok_or(McpClientError::Decode)?;
        let negotiated = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(MCP_PROTOCOL_VERSION_FALLBACK);
        // The server's revision is echoed on every later request, as the spec requires. An
        // unknown revision is treated as the older one rather than trusted verbatim.
        let version = if negotiated == MCP_PROTOCOL_VERSION {
            MCP_PROTOCOL_VERSION
        } else {
            MCP_PROTOCOL_VERSION_FALLBACK
        };
        self.set_session_id(session);
        self.set_protocol_version(Some(version.to_owned()));
        self.initialized.store(true, Ordering::Release);
        // A failed `initialized` notification must never fail an otherwise valid handshake.
        let _ = self
            .post_notification("notifications/initialized", json!({}))
            .await;
        Ok(session_supported)
    }

    /// Terminates the upstream session with the spec's `DELETE`, ignoring every failure.
    ///
    /// Short-lived clients (one dispatch, one sync) call this so a chatty tenant cannot accumulate
    /// session state on a vendor. Failure is never surfaced: the work already succeeded.
    pub async fn close_session(&self) {
        let Some(session) = self.session_id() else {
            return;
        };
        let Ok(headers) = self.base_headers() else {
            return;
        };
        let Ok(value) = HeaderValue::from_str(&session) else {
            return;
        };
        let _ = self
            .http
            .delete(&self.endpoint)
            .timeout(MCP_REQUEST_TIMEOUT)
            .headers(headers)
            .header(SESSION_HEADER, value)
            .send()
            .await;
        self.set_session_id(None);
        self.initialized.store(false, Ordering::Release);
    }

    async fn ensure_initialized(&self) -> Result<(), McpClientError> {
        if self.initialized.load(Ordering::Acquire) {
            return Ok(());
        }
        self.initialize().await.map(|_| ())
    }

    async fn post_notification(&self, method: &str, params: Value) -> Result<(), McpClientError> {
        let body = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let request = self
            .http
            .post(&self.endpoint)
            .timeout(MCP_REQUEST_TIMEOUT)
            .headers(self.base_headers()?);
        let res = self
            .apply_session(request)
            .json(&body)
            .send()
            .await
            .map_err(map_transport)?;
        if !res.status().is_success() {
            return Err(McpClientError::UpstreamStatus(res.status().as_u16()));
        }
        // Drain under the same byte cap so a chatty server cannot stream forever at us.
        let _ = read_capped(res).await?;
        Ok(())
    }

    async fn post_rpc(
        &self,
        body: &Value,
        expected_id: Option<&str>,
    ) -> Result<(HeaderMap, Option<Value>), McpClientError> {
        let request = self
            .http
            .post(&self.endpoint)
            .timeout(MCP_REQUEST_TIMEOUT)
            .headers(self.base_headers()?);
        let res = self
            .apply_session(request)
            .json(body)
            .send()
            .await
            .map_err(map_transport)?;
        let status = res.status();
        let headers = res.headers().clone();
        if !status.is_success() {
            return Err(McpClientError::UpstreamStatus(status.as_u16()));
        }
        let is_sse = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|ct| {
                ct.trim()
                    .to_ascii_lowercase()
                    .starts_with("text/event-stream")
            });
        let payload = if is_sse {
            match expected_id {
                Some(id) => Some(read_sse_until_id(res, id).await?),
                None => read_capped_json(res).await?,
            }
        } else {
            read_capped_json(res).await?
        };
        Ok((headers, payload))
    }

    async fn rpc_once(&self, method: &str, params: Value) -> Result<Value, McpClientError> {
        let id = Uuid::now_v7().to_string();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let (_, payload) = self.post_rpc(&body, Some(&id)).await?;
        let payload = payload.ok_or(McpClientError::Decode)?;
        if let Some(error) = payload.get("error") {
            if error.get("code").and_then(Value::as_i64) == Some(-32601) {
                return Err(McpClientError::JsonRpcMethodNotFound);
            }
            return Err(McpClientError::JsonRpc(jsonrpc_message(error)));
        }
        let result = payload
            .get("result")
            .cloned()
            .ok_or(McpClientError::Decode)?;
        // A response whose id does not match the request must never be accepted, whether it
        // arrived as JSON or as an SSE frame.
        if !jsonrpc_id_matches(payload.get("id"), &id) {
            return Err(McpClientError::Decode);
        }
        Ok(result)
    }

    async fn rpc(
        &self,
        method: &str,
        params: Value,
        reinit: Reinit,
    ) -> Result<Value, McpClientError> {
        self.ensure_initialized().await?;
        match self.rpc_once(method, params.clone()).await {
            Err(McpClientError::UpstreamStatus(404))
                if reinit == Reinit::Allowed && self.session_id().is_some() =>
            {
                // The server expired our `Mcp-Session-Id`. A read is safe to replay after one
                // fresh handshake; a mutating call is never replayed implicitly.
                self.set_session_id(None);
                self.initialized.store(false, Ordering::Release);
                self.initialize().await?;
                self.rpc_once(method, params).await
            }
            other => other,
        }
    }

    /// Calls `tools/list`, following `nextCursor` and de-duplicating by name.
    ///
    /// `complete` is `false` when the walk was truncated (page ceiling, repeated cursor) or a page
    /// carried no `tools` array: a caller must then leave catalog state untouched.
    ///
    /// # Errors
    /// Propagates transport, timeout, size, and JSON-RPC errors from the upstream server.
    pub async fn list_tools(&self) -> Result<ToolListPageResult, McpClientError> {
        let mut tools: Vec<McpRemoteTool> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut seen_cursors: Vec<String> = Vec::new();
        let mut cursor: Option<Value> = None;
        let mut complete = false;
        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(value) => json!({ "cursor": value }),
                None => json!({}),
            };
            let result = self.rpc("tools/list", params, Reinit::Allowed).await?;
            let Some(page) = result.get("tools") else {
                // A page without `tools` is not evidence that the server has no tools.
                return Ok(ToolListPageResult::truncated(tools));
            };
            let page: Vec<McpRemoteTool> =
                serde_json::from_value(page.clone()).map_err(|_| McpClientError::Decode)?;
            for tool in page {
                let name = tool.name.trim().to_owned();
                if name.is_empty() || seen.contains(&name) {
                    continue;
                }
                seen.push(name);
                tools.push(tool);
            }
            let Some(next) = result
                .get("nextCursor")
                .filter(|value| !value.is_null())
                .cloned()
            else {
                complete = true;
                break;
            };
            // The cursor is echoed back verbatim (it may be a number or an object); only the
            // de-duplication key is canonicalised.
            let key = next.to_string();
            if seen_cursors.contains(&key) {
                break;
            }
            seen_cursors.push(key);
            cursor = Some(next);
        }
        Ok(ToolListPageResult { tools, complete })
    }

    /// Calls `tools/call` on the MCP server with server-validated and pinned arguments.
    ///
    /// # Errors
    /// Propagates transport, timeout, size, and JSON-RPC errors from the upstream server.
    pub async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<McpCallOutput, McpClientError> {
        let result = self
            .rpc(
                "tools/call",
                json!({
                    "name": tool_name,
                    "arguments": arguments,
                }),
                Reinit::Never,
            )
            .await?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let structured_content = result.get("structuredContent").cloned();
        let content = result.get("content").cloned().unwrap_or(result);
        Ok(McpCallOutput {
            content,
            structured_content,
            is_error,
        })
    }
}

fn jsonrpc_message(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("MCP server error")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_headers_are_rejected_before_any_request() {
        for name in [
            "Host",
            "cookie",
            "Proxy-Authorization",
            "Transfer-Encoding",
            "Content-Length",
            "Connection",
            "Upgrade",
            "X-Forwarded-For",
            "Forwarded",
            "TE",
            "Trailer",
        ] {
            let auth = McpAuthHeaders {
                bearer_token: None,
                custom_headers: vec![(name.to_owned(), "value".to_owned())],
            };
            assert!(auth.validate().is_err(), "{name} must be rejected");
        }
    }

    #[test]
    fn custom_headers_reject_injection_and_accept_normal_names() {
        let injected = McpAuthHeaders {
            bearer_token: None,
            custom_headers: vec![("x-api-key".to_owned(), "a\r\nHost: evil".to_owned())],
        };
        assert!(injected.validate().is_err());
        let fine = McpAuthHeaders {
            bearer_token: Some("token".to_owned()),
            custom_headers: vec![("x-api-key".to_owned(), "abc".to_owned())],
        };
        assert!(fine.validate().is_ok());
    }

    #[test]
    fn auth_debug_never_prints_the_token() {
        let auth = McpAuthHeaders::bearer("canary-super-secret");
        let rendered = format!("{auth:?}");
        assert!(!rendered.contains("canary-super-secret"), "{rendered}");
        assert!(rendered.contains("<redacted>"));
    }
}
