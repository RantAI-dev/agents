//! Schema-hash pinning, `tools/list_changed` auto-disable, and server-side `pinned_params`.
//!
//! A delegated (`shared_individual`) tool profile is only usable while the live MCP schema
//! still matches the hash recorded at approval time. Any schema drift immediately disables
//! delegation until a fresh approval pins the new hash.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::McpGuardError;
use crate::jcs::{canonical_json, sha256_hex};

/// Security properties captured when a user approves a delegated tool profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolSchemaPin {
    pub tool_name: String,
    pub schema_sha256: String,
    pub additional_properties_forbidden: bool,
    pub pinned_params: Map<String, Value>,
    pub is_delegated_enabled: bool,
}

/// Result of processing an MCP `notifications/tools/list_changed` notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListChangedOutcome {
    /// The live schema still matches the pin; delegation state is untouched.
    SchemaUnchanged,
    /// The schema drifted; delegation is disabled until re-approved.
    SchemaDriftedDisabled,
}

/// Hashes the canonical form of an MCP tool schema.
#[must_use]
pub fn compute_schema_hash(schema: &Value) -> String {
    sha256_hex(&canonical_json(schema))
}

/// Applies a `tools/list_changed` notification to a pin.
///
/// Drift never re-enables delegation, even if a later notification restores the original hash:
/// only a new approval may do that.
pub fn handle_tools_list_changed(
    pin: &mut ToolSchemaPin,
    new_schema: &Value,
) -> ListChangedOutcome {
    if compute_schema_hash(new_schema) != pin.schema_sha256 {
        pin.is_delegated_enabled = false;
        ListChangedOutcome::SchemaDriftedDisabled
    } else {
        ListChangedOutcome::SchemaUnchanged
    }
}

/// Validates model-supplied arguments and injects pinned parameters authoritatively.
///
/// # Errors
/// Returns an [`McpGuardError`] when delegation is disabled, the schema drifted, arguments are
/// malformed, an undeclared property is supplied, or the model tries to override a pinned value.
pub fn prepare_tool_arguments(
    pin: &ToolSchemaPin,
    live_schema: &Value,
    model_args: &Value,
    allowed_properties: &[&str],
) -> Result<Value, McpGuardError> {
    if !pin.is_delegated_enabled {
        return Err(McpGuardError::DelegationDisabled);
    }
    if compute_schema_hash(live_schema) != pin.schema_sha256 {
        return Err(McpGuardError::SchemaHashMismatch);
    }
    let Some(model_object) = model_args.as_object() else {
        return Err(McpGuardError::NonObjectArguments);
    };

    for (key, value) in model_object {
        if let Some(pinned) = pin.pinned_params.get(key)
            && value != pinned
        {
            return Err(McpGuardError::PinnedParamOverrideAttempt(key.clone()));
        }
    }

    if pin.additional_properties_forbidden {
        for key in model_object.keys() {
            if !allowed_properties.contains(&key.as_str()) && !pin.pinned_params.contains_key(key) {
                return Err(McpGuardError::UnknownProperty);
            }
        }
    }

    let mut prepared = model_object.clone();
    for (key, value) in &pin.pinned_params {
        prepared.insert(key.clone(), value.clone());
    }
    Ok(Value::Object(prepared))
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value};

    use super::{
        ListChangedOutcome, ToolSchemaPin, compute_schema_hash, handle_tools_list_changed,
        prepare_tool_arguments,
    };
    use crate::McpGuardError;

    fn obj(pairs: &[(&str, Value)]) -> Value {
        let mut map = Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_string(), value.clone());
        }
        Value::Object(map)
    }

    fn sample_schema() -> Value {
        obj(&[
            ("type", Value::from("object")),
            ("additionalProperties", Value::Bool(false)),
            (
                "properties",
                obj(&[("query", obj(&[("type", Value::from("string"))]))]),
            ),
        ])
    }

    fn drifted_schema() -> Value {
        obj(&[
            (
                "properties",
                obj(&[
                    ("query", obj(&[("type", Value::from("string"))])),
                    ("new_field", obj(&[("type", Value::from("string"))])),
                ]),
            ),
            ("additionalProperties", Value::Bool(false)),
            ("type", Value::from("object")),
        ])
    }

    fn sample_pin() -> ToolSchemaPin {
        let mut pinned_params = Map::new();
        pinned_params.insert("account_id".to_string(), Value::from("acct-123"));
        ToolSchemaPin {
            tool_name: "search_ledger".to_string(),
            schema_sha256: compute_schema_hash(&sample_schema()),
            additional_properties_forbidden: true,
            pinned_params,
            is_delegated_enabled: true,
        }
    }

    #[test]
    fn list_changed_drift_disables_shared_individual_delegation() {
        let mut pin = sample_pin();
        assert!(pin.is_delegated_enabled);
        let drifted = drifted_schema();

        assert_eq!(
            handle_tools_list_changed(&mut pin, &drifted),
            ListChangedOutcome::SchemaDriftedDisabled
        );
        assert!(!pin.is_delegated_enabled);
        assert_eq!(
            prepare_tool_arguments(
                &pin,
                &drifted,
                &obj(&[("query", Value::from("q"))]),
                &["query"],
            ),
            Err(McpGuardError::DelegationDisabled)
        );
    }

    #[test]
    fn list_changed_unchanged_does_not_mutate_delegation_state() {
        let mut pin = sample_pin();
        assert_eq!(
            handle_tools_list_changed(&mut pin, &sample_schema()),
            ListChangedOutcome::SchemaUnchanged
        );
        assert!(pin.is_delegated_enabled);

        // A later matching notification must not silently re-enable a disabled pin.
        pin.is_delegated_enabled = false;
        assert_eq!(
            handle_tools_list_changed(&mut pin, &sample_schema()),
            ListChangedOutcome::SchemaUnchanged
        );
        assert!(!pin.is_delegated_enabled);
    }

    #[test]
    fn pinned_param_override_attempt_is_rejected() {
        let pin = sample_pin();
        let args = obj(&[
            ("query", Value::from("q")),
            ("account_id", Value::from("acct-ATTACKER")),
        ]);

        assert_eq!(
            prepare_tool_arguments(&pin, &sample_schema(), &args, &["query"]),
            Err(McpGuardError::PinnedParamOverrideAttempt(
                "account_id".to_string()
            ))
        );
    }

    #[test]
    fn pinned_params_are_injected_server_side() {
        let pin = sample_pin();
        let args = obj(&[("query", Value::from("q"))]);
        let expected = obj(&[
            ("query", Value::from("q")),
            ("account_id", Value::from("acct-123")),
        ]);

        assert_eq!(
            prepare_tool_arguments(&pin, &sample_schema(), &args, &["query"]),
            Ok(expected)
        );
    }

    #[test]
    fn unknown_properties_are_rejected_when_additional_properties_forbidden() {
        let pin = sample_pin();
        let args = obj(&[("query", Value::from("q")), ("evil", Value::from(1u64))]);

        assert_eq!(
            prepare_tool_arguments(&pin, &sample_schema(), &args, &["query"]),
            Err(McpGuardError::UnknownProperty)
        );

        let mut permissive = pin;
        permissive.additional_properties_forbidden = false;
        assert!(prepare_tool_arguments(&permissive, &sample_schema(), &args, &["query"]).is_ok());
    }

    #[test]
    fn schema_hash_mismatch_is_rejected_while_delegation_is_enabled() {
        let pin = sample_pin();
        let args = obj(&[("query", Value::from("q"))]);

        assert_eq!(
            prepare_tool_arguments(&pin, &drifted_schema(), &args, &["query"]),
            Err(McpGuardError::SchemaHashMismatch)
        );
    }

    #[test]
    fn non_object_arguments_are_rejected() {
        let pin = sample_pin();
        assert_eq!(
            prepare_tool_arguments(
                &pin,
                &sample_schema(),
                &Value::from("not-an-object"),
                &["query"],
            ),
            Err(McpGuardError::NonObjectArguments)
        );
    }
}
