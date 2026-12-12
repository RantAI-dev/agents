//! The strict JSON schema one decision call is asked to follow (§5).
//!
//! It is strict in the two senses that matter: every property is required and nothing else is
//! allowed (`additionalProperties: false`), so a provider that honours the schema cannot answer
//! with a shape [`super::parse_decision`] has to guess at; and the agent enum is built from the
//! caller's candidate list, so the choice is closed by construction rather than by instruction.

use serde_json::{Value, json};

use super::{Candidate, MAX_ROUTE_CHOICES, MAX_STANDALONE_QUERY_CHARS};
use agents_kernel::AgentId;

/// The enum value that means "no specialist fits, let the default assistant answer" (§6). It is a
/// word rather than an agent id because it must be answerable even when the default agent is not in
/// the candidate pool.
pub const AGENT_DEFAULT: &str = "default";

/// The schema for one decision answer, with the agent enum taken from `candidates`.
#[must_use]
pub fn response_schema(candidates: &[Candidate]) -> Value {
    let agent_values = agent_enum(candidates);
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["standaloneQuery", "route", "policy"],
        "properties": {
            "standaloneQuery": {
                "type": "string",
                "maxLength": MAX_STANDALONE_QUERY_CHARS
            },
            "route": {
                "type": "object",
                "additionalProperties": false,
                "required": ["candidates", "switch"],
                "properties": {
                    "candidates": {
                        "type": "array",
                        "maxItems": MAX_ROUTE_CHOICES,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["agent", "confidence"],
                            "properties": {
                                "agent": {
                                    "type": "string",
                                    "enum": agent_values
                                },
                                "confidence": {
                                    "type": "number",
                                    "minimum": 0,
                                    "maximum": 1
                                }
                            }
                        }
                    },
                    "switch": { "type": "boolean" }
                }
            },
            "policy": {
                "type": "object",
                "additionalProperties": false,
                "required": ["verdict", "categories", "confidence"],
                "properties": {
                    "verdict": {
                        "type": "string",
                        "enum": ["allow", "block"]
                    },
                    "categories": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "confidence": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1
                    }
                }
            }
        }
    })
}

/// The short name one offered agent goes by in the call: `a1…aN`, in pool order. Real ids share most
/// of their characters, and with a large pool the model copied a neighbour's id instead of the one
/// it meant ("promo copy" went to the fleet agent at 0.93).
pub(crate) fn agent_label(candidates: &[Candidate], id: AgentId) -> Option<String> {
    let position = candidates.iter().position(|card| card.agent_id == id)?;
    Some(format!("a{}", position.saturating_add(1)))
}

/// The agent enum the schema sends, built in one place so the schema and its test cannot drift.
pub(crate) fn agent_enum(candidates: &[Candidate]) -> Vec<String> {
    let mut values: Vec<String> = Vec::with_capacity(candidates.len() + 1);
    for candidate in candidates {
        if let Some(label) = agent_label(candidates, candidate.agent_id)
            && !values.contains(&label)
        {
            values.push(label);
        }
    }
    values.push(AGENT_DEFAULT.to_owned());
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::test_support::{agent, default_agent};

    fn enum_of(schema: &Value) -> Vec<&str> {
        schema
            .pointer("/properties/route/properties/candidates/items/properties/agent/enum")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    #[test]
    fn the_agent_enum_is_short_labels_plus_default() {
        let candidates = [agent("Contract reviewer"), default_agent("Just Chat")];
        let schema = response_schema(&candidates);
        let wanted = ["a1", "a2", AGENT_DEFAULT].map(str::to_owned).to_vec();
        assert_eq!(enum_of(&schema), wanted);
        assert_eq!(agent_enum(&candidates), wanted);
    }

    #[test]
    fn the_enum_still_offers_default_with_an_empty_pool() {
        let schema = response_schema(&[]);
        assert_eq!(enum_of(&schema), vec![AGENT_DEFAULT]);
    }

    #[test]
    fn a_duplicate_id_appears_once_then_default() {
        let first = agent("Contract reviewer");
        let again = first.clone();
        let schema = response_schema(&[first, again]);
        assert_eq!(enum_of(&schema).len(), 2);
        assert_eq!(enum_of(&schema).last().copied(), Some(AGENT_DEFAULT));
    }

    #[test]
    fn every_object_is_closed_and_nothing_is_optional() {
        let schema = response_schema(&[agent("Contract reviewer")]);
        let objects = [
            "",
            "/properties/route",
            "/properties/route/properties/candidates/items",
            "/properties/policy",
        ];
        for path in objects {
            let node = if path.is_empty() {
                Some(&schema)
            } else {
                schema.pointer(path)
            };
            let object = node.and_then(Value::as_object);
            assert_eq!(
                object.and_then(|node| node.get("additionalProperties")),
                Some(&Value::Bool(false)),
                "closed at {path}"
            );
            let wants = if path.is_empty() {
                vec!["standaloneQuery", "route", "policy"]
            } else if path == "/properties/route" {
                vec!["candidates", "switch"]
            } else if path == "/properties/policy" {
                vec!["verdict", "categories", "confidence"]
            } else {
                vec!["agent", "confidence"]
            };
            let required: Vec<&str> = object
                .and_then(|node| node.get("required"))
                .and_then(Value::as_array)
                .map(|values| values.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            assert_eq!(required, wants, "required at {path}");
        }
    }

    #[test]
    fn the_bounds_match_the_code_that_enforces_them() {
        let schema = response_schema(&[agent("Contract reviewer")]);
        assert_eq!(
            schema.pointer("/properties/standaloneQuery/maxLength"),
            Some(&serde_json::json!(MAX_STANDALONE_QUERY_CHARS))
        );
        assert_eq!(
            schema.pointer("/properties/route/properties/candidates/maxItems"),
            Some(&serde_json::json!(MAX_ROUTE_CHOICES))
        );
        for path in [
            "/properties/route/properties/candidates/items/properties/confidence",
            "/properties/policy/properties/confidence",
        ] {
            assert_eq!(
                schema.pointer(&format!("{path}/minimum")),
                Some(&serde_json::json!(0)),
                "{path}"
            );
            assert_eq!(
                schema.pointer(&format!("{path}/maximum")),
                Some(&serde_json::json!(1)),
                "{path}"
            );
        }
        let verdicts: Vec<&str> = schema
            .pointer("/properties/policy/properties/verdict/enum")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        assert_eq!(verdicts, vec!["allow", "block"]);
    }
}
