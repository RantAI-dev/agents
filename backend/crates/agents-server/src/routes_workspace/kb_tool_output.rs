//! What one tool call handed back, and the bounded form of it the model is shown.
//!
//! A tool result is model input, not a rendered page: it is truncated to
//! [`MAX_TOOL_OUTPUT_CHARS`] because a table query or a document read can be far larger than the
//! context window, and the truncation keeps the head, which is where a tool's own summary sits.

use serde_json::{Value, json};

use super::common::ChatCitationDto;

/// The most characters one tool result may add to the model's context.
pub(crate) const MAX_TOOL_OUTPUT_CHARS: usize = 14_000;

pub(crate) struct ToolExecOutput {
    pub(crate) ok: bool,
    pub(crate) summary: String,
    pub(crate) payload: Value,
    pub(crate) new_citations: Vec<ChatCitationDto>,
}

pub(crate) fn truncate_json_for_model(val: &Value) -> String {
    let raw = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_owned());
    if raw.chars().count() <= MAX_TOOL_OUTPUT_CHARS {
        return raw;
    }
    let truncated: String = raw.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
    json!({
        "truncated": true,
        "preview": truncated,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_payload_is_passed_through_unchanged() {
        let payload = json!({"ok": true});
        assert_eq!(truncate_json_for_model(&payload), payload.to_string());
    }

    #[test]
    fn an_oversized_payload_keeps_its_head_and_says_it_is_truncated() {
        let payload = json!({ "text": "a".repeat(MAX_TOOL_OUTPUT_CHARS * 2) });
        let bounded = truncate_json_for_model(&payload);
        assert!(
            bounded.len() < MAX_TOOL_OUTPUT_CHARS + 100,
            "{}",
            bounded.len()
        );
        assert!(bounded.starts_with("{\"preview\":\""));
        assert!(bounded.contains("\"truncated\":true"));
    }
}
