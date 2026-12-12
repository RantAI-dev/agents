//! Wire DTOs for routing tests (`docs/design/routing-tests.md`): saved cases, one-off tries and
//! test runs. Agent names are resolved at read time and are `null` for an agent the reader
//! cannot open.

use agents_core::ai_policy::RouterEngine;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// What a case expects: the default assistant, or one named agent.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExpectedDto {
    pub kind: String,
    #[serde(default)]
    pub agent_id: Option<Uuid>,
}

/// One evaluated message's result, as shown for a try, a case's latest result, or a run detail.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingResultDto {
    #[serde(default)]
    pub case_id: Option<Uuid>,
    /// `passed`, `wrong_agent`, `blocked`, `no_answer` or `unavailable`; `null` for a try,
    /// which has no expectation to judge against.
    #[serde(default)]
    pub outcome: Option<String>,
    pub picked_agent_id: Option<Uuid>,
    pub picked_agent_name: Option<String>,
    pub confidence: Option<f32>,
    pub runner_up_agent_id: Option<Uuid>,
    pub runner_up_agent_name: Option<String>,
    pub runner_up_confidence: Option<f32>,
    /// The engine that actually answered (`llm` or `decision_model`), after any failover.
    pub engine: String,
    pub model: String,
    pub latency_ms: Option<i32>,
    /// Whether the expected agent survived the prefilter; `null` for a try (no expectation).
    #[serde(default)]
    pub shortlisted: Option<bool>,
    /// L0, the topic policy or the safety model refused the message.
    pub blocked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingTestCaseDto {
    pub id: Uuid,
    pub message: String,
    pub expected: ExpectedDto,
    pub expected_agent_name: Option<String>,
    pub latest_result: Option<RoutingResultDto>,
    pub created_by: Option<Uuid>,
    pub updated_by: Option<Uuid>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingTestCasesPage {
    pub data: Vec<RoutingTestCaseDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingTestRunDto {
    pub id: Uuid,
    pub status: String,
    /// The engine the caller asked for; `null` means the workspace's configured engine.
    pub engine: Option<String>,
    pub policy_version: i32,
    pub suite_sha256: Option<String>,
    pub total_cases: i32,
    pub completed_cases: i32,
    pub passed_cases: i32,
    pub unavailable_cases: i32,
    pub pass_rate: Option<f32>,
    pub error_code: Option<String>,
    /// The engine and model behind every answer, null when the run was mixed or got no answer.
    /// Two runs are comparable only when this and `suiteSha256` match.
    pub answered_engine: Option<String>,
    pub answered_model: Option<String>,
    pub results: Vec<RoutingResultDto>,
    pub created_by: Option<Uuid>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RoutingTestRunsPage {
    pub data: Vec<RoutingTestRunDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TryRoutingRequest {
    pub message: String,
    #[serde(default)]
    pub engine: Option<RouterEngine>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreateRoutingTestsRequest {
    pub messages: Vec<String>,
    pub expected: ExpectedDto,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateRoutingTestRequest {
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub expected: Option<ExpectedDto>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartRoutingRunRequest {
    #[serde(default)]
    pub engine: Option<RouterEngine>,
}
