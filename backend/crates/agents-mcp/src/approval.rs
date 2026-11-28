//! Constant-time approval binding for delegated MCP tool calls.
//!
//! An approval authorizes exactly one `(tenant, actor, resource_version, schema, args)` tuple.
//! A mutated call must never be authorized by an approval for a different tuple, so every
//! dimension is folded into one digest and compared with `subtle`'s constant-time equality.

use agents_kernel::{TenantId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use subtle::ConstantTimeEq;

use crate::McpGuardError;
use crate::jcs::{canonical_json, sha256_bytes};

/// Every security-relevant dimension an MCP approval is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalBinding {
    pub tenant_id: TenantId,
    pub actor_id: UserId,
    pub resource_version: u32,
    pub tool_schema_sha256: String,
    pub jcs_args_hash: String,
}

/// Computes a deterministic digest over all approval dimensions using canonical JSON.
#[must_use]
pub fn compute_approval_digest(binding: &ApprovalBinding) -> [u8; 32] {
    let mut fields = Map::new();
    fields.insert(
        "tenant_id".to_string(),
        Value::String(binding.tenant_id.to_string()),
    );
    fields.insert(
        "actor_id".to_string(),
        Value::String(binding.actor_id.to_string()),
    );
    fields.insert(
        "resource_version".to_string(),
        Value::from(u64::from(binding.resource_version)),
    );
    fields.insert(
        "tool_schema_sha256".to_string(),
        Value::String(binding.tool_schema_sha256.clone()),
    );
    fields.insert(
        "jcs_args_hash".to_string(),
        Value::String(binding.jcs_args_hash.clone()),
    );
    sha256_bytes(&canonical_json(&Value::Object(fields)))
}

/// Verifies that an actual approval tuple matches the expected one in constant time.
///
/// # Errors
/// Returns [`McpGuardError::ApprovalBindingMismatch`] if any dimension differs.
pub fn verify_approval_binding(
    expected: &ApprovalBinding,
    actual: &ApprovalBinding,
) -> Result<(), McpGuardError> {
    let expected_digest = compute_approval_digest(expected);
    let actual_digest = compute_approval_digest(actual);
    if bool::from(expected_digest.as_slice().ct_eq(actual_digest.as_slice())) {
        Ok(())
    } else {
        Err(McpGuardError::ApprovalBindingMismatch)
    }
}

#[cfg(test)]
mod tests {
    use agents_kernel::{TenantId, UserId};

    use super::{ApprovalBinding, compute_approval_digest, verify_approval_binding};
    use crate::McpGuardError;

    fn binding() -> ApprovalBinding {
        ApprovalBinding {
            tenant_id: TenantId::new(),
            actor_id: UserId::new(),
            resource_version: 7,
            tool_schema_sha256: "a".repeat(64),
            jcs_args_hash: "b".repeat(64),
        }
    }

    #[test]
    fn identical_bindings_verify_and_share_a_digest() {
        let expected = binding();
        let actual = expected.clone();
        assert_eq!(verify_approval_binding(&expected, &actual), Ok(()));
        assert_eq!(
            compute_approval_digest(&expected),
            compute_approval_digest(&actual)
        );
    }

    #[test]
    fn mutated_arguments_are_rejected() {
        let expected = binding();
        let mut actual = expected.clone();
        actual.jcs_args_hash = "c".repeat(64);
        assert_eq!(
            verify_approval_binding(&expected, &actual),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }

    #[test]
    fn wrong_actor_is_rejected() {
        let expected = binding();
        let mut actual = expected.clone();
        actual.actor_id = UserId::new();
        assert_eq!(
            verify_approval_binding(&expected, &actual),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }

    #[test]
    fn wrong_tenant_is_rejected() {
        let expected = binding();
        let mut actual = expected.clone();
        actual.tenant_id = TenantId::new();
        assert_eq!(
            verify_approval_binding(&expected, &actual),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }

    #[test]
    fn bumped_resource_version_is_rejected() {
        let expected = binding();
        let mut actual = expected.clone();
        actual.resource_version = expected.resource_version + 1;
        assert_eq!(
            verify_approval_binding(&expected, &actual),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }

    #[test]
    fn mutated_tool_schema_hash_is_rejected() {
        let expected = binding();
        let mut actual = expected.clone();
        actual.tool_schema_sha256 = "d".repeat(64);
        assert_eq!(
            verify_approval_binding(&expected, &actual),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }

    #[test]
    fn digest_changes_for_every_bound_dimension() {
        let base = compute_approval_digest(&binding());

        let mut mutated = binding();
        mutated.jcs_args_hash = "c".repeat(64);
        assert_ne!(base, compute_approval_digest(&mutated));

        let mut mutated = binding();
        mutated.actor_id = UserId::new();
        assert_ne!(base, compute_approval_digest(&mutated));

        let mut mutated = binding();
        mutated.tenant_id = TenantId::new();
        assert_ne!(base, compute_approval_digest(&mutated));

        let mut mutated = binding();
        mutated.resource_version += 1;
        assert_ne!(base, compute_approval_digest(&mutated));

        let mut mutated = binding();
        mutated.tool_schema_sha256 = "d".repeat(64);
        assert_ne!(base, compute_approval_digest(&mutated));
    }
}
