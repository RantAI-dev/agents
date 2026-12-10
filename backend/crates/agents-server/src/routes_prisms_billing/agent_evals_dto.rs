//! Wire DTOs for the agent eval suite and analytics (`agent_evals.rs` handlers).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentEvalCaseDto {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub name: String,
    pub prompt: String,
    pub expected_contains: Vec<String>,
    pub forbidden_contains: Vec<String>,
    pub expected_tools: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateEvalCaseRequest {
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub expected_contains: Option<Vec<String>>,
    #[serde(default)]
    pub forbidden_contains: Option<Vec<String>>,
    #[serde(default)]
    pub expected_tools: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalCaseOutcomeDto {
    pub case_id: Uuid,
    pub name: String,
    pub passed: bool,
    pub failure_reasons: Vec<String>,
    pub tools_called: Vec<String>,
    pub reply_preview: String,
    pub elapsed_ms: u64,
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
    pub duration_ms: i64,
    pub results: Vec<EvalCaseOutcomeDto>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentEvalsResponse {
    pub cases: Vec<AgentEvalCaseDto>,
    pub recent_runs: Vec<AgentEvalRunDto>,
    pub current_draft_revision: i32,
    pub latest_passed_for_current_draft: bool,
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
    pub tool_name: String,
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
