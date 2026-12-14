//! Strict camelCase wire types for the Phase 5 product-parity routes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DesignSystemDto {
    pub id: Uuid,
    pub name: String,
    pub tokens_json: Value,
    pub design_rules_md: String,
    pub created_at: String,
    pub updated_at: String,
    /// Token paths no renderer reads; the save still succeeds, these just have no effect.
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DesignSystemsPage {
    pub data: Vec<DesignSystemDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateDesignSystemRequest {
    pub name: String,
    pub tokens_json: Value,
    #[serde(default)]
    pub design_rules_md: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AgentDraftPayload {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub model_id: String,
    pub answer_length: String,
    pub cite_sources: bool,
    pub only_from_sources: bool,
    pub opening_questions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DraftAgentRequest {
    pub prompt: String,
    #[serde(default)]
    pub current_draft: Option<AgentDraftPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DraftAgentResponse {
    pub draft: AgentDraftPayload,
    pub summary: String,
    pub used_llm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AgentGrantDto {
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub access_level: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AgentGrantsResponse {
    pub data: Vec<AgentGrantDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpsertAgentGrantRequest {
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub access_level: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InviteUserRequest {
    pub email: String,
    pub display_name: String,
    #[serde(default)]
    pub role_slug: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InvitedUserDto {
    pub user_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role_slug: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AccessCheckRequest {
    pub user_id: Uuid,
    pub feature_key: String,
    pub permission: String,
    pub resource_kind: String,
    pub resource_id: Uuid,
    pub required_level: String,
    #[serde(default)]
    pub target_org_unit_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AccessCheckResponse {
    pub decision: String,
    pub allowed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct IdentityProviderDto {
    pub id: Uuid,
    pub kind: String,
    pub display_name: String,
    pub issuer_url: String,
    pub client_id: String,
    pub verified_domains: Vec<String>,
    pub pending_domain: Option<String>,
    pub dns_txt_token: Option<String>,
    pub is_enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct IdentityProvidersPage {
    pub data: Vec<IdentityProviderDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateIdentityProviderRequest {
    pub kind: String,
    pub display_name: String,
    pub issuer_url: String,
    pub client_id: String,
    #[serde(default)]
    pub pending_domain: Option<String>,
}
