//! Hardened MCP client, schema-hash pinning, delegated OAuth refresh, and approval gates (M3).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCredentialMode {
    Personal,
    SharedIndividual,
    TenantService,
}
