//! Deterministic RFC 8785-style canonical JSON (JCS) and SHA-256 helpers.
//!
//! `serde_json/preserve_order` is forbidden workspace-wide, but canonicalization does not
//! depend on the backing map's iteration order: object keys are explicitly sorted by their
//! UTF-16 code units, which is the order JCS mandates for non-ASCII keys.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Serializes `value` to canonical JSON with object keys sorted recursively.
#[must_use]
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(string) => write_json_string(string, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
            out.push('{');
            for (index, (key, val)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(key, out);
                out.push(':');
                write_canonical(val, out);
            }
            out.push('}');
        }
    }
}

fn write_json_string(string: &str, out: &mut String) {
    out.push('"');
    for ch in string.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch <= '\u{1f}' => {
                out.push_str(&format!("\\u{:04x}", u32::from(ch)));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// Returns the lowercase hex SHA-256 digest of `input`.
#[must_use]
pub fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// Returns the raw SHA-256 digest for constant-time comparisons.
#[must_use]
pub(crate) fn sha256_bytes(input: &str) -> [u8; 32] {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    out
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value};

    use super::{canonical_json, sha256_hex};

    fn obj(pairs: &[(&str, Value)]) -> Value {
        let mut map = Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_string(), value.clone());
        }
        Value::Object(map)
    }

    #[test]
    fn canonical_json_sorts_nested_keys_independently_of_insertion_order() {
        let first = obj(&[
            ("z", Value::from(1u64)),
            ("a", obj(&[("y", Value::Bool(true)), ("b", Value::Null)])),
            (
                "arr",
                Value::Array(vec![obj(&[
                    ("d", Value::from("x")),
                    ("c", Value::from(2u64)),
                ])]),
            ),
        ]);
        let second = obj(&[
            (
                "arr",
                Value::Array(vec![obj(&[
                    ("c", Value::from(2u64)),
                    ("d", Value::from("x")),
                ])]),
            ),
            ("a", obj(&[("b", Value::Null), ("y", Value::Bool(true))])),
            ("z", Value::from(1u64)),
        ]);

        let canonical_first = canonical_json(&first);
        let canonical_second = canonical_json(&second);
        assert_eq!(canonical_first, canonical_second);
        assert_eq!(
            canonical_first,
            r#"{"a":{"b":null,"y":true},"arr":[{"c":2,"d":"x"}],"z":1}"#
        );
        assert_eq!(sha256_hex(&canonical_first), sha256_hex(&canonical_second));
    }

    #[test]
    fn canonical_json_sorts_non_ascii_keys_by_utf16_code_units() {
        // U+1F600 encodes as surrogate pair D83D DE00, which sorts before E000 in UTF-16
        // but after it in UTF-8. JCS requires the UTF-16 ordering.
        let value = obj(&[
            ("\u{1f600}", Value::from(1u64)),
            ("\u{e000}", Value::from(2u64)),
        ]);
        let expected = format!("{{\"{}\":1,\"{}\":2}}", "\u{1f600}", "\u{e000}");
        assert_eq!(canonical_json(&value), expected);
    }

    #[test]
    fn canonical_json_escapes_control_characters_and_quotes() {
        let value = Value::String("a\n\u{01}\"\\".to_string());
        assert_eq!(canonical_json(&value), "\"a\\n\\u0001\\\"\\\\\"");
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
