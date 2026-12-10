//! Bounded tool-call argument repair and validation.
//!
//! Providers occasionally wrap arguments in markdown fences or leave a trailing comma. Those two
//! forms are repaired. Truncated or blank arguments are *never* turned into `{}`: the caller must
//! hand the model a synthetic tool error and let it retry instead of executing a phantom call.

use serde_json::Value;
use thiserror::Error;

pub const DEFAULT_MAX_ARG_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ToolJsonError {
    #[error("tool arguments exceed the byte limit")]
    TooLarge { limit: usize },
    #[error("tool arguments are empty or truncated")]
    EmptyOrTruncated,
    #[error("tool arguments are not valid JSON")]
    InvalidJson,
    #[error("tool arguments must be a JSON object")]
    NotAnObject,
    #[error("tool arguments are missing a required field")]
    MissingField(String),
    #[error("tool arguments contain an undeclared field")]
    UnknownField(String),
}

/// A minimal JSON-Schema view of one tool's arguments.
#[derive(Debug, Clone)]
pub struct ToolArgSchema {
    /// Declared property names, used when `additional_properties` is false.
    pub properties: Vec<String>,
    pub required: Vec<String>,
    /// JSON Schema's `additionalProperties`; `true` when unspecified.
    pub additional_properties: bool,
}

impl Default for ToolArgSchema {
    fn default() -> Self {
        Self {
            properties: Vec::new(),
            required: Vec::new(),
            additional_properties: true,
        }
    }
}

impl ToolArgSchema {
    #[must_use]
    pub fn new(properties: &[&str], required: &[&str], additional_properties: bool) -> Self {
        Self {
            properties: properties.iter().map(|s| (*s).to_owned()).collect(),
            required: required.iter().map(|s| (*s).to_owned()).collect(),
            additional_properties,
        }
    }

    /// All fields are declared and required; unknown fields are rejected.
    #[must_use]
    pub fn strict(required: &[&str]) -> Self {
        Self::new(required, required, false)
    }
}

/// Repairs and validates tool arguments with the default byte cap.
///
/// # Errors
/// Returns [`ToolJsonError::EmptyOrTruncated`] for blank or structurally incomplete input, and
/// other variants for oversized, malformed, non-object, or schema-violating input.
pub fn repair_tool_args(raw: &str, schema: &ToolArgSchema) -> Result<Value, ToolJsonError> {
    repair_tool_args_with_limit(raw, schema, DEFAULT_MAX_ARG_BYTES)
}

/// Repairs and validates tool arguments with an explicit byte cap.
///
/// # Errors
/// See [`repair_tool_args`]. The cap is checked before any repair allocation.
pub fn repair_tool_args_with_limit(
    raw: &str,
    schema: &ToolArgSchema,
    max_arg_bytes: usize,
) -> Result<Value, ToolJsonError> {
    if raw.len() > max_arg_bytes {
        return Err(ToolJsonError::TooLarge {
            limit: max_arg_bytes,
        });
    }
    let fenced = strip_fences(raw.trim());
    let trimmed = fenced.trim();
    if trimmed.is_empty() || is_truncated(trimmed) {
        return Err(ToolJsonError::EmptyOrTruncated);
    }
    let cleaned = strip_trailing_commas(trimmed);
    let value = serde_json::from_str::<Value>(&cleaned).map_err(|_| ToolJsonError::InvalidJson)?;
    validate(value, schema)
}

/// Extracts the outermost JSON object from a reply that may be fenced, chatty, or both.
///
/// Returns the raw slice so callers that only need to re-parse it do not allocate twice.
#[must_use]
pub fn extract_json_object(raw: &str) -> Option<&str> {
    let stripped = strip_fences(raw.trim()).trim();
    let start = stripped.find('{')?;
    let end = stripped.rfind('}')?;
    if start > end {
        return None;
    }
    stripped.get(start..=end)
}

/// Strict JSON first, then the existing extract-and-repair path.
///
/// Providers wrap JSON in markdown fences, add a sentence before it, or leave a trailing comma.
/// A truncated document is never repaired: half an object is a parse failure, not a result the
/// caller can trust.
#[must_use]
pub fn parse_json_response(raw: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(raw.trim()) {
        return Some(value);
    }
    let object = extract_json_object(raw)?;
    serde_json::from_str(&strip_trailing_commas(object)).ok()
}

fn strip_fences(raw: &str) -> &str {
    let Some(after_fence) = raw.strip_prefix("```") else {
        return raw;
    };
    let Some((_, body)) = after_fence.split_once('\n') else {
        return raw;
    };
    let body = body.trim();
    body.strip_suffix("```").unwrap_or(body)
}

/// Detects input that ends inside a string, container, or key/value separator. Such input is
/// reported as truncated rather than repaired, because filling it in would invent tool arguments.
fn is_truncated(raw: &str) -> bool {
    let mut containers: i64 = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut last_significant = '"';
    for byte in raw.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                last_significant = '"';
            }
            b'{' | b'[' => {
                containers += 1;
                last_significant = byte as char;
            }
            b'}' | b']' => {
                containers -= 1;
                last_significant = byte as char;
            }
            b' ' | b'\n' | b'\r' | b'\t' => {}
            other => last_significant = other as char,
        }
    }
    in_string || containers > 0 || last_significant == ':' || last_significant == ','
}

fn strip_trailing_commas(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    for (index, &ch) in chars.iter().enumerate() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == ',' {
            let mut next = index.saturating_add(1);
            while chars.get(next).is_some_and(|ch| ch.is_whitespace()) {
                next = next.saturating_add(1);
            }
            if matches!(chars.get(next), Some('}') | Some(']')) {
                continue;
            }
        }
        if ch == '"' {
            in_string = true;
        }
        out.push(ch);
    }
    out
}

fn validate(value: Value, schema: &ToolArgSchema) -> Result<Value, ToolJsonError> {
    let Value::Object(object) = value else {
        return Err(ToolJsonError::NotAnObject);
    };
    for field in &schema.required {
        if !object.contains_key(field) {
            return Err(ToolJsonError::MissingField(field.clone()));
        }
    }
    if !schema.additional_properties {
        for key in object.keys() {
            if !schema.properties.iter().any(|allowed| allowed == key) {
                return Err(ToolJsonError::UnknownField(key.clone()));
            }
        }
    }
    Ok(Value::Object(object))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_fences_and_trailing_commas() -> Result<(), ToolJsonError> {
        let raw = "```json\n{\"city\": \"Bandung\", \"n\": 2,}\n```";
        let value = repair_tool_args(raw, &ToolArgSchema::default())?;
        assert_eq!(value.get("city").and_then(Value::as_str), Some("Bandung"));
        assert_eq!(value.get("n").and_then(Value::as_u64), Some(2));
        Ok(())
    }

    #[test]
    fn parses_strict_json_before_any_repair() -> Result<(), Box<dyn std::error::Error>> {
        let value = parse_json_response("{\"ok\": true}").ok_or("strict JSON was rejected")?;
        assert_eq!(value.get("ok").and_then(Value::as_bool), Some(true));
        let fenced =
            parse_json_response("Here you go:\n```json\n{\"ok\": true, \"n\": 1,}\n```\nDone.")
                .ok_or("fenced JSON was not repaired")?;
        assert_eq!(fenced.get("n").and_then(Value::as_u64), Some(1));
        Ok(())
    }

    #[test]
    fn refuses_truncated_or_absent_json() {
        for raw in ["", "no json here", "{\"a\":", "```json\n{\"a\": 1"] {
            assert_eq!(parse_json_response(raw), None, "input: {raw}");
        }
    }

    #[test]
    fn never_fabricates_an_empty_object() {
        for raw in [
            "",
            "   ",
            "{",
            "{\"city\":",
            "```json\n{\"a\":",
            "{\"a\": \"unfinished",
        ] {
            assert_eq!(
                repair_tool_args(raw, &ToolArgSchema::default()),
                Err(ToolJsonError::EmptyOrTruncated),
                "input: {raw}"
            );
        }
    }
}
