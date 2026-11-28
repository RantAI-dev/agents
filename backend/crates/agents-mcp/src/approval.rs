//! Constant-time approval binding for delegated MCP tool calls.
//!
//! An approval authorizes exactly one `(approval_id, tenant, actor, server, tool, resource_version,
//! schema, args, expires_at)` tuple so approving `read_record({id})` can never authorize
//! `delete_record({id})`, and expired approvals are always rejected.

use agents_kernel::{TenantId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::McpGuardError;
use crate::jcs::{canonical_json, sha256_bytes};

/// Every security-relevant dimension an MCP approval is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalBinding {
    pub approval_id: Uuid,
    pub tenant_id: TenantId,
    pub actor_id: UserId,
    pub server_id: Uuid,
    pub tool_name: String,
    pub resource_version: u32,
    pub tool_schema_sha256: String,
    pub jcs_args_hash: String,
    pub expires_at_unix: i64,
}

/// Computes a deterministic digest over all approval dimensions using canonical JSON.
#[must_use]
pub fn compute_approval_digest(binding: &ApprovalBinding) -> [u8; 32] {
    let mut fields = Map::new();
    fields.insert(
        "approval_id".to_string(),
        Value::String(binding.approval_id.to_string()),
    );
    fields.insert(
        "tenant_id".to_string(),
        Value::String(binding.tenant_id.to_string()),
    );
    fields.insert(
        "actor_id".to_string(),
        Value::String(binding.actor_id.to_string()),
    );
    fields.insert(
        "server_id".to_string(),
        Value::String(binding.server_id.to_string()),
    );
    fields.insert(
        "tool_name".to_string(),
        Value::String(binding.tool_name.clone()),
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
    fields.insert(
        "expires_at_unix".to_string(),
        Value::from(binding.expires_at_unix),
    );
    sha256_bytes(&canonical_json(&Value::Object(fields)))
}

/// Verifies an approval tuple in constant time and enforces expiration at `now_unix`.
///
/// # Errors
/// Returns [`McpGuardError::ApprovalBindingMismatch`] if expired or any bound dimension differs.
pub fn verify_approval_binding(
    expected: &ApprovalBinding,
    actual: &ApprovalBinding,
    now_unix: i64,
) -> Result<(), McpGuardError> {
    if now_unix >= expected.expires_at_unix || now_unix >= actual.expires_at_unix {
        return Err(McpGuardError::ApprovalBindingMismatch);
    }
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
    use uuid::Uuid;

    use super::{ApprovalBinding, compute_approval_digest, verify_approval_binding};
    use crate::McpGuardError;

    const NOW: i64 = 1_700_000_000;

    fn binding() -> ApprovalBinding {
        ApprovalBinding {
            approval_id: Uuid::now_v7(),
            tenant_id: TenantId::new(),
            actor_id: UserId::new(),
            server_id: Uuid::now_v7(),
            tool_name: "read_record".to_owned(),
            resource_version: 7,
            tool_schema_sha256: "a".repeat(64),
            jcs_args_hash: "b".repeat(64),
            expires_at_unix: NOW + 300,
        }
    }

    #[test]
    fn identical_unexpired_bindings_verify() {
        let expected = binding();
        let actual = expected.clone();
        assert_eq!(verify_approval_binding(&expected, &actual, NOW), Ok(()));
        assert_eq!(
            compute_approval_digest(&expected),
            compute_approval_digest(&actual)
        );
    }

    #[test]
    fn cross_tool_and_cross_server_replay_are_rejected() {
        let expected = binding();
        let mut wrong_tool = expected.clone();
        wrong_tool.tool_name = "delete_record".to_owned();
        assert_eq!(
            verify_approval_binding(&expected, &wrong_tool, NOW),
            Err(McpGuardError::ApprovalBindingMismatch)
        );

        let mut wrong_server = expected.clone();
        wrong_server.server_id = Uuid::now_v7();
        assert_eq!(
            verify_approval_binding(&expected, &wrong_server, NOW),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }

    #[test]
    fn expired_or_mutated_bindings_are_rejected() {
        let expected = binding();
        assert_eq!(
            verify_approval_binding(&expected, &expected, NOW + 300),
            Err(McpGuardError::ApprovalBindingMismatch)
        );

        let mut wrong_args = expected.clone();
        wrong_args.jcs_args_hash = "c".repeat(64);
        assert_eq!(
            verify_approval_binding(&expected, &wrong_args, NOW),
            Err(McpGuardError::ApprovalBindingMismatch)
        );

        let mut wrong_actor = expected.clone();
        wrong_actor.actor_id = UserId::new();
        assert_eq!(
            verify_approval_binding(&expected, &wrong_actor, NOW),
            Err(McpGuardError::ApprovalBindingMismatch)
        );

        let mut wrong_tenant = expected.clone();
        wrong_tenant.tenant_id = TenantId::new();
        assert_eq!(
            verify_approval_binding(&expected, &wrong_tenant, NOW),
            Err(McpGuardError::ApprovalBindingMismatch)
        );

        let mut wrong_id = expected.clone();
        wrong_id.approval_id = Uuid::now_v7();
        assert_eq!(
            verify_approval_binding(&expected, &wrong_id, NOW),
            Err(McpGuardError::ApprovalBindingMismatch)
        );
    }
}
