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

struct ValidEnd {
    exit_code: i32,
    error: Option<String>,
}

/// Validates a terminal `end` event. Absent proto3 default fields are legitimate (an empty object
/// means exit 0); a wrong type, an exit code outside 0..=255, or an unknown field/shape is not.
fn validate_end(end: &Value) -> Result<ValidEnd, String> {
    let Some(obj) = end.as_object() else {
        return Err("end is not an object".to_owned());
    };
    // Fields the protocol may add later are ignored; the known ones must have their types.
    let exit_code = match obj.get("exitCode") {
        None => 0,
        Some(value) => {
            let Some(number) = value.as_i64() else {
                return Err("exitCode must be an integer".to_owned());
            };
            if !(0..=255).contains(&number) {
                return Err(format!("exitCode {number} is out of range"));
            }
            i32::try_from(number).map_err(|_| "exitCode is out of range".to_owned())?
        }
    };
    if let Some(value) = obj.get("exited")
        && !value.is_boolean()
    {
        return Err("exited must be a boolean".to_owned());
    }
    if let Some(value) = obj.get("status")
        && !value.is_string()
    {
        return Err("status must be a string".to_owned());
    }
    let error = match obj.get("error") {
        None => None,
        Some(value) => {
            let text = value
                .as_str()
                .ok_or_else(|| "error must be a string".to_owned())?;
            (!text.is_empty()).then(|| text.to_owned())
        }
    };
    let exit_code = if error.is_some() && exit_code == 0 {
        1
    } else {
        exit_code
    };
    Ok(ValidEnd { exit_code, error })
}

/// Decodes a Connect-RPC `process.Process/Start` binary-framed JSON stream into
/// `(exit_code, stdout, stderr, incomplete)`. A stream with no valid terminal (`end`)
/// event, a malformed terminal frame, or a transport/trailer error is incomplete, keeps its
/// reason in `stderr`, and never reports exit 0.
pub(crate) fn decode_connect_frames(buf: &[u8]) -> (i32, String, String, bool) {
    let mut offset = 0_usize;
    let mut stdout_bytes: Vec<u8> = Vec::new();
    let mut stderr_bytes: Vec<u8> = Vec::new();
    let mut exit_code: Option<i32> = None;
    let mut saw_valid_end = false;
    let mut issues: Vec<String> = Vec::new();

    while offset < buf.len() {
        let Some(header) = buf.get(offset..offset.saturating_add(5)) else {
            issues.push(format!("truncated connect frame header at byte {offset}"));
            break;
        };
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
            issues.push(format!("truncated connect frame of {frame_len} bytes"));
            break;
        };
        offset = offset.saturating_add(frame_len);

        // Trailer frame (`flags & 0x02`) signals end of Connect-RPC stream (may contain error).
        if (flags & 0x02) != 0 {
            match serde_json::from_slice::<Value>(frame) {
                Ok(trailer) => match trailer.get("error") {
                    None | Some(Value::Null) => {}
                    Some(error) => match error.get("message") {
                        Some(Value::String(message)) if !message.is_empty() => {
                            issues.push(format!("trailer error: {message}"));
                        }
                        Some(Value::String(_)) => issues.push("trailer error".to_owned()),
                        _ if error.is_object() => {
                            issues.push("trailer error".to_owned());
                        }
                        _ => issues.push("malformed trailer error".to_owned()),
                    },
                },
                Err(_) => issues.push("malformed trailer frame".to_owned()),
            }
            break;
        }
        if (flags & !0x02) != 0 {
            issues.push(format!("unsupported connect frame flags {flags}"));
            break;
        }

        let msg = match serde_json::from_slice::<Value>(frame) {
            Ok(msg) => msg,
            Err(_) => {
                issues.push("malformed connect frame payload".to_owned());
                break;
            }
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
                match validate_end(end) {
                    Ok(parsed) => {
                        saw_valid_end = true;
                        exit_code = Some(parsed.exit_code);
                        // The process's own failure: text for stderr, not a broken stream.
                        if let Some(error) = parsed.error {
                            if !stderr_bytes.is_empty() && !stderr_bytes.ends_with(b"\n") {
                                stderr_bytes.push(b'\n');
                            }
                            stderr_bytes.extend_from_slice(error.as_bytes());
                        }
                    }
                    Err(reason) => {
                        issues.push(format!("malformed terminal frame: {reason}"));
                    }
                }
            }
        }
    }

    if !saw_valid_end && issues.is_empty() {
        issues.push("stream ended without a terminal event".to_owned());
    }
    for issue in &issues {
        if !stderr_bytes.is_empty() && !stderr_bytes.ends_with(b"\n") {
            stderr_bytes.push(b'\n');
        }
        stderr_bytes.extend_from_slice(issue.as_bytes());
    }

    let incomplete = !saw_valid_end || !issues.is_empty();
    let reported_exit = if incomplete {
        // -1 matches the Docker path's "no exit code" sentinel; an incomplete run is never exit 0.
        match exit_code {
            Some(code) if code != 0 => code,
            _ => -1,
        }
    } else {
        exit_code.unwrap_or(0)
    };
    (
        reported_exit,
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

    fn end_frame(end: &serde_json::Value) -> Vec<u8> {
        frame(0, &serde_json::json!({"event": {"end": end}}))
    }

    fn trailer_frame(trailer: &serde_json::Value) -> Vec<u8> {
        frame(2, trailer)
    }

    #[test]
    fn a_valid_zero_exit_is_complete_and_not_incomplete() {
        let mut stream = data_frame("hello");
        stream.extend(end_frame(&serde_json::json!({"exitCode": 0})));
        let (exit, stdout, stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete, "valid end event");
        assert_eq!(exit, 0);
        assert_eq!(stdout, "hello");
        assert!(stderr.is_empty(), "stderr: {stderr}");
    }

    #[test]
    fn a_legitimately_omitted_exit_code_defaults_to_zero() {
        let stream = end_frame(&serde_json::json!({}));
        let (exit, _stdout, _stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete, "an empty end object uses protocol defaults");
        assert_eq!(exit, 0);
    }

    #[test]
    fn a_field_the_protocol_added_later_does_not_spoil_a_valid_end() {
        let stream = end_frame(&serde_json::json!({"exitCode": 0, "cpuMs": 12}));
        let (exit, _stdout, _stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete);
        assert_eq!(exit, 0);
    }

    #[test]
    fn a_process_error_on_its_end_is_stderr_not_a_broken_stream() {
        let stream = end_frame(&serde_json::json!({"exitCode": 1, "error": "exit status 1"}));
        let (exit, _stdout, stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete, "a script that failed still finished");
        assert_eq!(exit, 1);
        assert_eq!(stderr, "exit status 1");
    }

    #[test]
    fn a_process_error_without_exit_code_is_coerced_to_nonzero() {
        for end in [
            serde_json::json!({"error": "process failed"}),
            serde_json::json!({"exitCode": 0, "error": "process failed"}),
        ] {
            let stream = end_frame(&end);
            let (exit, _stdout, stderr, incomplete) = decode_connect_frames(&stream);
            assert!(!incomplete, "end {end} finished with a process error");
            assert_ne!(exit, 0, "end {end} must not report exit 0");
            assert_eq!(stderr, "process failed");
        }
        // Control: an empty end object or empty error string still reports exit 0.
        for ok_end in [serde_json::json!({}), serde_json::json!({"error": ""})] {
            let stream = end_frame(&ok_end);
            let (exit, _stdout, stderr, incomplete) = decode_connect_frames(&stream);
            assert!(!incomplete);
            assert_eq!(exit, 0);
            assert!(stderr.is_empty(), "stderr: {stderr}");
        }
    }

    #[test]
    fn a_valid_non_zero_exit_is_kept() {
        let stream = end_frame(&serde_json::json!({"exitCode": 3}));
        let (exit, _stdout, _stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete);
        assert_eq!(exit, 3);
    }

    #[test]
    fn a_malformed_end_event_is_incomplete_never_exit_zero() {
        for bad in [
            serde_json::json!("not an object"),
            serde_json::json!(null),
            serde_json::json!({"exitCode": "0"}),
            serde_json::json!({"exitCode": 999}),
            serde_json::json!({"exitCode": 1_000_000_000_000_i64}),
        ] {
            let stream = end_frame(&bad);
            let (exit, _stdout, stderr, incomplete) = decode_connect_frames(&stream);
            assert!(incomplete, "malformed end {bad} must be incomplete");
            assert_ne!(exit, 0, "malformed end {bad} must never report exit 0");
            assert!(
                !stderr.trim().is_empty(),
                "malformed end {bad} must keep its reason"
            );
        }
    }

    #[test]
    fn a_string_exit_code_is_a_malformed_terminal_frame() {
        let stream = end_frame(&serde_json::json!({"exitCode": "0"}));
        let (exit, _stdout, stderr, incomplete) = decode_connect_frames(&stream);
        assert!(incomplete, "string exitCode is malformed");
        assert_ne!(exit, 0, "string exitCode must never report exit 0");
        assert!(stderr.contains("exitCode"), "stderr: {stderr}");
    }

    #[test]
    fn an_error_trailer_after_a_zero_exit_overrides_it() {
        let mut stream = data_frame("partial");
        stream.extend(end_frame(&serde_json::json!({"exitCode": 0})));
        stream.extend(trailer_frame(&serde_json::json!({
            "error": {"code": "internal", "message": "stream broke"}
        })));
        let (exit, stdout, stderr, incomplete) = decode_connect_frames(&stream);
        assert!(incomplete, "a trailer error makes the run incomplete");
        assert_ne!(exit, 0, "a trailer error must never report exit 0");
        assert_eq!(stdout, "partial");
        assert!(stderr.contains("stream broke"), "stderr: {stderr}");
    }

    #[test]
    fn a_clean_trailer_after_a_valid_end_keeps_the_run_complete() {
        let mut stream = data_frame("ok");
        stream.extend(end_frame(&serde_json::json!({"exitCode": 0})));
        stream.extend(trailer_frame(&serde_json::json!({})));
        let (exit, stdout, stderr, incomplete) = decode_connect_frames(&stream);
        assert!(!incomplete, "clean trailer keeps the valid end");
        assert_eq!(exit, 0);
        assert_eq!(stdout, "ok");
        assert!(stderr.is_empty(), "stderr: {stderr}");
    }

    #[test]
    fn a_truncated_frame_is_an_incomplete_transport_error() {
        let mut stream = data_frame("hello");
        stream.extend([0_u8, 0, 0, 0, 20, b'{', b'}']);
        let (exit, stdout, stderr, incomplete) = decode_connect_frames(&stream);
        assert!(incomplete);
        assert_ne!(exit, 0);
        assert_eq!(stdout, "hello");
        assert!(!stderr.trim().is_empty(), "reason kept");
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
