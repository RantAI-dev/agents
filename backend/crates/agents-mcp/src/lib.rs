//! Hardened MCP client, schema-hash pinning, delegated OAuth refresh, and approval gates (M3).

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod approval;
pub mod client;
pub mod jcs;
pub mod pinning;

pub use approval::{ApprovalBinding, compute_approval_digest, verify_approval_binding};
pub use client::{
    MAX_MCP_RESPONSE_BYTES, McpAuthHeaders, McpCallOutput, McpClientError, McpHttpClient,
    McpRemoteTool,
};
pub use jcs::{canonical_json, sha256_hex};
pub use pinning::{
    ListChangedOutcome, ToolSchemaPin, compute_schema_hash, handle_tools_list_changed,
    prepare_tool_arguments,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCredentialMode {
    Personal,
    SharedIndividual,
    TenantService,
}

/// Guard failures raised while preparing a delegated MCP tool call or verifying its approval.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum McpGuardError {
    #[error("delegation is disabled; the tool profile must be re-approved")]
    DelegationDisabled,
    #[error("live tool schema hash does not match the approved pin")]
    SchemaHashMismatch,
    #[error("tool arguments must be a JSON object")]
    NonObjectArguments,
    #[error("unknown tool argument property")]
    UnknownProperty,
    #[error("attempted to override server-pinned parameter: {0}")]
    PinnedParamOverrideAttempt(String),
    #[error("approval binding does not match tenant, actor, version, schema, or arguments")]
    ApprovalBindingMismatch,
}
