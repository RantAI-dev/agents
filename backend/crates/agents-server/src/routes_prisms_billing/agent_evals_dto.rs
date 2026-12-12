//! Wire DTOs for the agent eval suite and analytics (`agent_evals.rs` handlers).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::routes_workspace::common::double_option;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalHistoryTurnDto {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentEvalCaseDto {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub name: String,
    pub prompt: String,
    pub history: Vec<EvalHistoryTurnDto>,
    pub criteria: Vec<String>,
    pub reference_answer: Option<String>,
    pub source: String,
    pub expected_contains: Vec<String>,
    pub forbidden_contains: Vec<String>,
    pub expected_tools: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateEvalCaseRequest {
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub history: Option<Vec<EvalHistoryTurnDto>>,
    #[serde(default)]
    pub criteria: Option<Vec<String>>,
    #[serde(default)]
    pub reference_answer: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub expected_contains: Option<Vec<String>>,
    #[serde(default)]
    pub forbidden_contains: Option<Vec<String>>,
    #[serde(default)]
    pub expected_tools: Option<Vec<String>>,
}

/// Tri-state patch: absent keeps the stored value, `null` clears it (where clearing is
/// allowed), a value sets it. `name` and `prompt` cannot be cleared.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateEvalCaseRequest {
    #[serde(default, with = "double_option")]
    pub name: Option<Option<String>>,
    #[serde(default, with = "double_option")]
    pub prompt: Option<Option<String>>,
    #[serde(default, with = "double_option")]
    pub history: Option<Option<Vec<EvalHistoryTurnDto>>>,
    #[serde(default, with = "double_option")]
    pub criteria: Option<Option<Vec<String>>>,
    #[serde(default, with = "double_option")]
    pub reference_answer: Option<Option<String>>,
    #[serde(default, with = "double_option")]
    pub source: Option<Option<String>>,
    #[serde(default, with = "double_option")]
    pub expected_contains: Option<Option<Vec<String>>>,
    #[serde(default, with = "double_option")]
    pub forbidden_contains: Option<Option<Vec<String>>>,
    #[serde(default, with = "double_option")]
    pub expected_tools: Option<Option<Vec<String>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunAgentEvalsRequest {
    pub trials: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalCriterionOutcomeDto {
    pub index: i32,
    pub met: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalToolStatusDto {
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalTrialOutcomeDto {
    pub status: String,
    pub failure_reasons: Vec<String>,
    pub criteria: Vec<EvalCriterionOutcomeDto>,
    pub tools_called: Vec<String>,
    pub tool_statuses: Vec<EvalToolStatusDto>,
    pub reply_preview: String,
    pub elapsed_ms: u64,
}

/// One case's result in a v2 run. `result` is `passed`, `failed`, or `error`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalCaseOutcomeDto {
    pub case_id: Uuid,
    pub name: String,
    pub result: String,
    pub passes: i32,
    pub failures: i32,
    pub errors: i32,
    pub flaky: bool,
    pub trials: Vec<EvalTrialOutcomeDto>,
}

/// The publish gate's verdict. `reason` is one of `no_cases`, `no_run`, `latest_failed`,
/// `suite_changed`, `unsaved`, or `ok`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishCheckDto {
    pub satisfied: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentEvalRunDto {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub draft_revision: i32,
    pub status: String,
    pub passed_count: i32,
    pub total_count: i32,
    pub trials: i32,
    pub completed_trials: i32,
    pub total_trials: i32,
    pub pass_rate: Option<f32>,
    pub judge_model: Option<String>,
    pub error_code: Option<String>,
    pub duration_ms: i64,
    pub results: Vec<EvalCaseOutcomeDto>,
    /// True when someone else ran this: reply previews, failure reasons, tool details and judge
    /// notes are empty because they come from what the runner could reach.
    pub details_hidden: bool,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentEvalsResponse {
    pub cases: Vec<AgentEvalCaseDto>,
    pub recent_runs: Vec<AgentEvalRunDto>,
    pub active_run: Option<AgentEvalRunDto>,
    pub publish_check: PublishCheckDto,
    pub current_draft_revision: i32,
    pub gate_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentAnalyticsVersionDto {
    pub agent_version_id: Option<Uuid>,
    pub version: Option<i32>,
    pub runs: i64,
    pub failed_runs: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub tool_calls: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentAnalyticsToolDto {
    pub tool_kind: String,
    /// Empty when `nameHidden` is true.
    pub tool_name: String,
    /// True on the one row that adds up every MCP tool the caller may not see.
    pub name_hidden: bool,
    pub calls: i64,
    pub failed_calls: i64,
    pub approval_requests: i64,
    pub avg_latency_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentAnalyticsDto {
    pub total_runs: i64,
    pub failed_runs: i64,
    pub failure_rate: f64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tool_calls: i64,
    pub failed_tool_calls: i64,
    pub avg_tool_latency_ms: i64,
    pub by_version: Vec<AgentAnalyticsVersionDto>,
    pub by_tool: Vec<AgentAnalyticsToolDto>,
}
