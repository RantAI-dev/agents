//! Hardened Streamable-HTTP JSON-RPC 2.0 MCP client (`initialize`, `tools/list`, `tools/call`).
//!
//! Public HTTPS endpoints are pinned through `agents-egress` (`EgressPolicy::default()`),
//! refusing private IPs, redirects, and DNS rebinding. Literal loopback URLs (`127.0.0.1` /
//! `localhost` / `[::1]`) are permitted ONLY when `allow_loopback_for_tests` is explicitly enabled.
//!
//! Protocol surface implemented here (MCP 2025-03-26 Streamable HTTP):
//! - `initialize` handshake, capturing a server `Mcp-Session-Id` when one is issued;
//! - `notifications/initialized`, tolerated against servers that do not implement it (`-32601`);
//! - streaming response reads capped at [`MAX_MCP_RESPONSE_BYTES`] *before* allocation;
//! - incremental SSE parsing that returns as soon as the matching JSON-RPC frame arrives;
//! - `tools/list` cursor pagination with name de-duplication.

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

const MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Hard cap on one MCP response body. Enforced while streaming so a hostile server cannot make
/// us allocate an unbounded buffer before the limit is applied.
pub const MAX_MCP_RESPONSE_BYTES: usize = 64 * 1024;
/// Bound on `tools/list` cursor pages so a server cannot keep a sync loop alive forever.
const MAX_TOOL_LIST_PAGES: usize = 20;
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const SESSION_HEADER: &str = "mcp-session-id";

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

fn map_transport(err: reqwest::Error) -> McpClientError {
    if err.is_timeout() {
        McpClientError::Timeout
    } else {
        McpClientError::Transport(err.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpRemoteTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpCallOutput {
    pub content: Value,
    pub is_error: bool,
}

#[derive(Debug)]
pub struct McpHttpClient {
    endpoint: String,
    http: reqwest::Client,
    auth: McpAuthHeaders,
    session_id: Mutex<Option<String>>,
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

    fn base_headers(&self) -> Result<HeaderMap, McpClientError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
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
    /// Servers that answer `initialize` with `-32601 Method not found` are tolerated: the call
    /// falls back to legacy behaviour and still forwards `Mcp-Session-Id` if one was issued.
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
        self.set_session_id(session);
        self.initialized.store(true, Ordering::Release);

        let Some(payload) = payload else {
            return Err(McpClientError::Decode);
        };
        if let Some(error) = payload.get("error") {
            if error.get("code").and_then(Value::as_i64) == Some(-32601) {
                return Ok(session_supported);
            }
            return Err(McpClientError::JsonRpc(jsonrpc_message(error)));
        }
        if payload.get("result").is_none() {
            return Err(McpClientError::Decode);
        }
        // A failed `initialized` notification must never fail an otherwise valid handshake.
        let _ = self
            .post_notification("notifications/initialized", json!({}))
            .await;
        Ok(session_supported)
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

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, McpClientError> {
        self.ensure_initialized().await?;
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
        payload.get("result").cloned().ok_or(McpClientError::Decode)
    }

    /// Calls `tools/list`, following `nextCursor` (max 20 pages) and de-duplicating by name.
    ///
    /// # Errors
    /// Propagates transport, timeout, size, and JSON-RPC errors from the upstream server.
    pub async fn list_tools(&self) -> Result<Vec<McpRemoteTool>, McpClientError> {
        let mut tools: Vec<McpRemoteTool> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut cursor: Option<Value> = None;
        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(value) => json!({ "cursor": value }),
                None => json!({}),
            };
            let result = self.rpc("tools/list", params).await?;
            let page = result
                .get("tools")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let page: Vec<McpRemoteTool> =
                serde_json::from_value(page).map_err(|_| McpClientError::Decode)?;
            for tool in page {
                let name = tool.name.trim().to_owned();
                if name.is_empty() || seen.contains(&name) {
                    continue;
                }
                seen.push(name);
                tools.push(tool);
            }
            cursor = result
                .get("nextCursor")
                .filter(|value| !value.is_null())
                .cloned();
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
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
            )
            .await?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let content = result.get("content").cloned().unwrap_or(result);
        Ok(McpCallOutput { content, is_error })
    }
}

fn jsonrpc_message(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("MCP server error")
        .to_owned()
}

/// Reads one response body under [`MAX_MCP_RESPONSE_BYTES`], rejecting *before* growing past it.
async fn read_capped(mut res: reqwest::Response) -> Result<Vec<u8>, McpClientError> {
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(map_transport)? {
        if buf.len().saturating_add(chunk.len()) > MAX_MCP_RESPONSE_BYTES {
            return Err(McpClientError::ResponseTooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_capped_json(res: reqwest::Response) -> Result<Option<Value>, McpClientError> {
    let raw = read_capped(res).await?;
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&raw);
    serde_json::from_str(text.trim())
        .map(Some)
        .map_err(|_| McpClientError::Decode)
}

/// Parses an SSE stream incrementally and returns the frame matching `expected_id` immediately.
///
/// The reader walks bytes, not accumulated bodies: it stops the moment the matching `data:` frame
/// is complete, so a server that keeps the stream open (or pads it past the byte cap afterwards)
/// can neither hang us nor turn a valid answer into `ResponseTooLarge`. The cap is still enforced
/// on every byte read *before* the buffer can exceed it.
async fn read_sse_until_id(
    mut res: reqwest::Response,
    expected_id: &str,
) -> Result<Value, McpClientError> {
    let mut line: Vec<u8> = Vec::new();
    let mut total = 0usize;
    loop {
        let chunk = match res.chunk().await.map_err(map_transport)? {
            Some(chunk) => chunk,
            None => break,
        };
        for byte in chunk {
            total = total.saturating_add(1);
            if total > MAX_MCP_RESPONSE_BYTES {
                return Err(McpClientError::ResponseTooLarge);
            }
            if byte == b'\n' {
                let text = String::from_utf8_lossy(&line);
                let trimmed = text.trim();
                if let Some(data) = trimmed.strip_prefix("data:") {
                    let payload = data.trim();
                    if !payload.is_empty()
                        && payload != "[DONE]"
                        && let Ok(value) = serde_json::from_str::<Value>(payload)
                        && jsonrpc_id_matches(value.get("id"), expected_id)
                    {
                        return Ok(value);
                    }
                }
                line.clear();
            } else {
                if line.len() >= MAX_MCP_RESPONSE_BYTES {
                    return Err(McpClientError::ResponseTooLarge);
                }
                line.push(byte);
            }
        }
    }
    Err(McpClientError::Decode)
}

fn jsonrpc_id_matches(id: Option<&Value>, expected: &str) -> bool {
    match id {
        Some(Value::String(value)) => value == expected,
        Some(Value::Number(value)) => value.to_string() == expected,
        _ => false,
    }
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

    #[test]
    fn sse_frame_is_matched_by_string_and_numeric_id() {
        assert!(jsonrpc_id_matches(Some(&json!("abc")), "abc"));
        assert!(jsonrpc_id_matches(Some(&json!(42)), "42"));
        assert!(!jsonrpc_id_matches(Some(&json!("other")), "abc"));
    }
}
