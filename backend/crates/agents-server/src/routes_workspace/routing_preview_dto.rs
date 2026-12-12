//! Wire DTOs for routing previews (`docs/design/routing-examples.md`): a paired evaluation of
//! every saved test with and without a proposed example, before the example is added. Agent
//! names are resolved at read time and are `null` for an agent the reader cannot open.

use agents_core::ai_policy::RouterEngine;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::routing_tests_dto::RoutingResultDto;

/// The paired totals of a finished preview. The source test (and any test whose message equals
/// the proposal) is in none of these counts; it is reported in `source` instead.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingPreviewSummaryDto {
    /// Tests where both sides answered.
    pub checked: i32,
    pub fixed: i32,
    pub broken: i32,
    pub still_wrong: i32,
    /// A side gave no answer, so nothing can be said about the change.
    pub silent: i32,
    pub unavailable: i32,
}

/// The source test judged with today's pool (`before`) and with the proposal (`after`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingPreviewSourceDto {
    pub before: RoutingResultDto,
    pub after: RoutingResultDto,
}

/// One test whose verdict changed and repeated: `fixed` (wrong, then right) or `broken`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingPreviewChangeDto {
    pub case_id: Uuid,
    pub kind: String,
    pub before: RoutingResultDto,
    pub after: RoutingResultDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingPreviewDto {
    pub id: Uuid,
    pub status: String,
    pub agent_id: Uuid,
    pub agent_name: Option<String>,
    pub text: String,
    /// The engine the caller asked for; `null` means the workspace's configured engine.
    pub engine: Option<String>,
    /// The engine and model behind every answer, null when mixed or nothing answered.
    pub answered_engine: Option<String>,
    pub answered_model: Option<String>,
    pub total_cases: i32,
    pub completed_cases: i32,
    pub error_code: Option<String>,
    /// `null` until the preview finishes.
    pub summary: Option<RoutingPreviewSummaryDto>,
    /// The source test's before/after pair, or `null` when no source case was named.
    pub source: Option<RoutingPreviewSourceDto>,
    pub changes: Vec<RoutingPreviewChangeDto>,
    pub created_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartRoutingPreviewRequest {
    pub agent_id: Uuid,
    pub text: String,
    #[serde(default)]
    pub engine: Option<RouterEngine>,
    #[serde(default)]
    pub source_case_id: Option<Uuid>,
}
