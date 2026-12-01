//! Schema-hash pinning, `tools/list_changed` auto-disable, `pinned_params`, and argument
//! validation against the live JSON Schema.
//!
//! A delegated (`shared_individual`) tool profile is only usable while the live MCP schema
//! still matches the hash recorded at approval time. Any schema drift immediately disables
//! delegation until a fresh approval pins the new hash.
//!
//! Validation is deliberately structural (types, `required`, `enum`, nested objects, array items)
//! and never echoes an argument value: a rejection message names the property path and the
//! expectation, so a secret argument can never end up in a client-visible error string.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::McpGuardError;
use crate::jcs::{canonical_json, sha256_hex};

/// Deepest schema nesting this validator descends into. A hostile schema cannot make the
/// validator recurse without bound.
const MAX_SCHEMA_DEPTH: usize = 16;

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
/// malformed, an undeclared property is supplied, a value violates the live schema, or the model
/// tries to override a pinned value.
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
    // Server-pinned values are authoritative and were validated when an admin set them, so they
    // are exempt from the caller-facing validation below.
    let pinned_keys: Vec<String> = pin.pinned_params.keys().cloned().collect();
    validate_against_schema(live_schema, &Value::Object(prepared.clone()), &pinned_keys)?;
    Ok(Value::Object(prepared))
}

/// Validates `args` against the subset of JSON Schema an MCP tool schema actually uses.
///
/// Supported: `type` (including a union such as `["string","null"]`), `required`, `enum`,
/// `properties`, `additionalProperties: false`, and `items` for arrays. Unknown keywords are
/// ignored, which is what makes this safe to run against a vendor schema we did not write.
///
/// # Errors
/// Returns [`McpGuardError::SchemaViolation`] naming the property path and the expectation.
pub fn validate_against_schema(
    schema: &Value,
    args: &Value,
    skip_keys: &[String],
) -> Result<(), McpGuardError> {
    let Some(schema_object) = schema.as_object() else {
        return Ok(());
    };
    validate_object(schema_object, args, "", skip_keys, 0)
}

fn violation(path: &str, expectation: &str) -> McpGuardError {
    McpGuardError::SchemaViolation(format!("{path}: {expectation}"))
}

fn join_path(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

fn validate_object(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
    skip_keys: &[String],
    depth: usize,
) -> Result<(), McpGuardError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(violation(path, "schema nesting is too deep to validate"));
    }
    let type_ok = type_matches(schema.get("type"), value, path)?;
    if !type_ok {
        return Err(violation(path, "value does not match the declared type"));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        return Err(violation(
            path,
            "value is not one of the allowed enum values",
        ));
    }
    if let Some(object) = value.as_object() {
        validate_object_properties(schema, object, path, skip_keys, depth)?;
    }
    if let Some(items) = value.as_array()
        && let Some(item_schema) = schema.get("items").and_then(Value::as_object)
    {
        for (index, item) in items.iter().enumerate() {
            let item_path = format!("{path}[{index}]");
            validate_object(item_schema, item, &item_path, &[], depth + 1)?;
        }
    }
    Ok(())
}

fn validate_object_properties(
    schema: &Map<String, Value>,
    object: &Map<String, Value>,
    path: &str,
    skip_keys: &[String],
    depth: usize,
) -> Result<(), McpGuardError> {
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if skip_keys.iter().any(|skip| skip == name) {
                continue;
            }
            if !object.contains_key(name) {
                return Err(violation(
                    &join_path(path, name),
                    "required property is missing",
                ));
            }
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    let forbid_extra = schema.get("additionalProperties").and_then(Value::as_bool) == Some(false);
    for (key, item) in object {
        if skip_keys.iter().any(|skip| skip == key) {
            continue;
        }
        match properties.and_then(|map| map.get(key)) {
            Some(property_schema) => {
                let property = property_schema.as_object().ok_or_else(|| {
                    violation(&join_path(path, key), "property schema is invalid")
                })?;
                validate_object(property, item, &join_path(path, key), &[], depth + 1)?;
            }
            None if forbid_extra => {
                return Err(violation(&join_path(path, key), "unexpected property"));
            }
            None => {}
        }
    }
    Ok(())
}

/// `type` may be a single name or a union of names; an absent `type` accepts anything.
fn type_matches(
    declared: Option<&Value>,
    value: &Value,
    path: &str,
) -> Result<bool, McpGuardError> {
    let Some(declared) = declared else {
        return Ok(true);
    };
    if let Some(name) = declared.as_str() {
        return Ok(type_name_matches(name, value));
    }
    let Some(names) = declared.as_array() else {
        return Err(violation(path, "schema type is invalid"));
    };
    for name in names.iter().filter_map(Value::as_str) {
        if type_name_matches(name, value) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn type_name_matches(name: &str, value: &Value) -> bool {
    match name {
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value};

    use super::{
        ListChangedOutcome, ToolSchemaPin, compute_schema_hash, handle_tools_list_changed,
        prepare_tool_arguments, validate_against_schema,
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

        // The pin flag and the schema itself both have to permit the extra property: schema
        // validation is independent of what the pin says.
        let open_schema = obj(&[
            ("type", Value::from("object")),
            (
                "properties",
                obj(&[("query", obj(&[("type", Value::from("string"))]))]),
            ),
        ]);
        let mut permissive = pin;
        permissive.additional_properties_forbidden = false;
        permissive.schema_sha256 = compute_schema_hash(&open_schema);
        assert!(prepare_tool_arguments(&permissive, &open_schema, &args, &["query"]).is_ok());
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

    #[test]
    fn missing_required_property_is_rejected() -> Result<(), &'static str> {
        let schema = obj(&[
            ("type", Value::from("object")),
            ("required", Value::from(vec![Value::from("ticket_id")])),
            (
                "properties",
                obj(&[("ticket_id", obj(&[("type", Value::from("string"))]))]),
            ),
        ]);
        let error = validate_against_schema(&schema, &obj(&[]), &[])
            .err()
            .ok_or("rejected")?;
        assert!(error.to_string().contains("ticket_id"), "{error}");
        Ok(())
    }

    #[test]
    fn wrong_scalar_type_is_rejected_without_echoing_the_value() -> Result<(), &'static str> {
        let schema = obj(&[
            ("type", Value::from("object")),
            (
                "properties",
                obj(&[("count", obj(&[("type", Value::from("integer"))]))]),
            ),
        ]);
        let error = validate_against_schema(
            &schema,
            &obj(&[("count", Value::from("secret-value"))]),
            &[],
        )
        .err()
        .ok_or("rejected")?;
        assert!(error.to_string().contains("count"), "{error}");
        assert!(!error.to_string().contains("secret-value"), "{error}");
        Ok(())
    }

    #[test]
    fn enum_nested_object_and_array_items_are_validated() {
        let schema = obj(&[
            ("type", Value::from("object")),
            ("additionalProperties", Value::Bool(false)),
            (
                "properties",
                obj(&[
                    (
                        "mode",
                        obj(&[
                            ("type", Value::from("string")),
                            ("enum", Value::from(vec![Value::from("fast")])),
                        ]),
                    ),
                    (
                        "nested",
                        obj(&[
                            ("type", Value::from("object")),
                            ("additionalProperties", Value::Bool(false)),
                            (
                                "properties",
                                obj(&[("flag", obj(&[("type", Value::from("boolean"))]))]),
                            ),
                        ]),
                    ),
                    (
                        "items",
                        obj(&[
                            ("type", Value::from("array")),
                            ("items", obj(&[("type", Value::from("string"))])),
                        ]),
                    ),
                ]),
            ),
        ]);
        assert!(
            validate_against_schema(&schema, &obj(&[("mode", Value::from("fast"))]), &[]).is_ok()
        );
        assert!(
            validate_against_schema(&schema, &obj(&[("mode", Value::from("slow"))]), &[]).is_err()
        );
        assert!(
            validate_against_schema(
                &schema,
                &obj(&[("nested", obj(&[("other", Value::Bool(true))]))]),
                &[]
            )
            .is_err()
        );
        assert!(
            validate_against_schema(
                &schema,
                &obj(&[("items", Value::from(vec![Value::from(1)]))]),
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn union_types_accept_null_and_skip_keys_are_exempt() {
        let schema = obj(&[
            ("type", Value::from("object")),
            (
                "properties",
                obj(&[(
                    "note",
                    obj(&[(
                        "type",
                        Value::from(vec![Value::from("string"), Value::from("null")]),
                    )]),
                )]),
            ),
        ]);
        assert!(validate_against_schema(&schema, &obj(&[("note", Value::Null)]), &[]).is_ok());
        assert!(validate_against_schema(&schema, &obj(&[("note", Value::from(3))]), &[]).is_err());
        assert!(
            validate_against_schema(
                &schema,
                &obj(&[("pinned", Value::from(3))]),
                &["pinned".to_owned()]
            )
            .is_ok()
        );
    }
}
