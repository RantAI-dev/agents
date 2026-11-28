//! Wire DTOs for the P2-C routes. Every struct is camelCase and strict.

use agents_billing::plans::PlanTier;
use agents_kernel::{Money, TenantId, UserId};
use agents_mcp::approval::ApprovalBinding;
use agents_mcp::jcs::{canonical_json, sha256_hex};
use agents_prism::patching::RidPatchOp;
use agents_prism::{ManifestFileEntry, PrismKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListQuery {
    pub cursor: Option<Uuid>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismDto {
    pub id: Uuid,
    pub kind: String,
    pub title: String,
    pub latest_version: i32,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismVersionDto {
    pub id: Uuid,
    pub version: i32,
    pub manifest_object_key: String,
    pub content_sha256: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismDetailDto {
    pub prism: PrismDto,
    pub versions: Vec<PrismVersionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismsPage {
    pub data: Vec<PrismDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePrismRequest {
    pub kind: PrismKind,
    pub title: String,
    pub entry_file: String,
    pub files: Vec<ManifestFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePrismVersionRequest {
    pub entry_file: Option<String>,
    pub files: Option<Vec<ManifestFileEntry>>,
    pub base_html: Option<String>,
    pub patch: Option<Vec<RidPatchOp>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePublicLinkRequest {
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicLinkResponse {
    pub token: String,
    pub url: String,
    pub version: i32,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Low,
    Medium,
    High,
}

impl RiskTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDto {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub intended_purpose: String,
    pub risk_tier: String,
    pub system_prompt: String,
    pub version: i32,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentsPage {
    pub data: Vec<AgentDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAgentRequest {
    pub name: String,
    pub description: Option<String>,
    pub intended_purpose: Option<String>,
    pub risk_tier: Option<RiskTier>,
    pub system_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalBindingDto {
    pub approval_id: Uuid,
    pub tenant_id: TenantId,
    pub actor_id: UserId,
    pub server_id: Uuid,
    pub tool_name: String,
    pub resource_version: u32,
    pub tool_schema_sha256: String,
    /// Raw JSON arguments; canonicalized and hashed server-side into JCS form.
    pub args: Value,
    pub expires_at_unix: i64,
}

impl ApprovalBindingDto {
    #[must_use]
    pub fn to_binding(&self) -> ApprovalBinding {
        ApprovalBinding {
            approval_id: self.approval_id,
            tenant_id: self.tenant_id,
            actor_id: self.actor_id,
            server_id: self.server_id,
            tool_name: self.tool_name.clone(),
            resource_version: self.resource_version,
            tool_schema_sha256: self.tool_schema_sha256.clone(),
            jcs_args_hash: sha256_hex(&canonical_json(&self.args)),
            expires_at_unix: self.expires_at_unix,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifyApprovalRequest {
    pub expected: ApprovalBindingDto,
    pub actual: ApprovalBindingDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifyApprovalResponse {
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutKind {
    Plan,
    Topup,
}

impl CheckoutKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Topup => "topup",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutRequest {
    pub kind: CheckoutKind,
    /// Required for `plan` checkouts; must be a non-free rung of `PLAN_LADDER`.
    pub tier: Option<PlanTier>,
    /// Required for `topup` checkouts; whole Frontier credits.
    pub credits: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutResponse {
    pub order_id: Uuid,
    pub external_order_id: String,
    pub amount: Money,
    pub credits_granted: i64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditsResponse {
    pub included_remaining: i64,
    pub pooled_remaining: i64,
    pub topup_remaining: i64,
    pub total_remaining: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MidtransWebhookBody {
    #[serde(alias = "order_id")]
    pub order_id: String,
    #[serde(alias = "transaction_status")]
    pub transaction_status: String,
    #[serde(alias = "status_code")]
    pub status_code: String,
    #[serde(alias = "gross_amount")]
    pub gross_amount: String,
    #[serde(alias = "fraud_status")]
    pub fraud_status: Option<String>,
    #[serde(alias = "signature_key")]
    pub signature_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookResponse {
    pub received: bool,
    pub status: String,
    pub credited: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErasureRequest {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErasureResponse {
    pub state: String,
    pub requested_at: String,
}
