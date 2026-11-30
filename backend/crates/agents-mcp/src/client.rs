//! Hardened Streamable-HTTP JSON-RPC 2.0 MCP client (`tools/list`, `tools/call`).
//!
//! Public HTTPS endpoints are pinned through `agents-egress` (`EgressPolicy::default()`),
//! refusing private IPs, redirects, and DNS rebinding. Literal loopback URLs (`127.0.0.1` /
//! `localhost` / `[::1]`) are permitted ONLY when `allow_loopback_for_tests` is explicitly enabled.

use std::time::Duration;

use agents_egress::{EgressError, EgressPolicy, build_pinned_client};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use uuid::Uuid;

const MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MCP_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum McpClientError {
    #[error("egress policy rejected MCP endpoint")]
    Egress,
    #[error("MCP transport error: {0}")]
    Transport(String),
    #[error("MCP server returned HTTP {0}")]
    UpstreamStatus(u16),
    #[error("MCP JSON-RPC error: {0}")]
    JsonRpc(String),
    #[error("invalid MCP response payload")]
    Decode,
}

impl From<EgressError> for McpClientError {
    fn from(_: EgressError) -> Self {
        Self::Egress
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

#[derive(Debug, Clone)]
pub struct McpHttpClient {
    endpoint: String,
    http: reqwest::Client,
    bearer_token: Option<String>,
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
    pub async fn connect(
        endpoint: &str,
        bearer_token: Option<String>,
        allow_loopback_for_tests: bool,
    ) -> Result<Self, McpClientError> {
        let trimmed = endpoint.trim().to_owned();
        let http = if allow_loopback_for_tests && is_loopback_endpoint(&trimmed) {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(MCP_REQUEST_TIMEOUT)
                .build()
                .map_err(|e| McpClientError::Transport(e.to_string()))?
        } else {
            let (pinned, _) = build_pinned_client(&trimmed, &EgressPolicy::default()).await?;
            pinned
        };
        Ok(Self {
            endpoint: trimmed,
            http,
            bearer_token,
        })
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, McpClientError> {
        let id = Uuid::now_v7().to_string();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(tok) = self.bearer_token.as_deref().filter(|t| !t.is_empty())
            && let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}"))
        {
            headers.insert(reqwest::header::AUTHORIZATION, val);
        }

        let res = self
            .http
            .post(&self.endpoint)
            .timeout(MCP_REQUEST_TIMEOUT)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| McpClientError::Transport(e.to_string()))?;

        let status = res.status();
        if !status.is_success() {
            return Err(McpClientError::UpstreamStatus(status.as_u16()));
        }
        let is_sse = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

        let raw = res
            .bytes()
            .await
            .map_err(|e| McpClientError::Transport(e.to_string()))?;
        let bounded = raw.get(..MAX_MCP_RESPONSE_BYTES).unwrap_or(&raw);
        let text = String::from_utf8_lossy(bounded);

        let payload: Value = if is_sse {
            parse_sse_jsonrpc(&text).ok_or(McpClientError::Decode)?
        } else {
            serde_json::from_str(&text).map_err(|_| McpClientError::Decode)?
        };

        if let Some(err) = payload.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP server error");
            return Err(McpClientError::JsonRpc(msg.to_owned()));
        }
        payload.get("result").cloned().ok_or(McpClientError::Decode)
    }

    /// Calls `tools/list` on the MCP server to inspect live schemas and detect drift.
    pub async fn list_tools(&self) -> Result<Vec<McpRemoteTool>, McpClientError> {
        let result = self.rpc("tools/list", json!({})).await?;
        let arr = result
            .get("tools")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        serde_json::from_value(arr).map_err(|_| McpClientError::Decode)
    }

    /// Calls `tools/call` on the MCP server with server-validated and pinned arguments.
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

fn parse_sse_jsonrpc(raw: &str) -> Option<Value> {
    let mut last_json = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(data) = trimmed.strip_prefix("data:") {
            let payload = data.trim();
            if !payload.is_empty()
                && payload != "[DONE]"
                && let Ok(val) = serde_json::from_str::<Value>(payload)
            {
                last_json = Some(val);
            }
        }
    }
    last_json
}
