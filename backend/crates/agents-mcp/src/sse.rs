//! Byte-capped response reading and Server-Sent-Events framing for the MCP transport.
//!
//! Both readers stop *before* the buffer can exceed [`MAX_MCP_RESPONSE_BYTES`], so a hostile server
//! cannot make the process allocate an unbounded body, and the SSE reader returns the moment the
//! frame matching the expected JSON-RPC id is complete instead of waiting for a stream that may
//! never close.

use serde_json::Value;

use crate::client::{MAX_MCP_RESPONSE_BYTES, McpClientError, map_transport};

/// Reads one response body under [`MAX_MCP_RESPONSE_BYTES`], rejecting *before* growing past it.
pub(crate) async fn read_capped(mut res: reqwest::Response) -> Result<Vec<u8>, McpClientError> {
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(map_transport)? {
        if buf.len().saturating_add(chunk.len()) > MAX_MCP_RESPONSE_BYTES {
            return Err(McpClientError::ResponseTooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub(crate) async fn read_capped_json(
    res: reqwest::Response,
) -> Result<Option<Value>, McpClientError> {
    let raw = read_capped(res).await?;
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&raw);
    serde_json::from_str(text.trim())
        .map(Some)
        .map_err(|_| McpClientError::Decode)
}

/// Compares a JSON-RPC `id` with the id we sent, accepting a string or numeric encoding.
#[must_use]
pub(crate) fn jsonrpc_id_matches(id: Option<&Value>, expected: &str) -> bool {
    match id {
        Some(Value::String(value)) => value == expected,
        Some(Value::Number(value)) => value.to_string() == expected,
        _ => false,
    }
}

/// Parses an SSE stream and returns the event whose JSON-RPC `id` matches `expected_id`.
///
/// Consecutive `data:` lines belong to ONE event and are joined with `\n` before parsing, which is
/// how servers that pretty-print JSON across several lines (and the SSE spec) deliver a frame.
/// Comment lines (`:`) and unknown fields (`event:`, `id:`, `retry:`) are ignored.
pub(crate) async fn read_sse_until_id(
    mut res: reqwest::Response,
    expected_id: &str,
) -> Result<Value, McpClientError> {
    let mut line: Vec<u8> = Vec::new();
    let mut data: Vec<String> = Vec::new();
    let mut total = 0usize;
    loop {
        let Some(chunk) = res.chunk().await.map_err(map_transport)? else {
            break;
        };
        for byte in chunk {
            total = total.saturating_add(1);
            if total > MAX_MCP_RESPONSE_BYTES {
                return Err(McpClientError::ResponseTooLarge);
            }
            if byte != b'\n' {
                if line.len() >= MAX_MCP_RESPONSE_BYTES {
                    return Err(McpClientError::ResponseTooLarge);
                }
                line.push(byte);
                continue;
            }
            let text = String::from_utf8_lossy(&line)
                .trim_end_matches('\r')
                .to_owned();
            line.clear();
            if text.is_empty() {
                if let Some(value) = take_event(&mut data, expected_id) {
                    return Ok(value);
                }
                continue;
            }
            if let Some(rest) = text.strip_prefix("data:") {
                data.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
            }
        }
    }
    // A server that closes without the trailing blank line still delivered one complete event.
    if let Some(value) = take_event(&mut data, expected_id) {
        return Ok(value);
    }
    Err(McpClientError::Decode)
}

/// Joins the buffered `data:` lines of one event and parses it when it matches `expected_id`.
fn take_event(data: &mut Vec<String>, expected_id: &str) -> Option<Value> {
    if data.is_empty() {
        return None;
    }
    let payload = data.join("\n");
    data.clear();
    if payload.trim() == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(&payload).ok()?;
    jsonrpc_id_matches(value.get("id"), expected_id).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sse_frame_is_matched_by_string_and_numeric_id() {
        assert!(jsonrpc_id_matches(Some(&json!("abc")), "abc"));
        assert!(jsonrpc_id_matches(Some(&json!(42)), "42"));
        assert!(!jsonrpc_id_matches(Some(&json!("other")), "abc"));
        assert!(!jsonrpc_id_matches(None, "abc"));
    }

    #[test]
    fn multiline_data_lines_join_into_one_json_frame() -> Result<(), &'static str> {
        let mut data = vec![
            "{".to_owned(),
            "  \"jsonrpc\": \"2.0\",".to_owned(),
            "  \"id\": \"7\",".to_owned(),
            "  \"result\": { \"ok\": true }".to_owned(),
            "}".to_owned(),
        ];
        let value = take_event(&mut data, "7").ok_or("joined frame")?;
        assert_eq!(value.pointer("/result/ok"), Some(&json!(true)));
        assert!(data.is_empty());
        Ok(())
    }

    #[test]
    fn mismatched_event_is_discarded_and_done_marker_is_ignored() {
        let mut data = vec!["{\"id\":\"other\"}".to_owned()];
        assert!(take_event(&mut data, "7").is_none());
        assert!(data.is_empty());
        let mut done = vec!["[DONE]".to_owned()];
        assert!(take_event(&mut done, "7").is_none());
    }
}
