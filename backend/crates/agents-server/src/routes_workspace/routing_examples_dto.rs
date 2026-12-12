//! Wire DTOs for workspace routing examples (`docs/design/routing-examples.md`): examples kept
//! apart from an agent's published version, read back by an AI-policy admin and, for one agent,
//! by whoever may edit that agent. Agent names are resolved at read time and are `null` for an
//! agent the reader cannot open.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// One workspace routing example on an agent (`GET/POST /v1/admin/routing/examples`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingExampleDto {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub agent_name: Option<String>,
    pub text: String,
    pub created_by: Option<Uuid>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingExamplesPage {
    pub data: Vec<RoutingExampleDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreateRoutingExampleRequest {
    pub agent_id: Uuid,
    pub text: String,
}

/// One row of `GET /v1/agents/{id}/routing-examples`, for the agent's editors.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentRoutingExampleDto {
    pub id: Uuid,
    pub text: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentRoutingExamplesPage {
    pub data: Vec<AgentRoutingExampleDto>,
}
