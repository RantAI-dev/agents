//! Connect-RPC binary framing for the CubeSandbox `process.Process/Start` stream.
//!
//! One request frame goes out; the response is a framed stream of data events and a
//! single terminal `end` event that carries the exit code.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value;

use crate::executor::{MAX_LOG_BYTES, SandboxExecError, truncate_utf8};

/// Encodes one Connect-RPC unary/stream request frame (`flags=0`, big-endian `u32` length, JSON).
pub(crate) fn encode_connect_frame(payload: &Value) -> Result<Vec<u8>, SandboxExecError> {
    let body = serde_json::to_vec(payload)
        .map_err(|e| SandboxExecError::Io(format!("encode connect frame: {e}")))?;
    let len = u32::try_from(body.len())
        .map_err(|_| SandboxExecError::Io("connect frame too large".to_owned()))?;
    let mut out = Vec::with_capacity(body.len().saturating_add(5));
    out.push(0_u8);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decodes a Connect-RPC `process.Process/Start` binary-framed JSON stream into
/// `(exit_code, stdout, stderr, incomplete)`. A stream with no valid terminal (`end`)
/// event is incomplete and never reports exit 0.
pub(crate) fn decode_connect_frames(buf: &[u8]) -> (i32, String, String, bool) {
    let mut offset = 0_usize;
    let mut stdout_bytes: Vec<u8> = Vec::new();
    let mut stderr_bytes: Vec<u8> = Vec::new();
    let mut exit_code: Option<i32> = None;
    let mut saw_end = false;

    while let Some(header) = buf.get(offset..offset.saturating_add(5)) {
        let flags = header.first().copied().unwrap_or(0);
        let len_bytes: [u8; 4] = [
            header.get(1).copied().unwrap_or(0),
            header.get(2).copied().unwrap_or(0),
            header.get(3).copied().unwrap_or(0),
            header.get(4).copied().unwrap_or(0),
        ];
        let frame_len = u32::from_be_bytes(len_bytes) as usize;
        offset = offset.saturating_add(5);
        let Some(frame) = buf.get(offset..offset.saturating_add(frame_len)) else {
            break;
        };
        offset = offset.saturating_add(frame_len);

        // Trailer frame (`flags & 0x02`) signals end of Connect-RPC stream (may contain error).
        if (flags & 0x02) != 0 {
            if let Ok(trailer) = serde_json::from_slice::<Value>(frame)
                && let Some(err_msg) = trailer.pointer("/error/message").and_then(Value::as_str)
                && !err_msg.is_empty()
            {
                stderr_bytes.extend_from_slice(err_msg.as_bytes());
                if exit_code.is_none() {
                    exit_code = Some(1);
                }
            }
            break;
        }

        let Ok(msg) = serde_json::from_slice::<Value>(frame) else {
            continue;
        };
        if let Some(ev) = msg.get("event") {
            if let Some(data) = ev.get("data") {
                if let Some(b64) = data.get("stdout").and_then(Value::as_str)
                    && let Ok(decoded) = BASE64.decode(b64)
                {
                    stdout_bytes.extend_from_slice(&decoded);
                }
                if let Some(b64) = data.get("stderr").and_then(Value::as_str)
                    && let Ok(decoded) = BASE64.decode(b64)
                {
                    stderr_bytes.extend_from_slice(&decoded);
                }
            }
            if let Some(end) = ev.get("end") {
                saw_end = true;
                if let Some(code) = end.get("exitCode").and_then(Value::as_i64) {
                    exit_code = i32::try_from(code).ok();
                } else if exit_code.is_none() {
                    exit_code = Some(0);
                }
                if let Some(err) = end.get("error").and_then(Value::as_str)
                    && !err.is_empty()
                {
                    stderr_bytes.extend_from_slice(err.as_bytes());
                }
            }
        }
    }

    let incomplete = !saw_end;
    (
        // -1 matches the Docker path's "no exit code" sentinel.
        exit_code.unwrap_or(if incomplete { -1 } else { 0 }),
        truncate_utf8(&stdout_bytes, MAX_LOG_BYTES / 2),
        truncate_utf8(&stderr_bytes, MAX_LOG_BYTES / 2),
        incomplete,
    )
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;

    use super::decode_connect_frames;

    fn frame(flags: u8, payload: &serde_json::Value) -> Vec<u8> {
        let body = serde_json::to_vec(payload).unwrap_or_default();
        let mut out = vec![flags];
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn data_frame(text: &str) -> Vec<u8> {
        frame(
            0,
            &serde_json::json!({"event": {"data": {"stdout": BASE64.encode(text)}}}),
        )
    }

    #[test]
    fn a_stream_that_ends_without_a_terminal_event_is_incomplete_not_exit_zero() {
        let mut stream = data_frame("hello");
        let (exit, stdout, _stderr, incomplete) = decode_connect_frames(&stream);
        assert!(incomplete, "no end event seen");
        assert_ne!(exit, 0, "an incomplete run must not report success");
        assert_eq!(stdout, "hello");

        stream.extend(frame(
            0,
            &serde_json::json!({"event": {"end": {"exitCode": 0}}}),
        ));
        let (exit, stdout, _stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete, "end event seen");
        assert_eq!(exit, 0);
        assert_eq!(stdout, "hello");
    }
}
