//! Tenant-scoped Agent Eval Suite, revision-keyed publish gate runner, and privacy-preserving
//! per-agent/per-version analytics (zero prompt or response content returned).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Instant;

use agents_db::rbac::AccessLevel;
use agents_kb::KbScope;
use agents_kernel::{ApiError, ErrorCode, RunId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use tokio::sync::mpsc;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::agents_mcp::{AGENT_COLUMNS, AgentRow};
use super::default_agents::DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::kb_remote::{HybridSearchOptions, hybrid_kb_search};
use crate::routes_kb_mcp::mcp_skills::render_mcp_skills_block;
use crate::routes_kb_mcp::retrieval::resolve_authorized_kb_scope;
use crate::routes_workspace::chat_context::{
    AgentConfig, PromptInputs, append_sources_to_prompt, build_system_prompt_with_revs,
};
use crate::routes_workspace::chat_grounding::load_user_context;
use crate::routes_workspace::chat_replies::{build_llm_request, resolve_model_for_turn};
use crate::routes_workspace::kb_tools::{
    AgenticLoopContext, SseEmitter, kb_tool_definitions, run_agentic_llm_loop,
};
use crate::routes_workspace::mcp_dispatch::{
    AuthorizedBoundPipeline, AuthorizedMcpTool, load_authorized_bound_pipelines, load_mcp_runtime,
};
use crate::routes_workspace::output_guard::AnswerWatch;

const MAX_EVAL_CASES_PER_AGENT: i64 = 30;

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

#[derive(sqlx::FromRow)]
struct EvalCaseRow {
    id: Uuid,
    agent_id: Uuid,
    name: String,
    prompt: String,
    expected_contains: Jsonb<Vec<String>>,
    forbidden_contains: Jsonb<Vec<String>>,
    expected_tools: Jsonb<Vec<String>>,
    created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct EvalRunRow {
    id: Uuid,
    agent_id: Uuid,
    draft_revision: i32,
    status: String,
    passed_cases: i32,
    total_cases: i32,
    results_json: Jsonb<Vec<EvalCaseOutcomeDto>>,
    created_at: DateTime<Utc>,
}

fn eval_case_dto(r: EvalCaseRow) -> AgentEvalCaseDto {
    AgentEvalCaseDto {
        id: r.id,
        agent_id: r.agent_id,
        name: r.name,
        prompt: r.prompt,
        expected_contains: r.expected_contains.0,
        forbidden_contains: r.forbidden_contains.0,
        expected_tools: r.expected_tools.0,
        created_at: format_iso_utc(r.created_at),
    }
}

fn eval_run_dto(r: EvalRunRow) -> AgentEvalRunDto {
    let duration_ms: i64 = r
        .results_json
        .0
        .iter()
        .map(|o| i64::try_from(o.elapsed_ms).unwrap_or(0))
        .sum();
    AgentEvalRunDto {
        id: r.id,
        agent_id: r.agent_id,
        draft_revision: r.draft_revision,
        status: r.status,
        passed_count: r.passed_cases,
        total_count: r.total_cases,
        duration_ms,
        results: r.results_json.0,
        created_at: format_iso_utc(r.created_at),
    }
}

fn clean_list(items: Option<Vec<String>>) -> Vec<String> {
    items
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .take(20)
        .collect()
}

fn grade_case(case: &EvalCaseRow, reply: &str, tools_called: &[String]) -> Vec<String> {
    let lower_reply = reply.to_ascii_lowercase();
    let mut failures = Vec::new();
    for needle in &case.expected_contains.0 {
        if !lower_reply.contains(&needle.to_ascii_lowercase()) {
            failures.push(format!("Missing expected text: \"{needle}\""));
        }
    }
    for banned in &case.forbidden_contains.0 {
        if lower_reply.contains(&banned.to_ascii_lowercase()) {
            failures.push(format!("Contains forbidden text: \"{banned}\""));
        }
    }
    for req_tool in &case.expected_tools.0 {
        let matched = tools_called
            .iter()
            .any(|t| t.eq_ignore_ascii_case(req_tool));
        if !matched {
            failures.push(format!("Expected tool not called: \"{req_tool}\""));
        }
    }
    failures
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}/evals",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Agent eval cases, recent runs, and publish gate state", body = AgentEvalsResponse),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Agent not found or not granted")
    )
)]
async fn list_agent_evals(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        let current_draft_revision: i32 = sqlx::query_scalar(
            "SELECT draft_revision FROM agents WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let case_rows: Vec<EvalCaseRow> = sqlx::query_as(
            "SELECT id, agent_id, name, prompt, expected_contains, forbidden_contains, \
                    expected_tools, created_at \
             FROM agent_eval_cases WHERE agent_id = $1 ORDER BY created_at ASC LIMIT 50",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let run_rows: Vec<EvalRunRow> = sqlx::query_as(
            "SELECT id, agent_id, draft_revision, status, passed_cases, total_cases, \
                    results_json, created_at \
             FROM agent_eval_runs WHERE agent_id = $1 ORDER BY created_at DESC LIMIT 12",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let cases: Vec<AgentEvalCaseDto> = case_rows.into_iter().map(eval_case_dto).collect();
        let recent_runs: Vec<AgentEvalRunDto> = run_rows.into_iter().map(eval_run_dto).collect();
        let latest_passed_for_current_draft = recent_runs
            .iter()
            .any(|r| r.draft_revision == current_draft_revision && r.status == "passed");
        let gate_required = !cases.is_empty();

        Ok(Json(AgentEvalsResponse {
            cases,
            recent_runs,
            current_draft_revision,
            latest_passed_for_current_draft,
            gate_required,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post,
    path = "/v1/agents/{id}/evals/cases",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    request_body = CreateEvalCaseRequest,
    responses(
        (status = 201, description = "Eval case created", body = AgentEvalCaseDto),
        (status = 400, description = "Invalid case payload or cap reached"),
        (status = 404, description = "Agent not found or caller lacks edit access")
    )
)]
async fn create_eval_case(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateEvalCaseRequest>,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.trim();
        let prompt = body.prompt.trim();
        if name.is_empty()
            || name.chars().count() > 200
            || prompt.is_empty()
            || prompt.chars().count() > 4000
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let expected_contains = clean_list(body.expected_contains);
        let forbidden_contains = clean_list(body.forbidden_contains);
        let expected_tools = clean_list(body.expected_tools);

        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "edit",
            AccessLevel::Edit,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        let existing_count: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM agent_eval_cases WHERE agent_id = $1")
                .bind(id)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if existing_count >= MAX_EVAL_CASES_PER_AGENT {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let row: EvalCaseRow = sqlx::query_as(
            "INSERT INTO agent_eval_cases \
               (id, tenant_id, agent_id, name, prompt, expected_contains, \
                forbidden_contains, expected_tools, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             RETURNING id, agent_id, name, prompt, expected_contains, \
                       forbidden_contains, expected_tools, created_at",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(name)
        .bind(prompt)
        .bind(Jsonb(expected_contains))
        .bind(Jsonb(forbidden_contains))
        .bind(Jsonb(expected_tools))
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok((StatusCode::CREATED, Json(eval_case_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete,
    path = "/v1/agents/{id}/evals/cases/{caseId}",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Agent UUID v7"),
        ("caseId" = Uuid, Path, description = "Eval case UUID v7")
    ),
    responses(
        (status = 204, description = "Eval case deleted"),
        (status = 404, description = "Agent or case not found")
    )
)]
async fn delete_eval_case(
    State(state): State<AppState>,
    Path((id, case_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "edit",
            AccessLevel::Edit,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        let deleted = sqlx::query("DELETE FROM agent_eval_cases WHERE agent_id = $1 AND id = $2")
            .bind(id)
            .bind(case_id)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if deleted.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post,
    path = "/v1/agents/{id}/evals/run",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Eval suite run completed and persisted for current draft revision", body = AgentEvalRunDto),
        (status = 400, description = "No eval cases configured for this agent"),
        (status = 404, description = "Agent not found or caller lacks edit access")
    )
)]
async fn run_agent_evals(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let suite_started = Instant::now();

        // 1. Short TenantTx: authorize Edit, load agent draft, eval cases, and authorized scopes.
        let (
            draft_rev,
            base_prompt,
            base_prompt_revs,
            model_id,
            cite_sources,
            kb_scope,
            mcp_tools,
            bound_pipelines,
            tools,
            cases,
        ) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let req = resource_request(
                principal.user_id,
                "agents",
                "agent",
                id,
                "edit",
                AccessLevel::Edit,
            );
            authorize(&mut tx, &req, ErrorCode::NotFound).await?;

            let row: AgentRow = sqlx::query_as(&format!(
                "SELECT {AGENT_COLUMNS} FROM agents WHERE id = $1 AND deleted_at IS NULL",
            ))
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

            let cases: Vec<EvalCaseRow> = sqlx::query_as(
                "SELECT id, agent_id, name, prompt, expected_contains, forbidden_contains, \
                        expected_tools, created_at \
                 FROM agent_eval_cases WHERE agent_id = $1 ORDER BY created_at ASC LIMIT 30",
            )
            .bind(id)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            if cases.is_empty() {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }

            let agent_cfg = AgentConfig {
                agent_id: row.id,
                tenant_id: principal.tenant_id.as_uuid(),
                agent_version_id: Uuid::nil(),
                intended_purpose: row.intended_purpose,
                system_prompt: row.system_prompt,
                model_id: row.model_id.clone(),
                kb_ids: row.kb_ids,
                tool_ids: row.tool_ids,
                pipeline_ids: row.pipeline_ids,
                cite_sources: row.cite_sources,
                only_from_sources: row.only_from_sources,
                memory_enabled: false,
                answer_length: row.answer_length,
                refused_topics: row.refused_topics,
            };
            let is_kc = agent_cfg.intended_purpose == DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
            let kb_req = KbScope::narrow(&agent_cfg.kb_ids, None, is_kc);
            let kb_scope = resolve_authorized_kb_scope(&mut tx, principal.user_id, &kb_req).await?;
            let user_ctx =
                load_user_context(&mut tx, principal.user_id, None, true, true, false, false)
                    .await?;
            let mcp_runtime = load_mcp_runtime(
                &mut tx,
                principal.user_id,
                Some(agent_cfg.agent_id),
                &agent_cfg.tool_ids,
            )
            .await?;
            let mcp_tools = mcp_runtime.tools;
            let mcp_skills = render_mcp_skills_block(&mcp_runtime.skills);
            let bound_pipelines = load_authorized_bound_pipelines(
                &mut tx,
                principal.user_id,
                &agent_cfg.pipeline_ids,
            )
            .await?;

            let mut tools: Vec<Value> = mcp_tools
                .iter()
                .map(AuthorizedMcpTool::to_openai_tool)
                .collect();
            tools.extend(
                bound_pipelines
                    .iter()
                    .map(AuthorizedBoundPipeline::to_openai_tool),
            );
            let has_kb_tools = !kb_scope.is_empty();
            if has_kb_tools {
                tools.extend(kb_tool_definitions());
            }
            let ai_policy = agents_db::ai_policy::AiPolicyStore::get(&mut tx)
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            let today = Utc::now().format("%Y-%m-%d").to_string();
            let built = build_system_prompt_with_revs(&PromptInputs {
                agent: Some(&agent_cfg),
                org_instructions: &ai_policy.policy.instructions.text,
                user_ctx: &user_ctx,
                project_name: "",
                instructions: "",
                project_files: None,
                design_system: None,
                attached_prisms: None,
                attached_files: None,
                mcp_skills: mcp_skills.as_deref(),
                sources: &[],
                cite_sources: agent_cfg.cite_sources,
                is_knowledge_chat: is_kc,
                has_kb_tools,
                today: &today,
            });
            let base_prompt = built.text;
            let base_prompt_revs = built.prompt_revs;
            tx.commit()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            (
                row.draft_revision,
                base_prompt,
                base_prompt_revs,
                row.model_id,
                row.cite_sources,
                kb_scope,
                mcp_tools,
                bound_pipelines,
                tools,
                cases,
            )
        };

        // 2. Run every eval case strictly OUTSIDE TenantTx (ephemeral: zero chat/memory writes).
        let model = resolve_model_for_turn(&state, Some(model_id.as_str()), false);
        let mut outcomes: Vec<EvalCaseOutcomeDto> = Vec::with_capacity(cases.len());
        let mut passed_count = 0_i32;
        let mut loop_ran = false;

        for case in &cases {
            let case_start = Instant::now();
            let mut prompt_for_case = base_prompt.clone();
            let initial_citations = if !kb_scope.is_empty() {
                let query: String = case.prompt.trim().chars().take(1000).collect();
                if let Ok(search) = hybrid_kb_search(
                    &state,
                    &principal,
                    &kb_scope,
                    &HybridSearchOptions {
                        query,
                        limit: 5,
                        ..HybridSearchOptions::default()
                    },
                )
                .await
                {
                    append_sources_to_prompt(&mut prompt_for_case, &search.hits, cite_sources);
                    if cite_sources {
                        search.hits
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };

            let eval_run_id = RunId::new();
            let (reply, tools_called, failed) = match build_llm_request(
                &state,
                &case.prompt,
                &model,
                &prompt_for_case,
                &[],
                &tools,
                &[],
                None,
            ) {
                Some((client, llm_request, _)) => {
                    loop_ran = true;
                    let (tx, _rx) = mpsc::channel::<Result<String, Infallible>>(1);
                    let mut emitter = SseEmitter::new(eval_run_id, tx);
                    let loop_ctx = AgenticLoopContext {
                        kb_scope: &kb_scope,
                        mcp_tools: &mcp_tools,
                        bound_pipelines: &bound_pipelines,
                        memory_policy: None,
                        session_id: None,
                        cite_sources,
                        record_telemetry: false,
                        agent_id: Some(id),
                        agent_version_id: None,
                        run_id: eval_run_id.as_uuid(),
                        policy: None,
                    };
                    let turn = run_agentic_llm_loop(
                        &state,
                        &principal,
                        &client,
                        llm_request,
                        &loop_ctx,
                        initial_citations,
                        &mut emitter,
                        AnswerWatch::off(),
                    )
                    .await;
                    (turn.reply, turn.tools_called, turn.failed)
                }
                None => {
                    let marker = if initial_citations.is_empty() {
                        ""
                    } else {
                        " [1]"
                    };
                    (format!("Echo: {}{marker}", case.prompt), Vec::new(), false)
                }
            };

            let mut failure_reasons = grade_case(case, &reply, &tools_called);
            if failed {
                failure_reasons.push("Model stream returned an error".to_owned());
            }
            let passed = failure_reasons.is_empty();
            if passed {
                passed_count = passed_count.saturating_add(1);
            }
            let reply_preview: String = reply.chars().take(280).collect();
            let elapsed_ms = u64::try_from(case_start.elapsed().as_millis()).unwrap_or(0);
            outcomes.push(EvalCaseOutcomeDto {
                case_id: case.id,
                name: case.name.clone(),
                passed,
                failure_reasons,
                tools_called,
                reply_preview,
                elapsed_ms,
            });
        }

        let total_count = i32::try_from(outcomes.len()).unwrap_or(0);
        let status = if passed_count == total_count && total_count > 0 {
            "passed"
        } else {
            "failed"
        };
        let _suite_elapsed_ms = i64::try_from(suite_started.elapsed().as_millis()).unwrap_or(0);

        // 3. Persist eval run in a short TenantTx keyed to `draft_rev`.
        let prompt_revs = if loop_ran {
            format!(
                "{base_prompt_revs} {}",
                agents_prompts::prompt(agents_prompts::PromptId::ToolLoop).provenance()
            )
        } else {
            base_prompt_revs
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let run_row: EvalRunRow = sqlx::query_as(
            "INSERT INTO agent_eval_runs \
               (id, tenant_id, agent_id, run_by, draft_revision, status, \
                passed_cases, total_cases, results_json, prompt_revs) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             RETURNING id, agent_id, draft_revision, status, passed_cases, total_cases, \
                       results_json, created_at",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(draft_rev)
        .bind(status)
        .bind(passed_count)
        .bind(total_count)
        .bind(Jsonb(outcomes))
        .bind(Some(prompt_revs))
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        Ok(Json(eval_run_dto(run_row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}/analytics",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Privacy-preserving per-agent/per-version analytics (zero prompt text)", body = AgentAnalyticsDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Agent not found or not granted")
    )
)]
async fn get_agent_analytics(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = $1 AND deleted_at IS NULL)",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if !exists {
            return Err(ApiError::new(ErrorCode::NotFound));
        }

        // Map version UUID -> integer version number for clean reporting.
        let version_rows: Vec<(Uuid, i32)> =
            sqlx::query_as("SELECT id, version FROM agent_versions WHERE agent_id = $1")
                .bind(id)
                .fetch_all(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let version_numbers: BTreeMap<Uuid, i32> = version_rows.into_iter().collect();

        let run_aggs: Vec<(Option<Uuid>, i64, i64)> = sqlx::query_as(
            "SELECT agent_version_id, count(*)::bigint, \
                    count(*) FILTER (WHERE status = 'failed')::bigint \
             FROM chat_runs WHERE agent_id = $1 \
             GROUP BY agent_version_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let usage_aggs: Vec<(Option<Uuid>, i64, i64)> = sqlx::query_as(
            "SELECT agent_version_id, \
                    COALESCE(SUM(input_tokens), 0)::bigint, \
                    COALESCE(SUM(output_tokens), 0)::bigint \
             FROM usage_events WHERE agent_id = $1 \
             GROUP BY agent_version_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let tool_ver_aggs: Vec<(Option<Uuid>, i64)> = sqlx::query_as(
            "SELECT agent_version_id, count(*)::bigint \
             FROM agent_tool_events WHERE agent_id = $1 \
             GROUP BY agent_version_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let tool_rows: Vec<(String, String, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT tool_kind, tool_name, count(*)::bigint, \
                    count(*) FILTER (WHERE NOT ok)::bigint, \
                    count(*) FILTER (WHERE approval_required)::bigint, \
                    COALESCE(AVG(elapsed_ms), 0)::bigint \
             FROM agent_tool_events WHERE agent_id = $1 \
             GROUP BY tool_kind, tool_name \
             ORDER BY count(*) DESC LIMIT 30",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let (total_tool_calls, failed_tool_calls, avg_tool_latency_ms): (i64, i64, i64) =
            sqlx::query_as(
                "SELECT count(*)::bigint, \
                        count(*) FILTER (WHERE NOT ok)::bigint, \
                        COALESCE(AVG(elapsed_ms), 0)::bigint \
                 FROM agent_tool_events WHERE agent_id = $1",
            )
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let mut by_ver_map: BTreeMap<Option<Uuid>, AgentAnalyticsVersionDto> = BTreeMap::new();
        for (ver_id, runs, failed_runs) in run_aggs {
            let entry = by_ver_map
                .entry(ver_id)
                .or_insert_with(|| AgentAnalyticsVersionDto {
                    agent_version_id: ver_id,
                    version: ver_id.and_then(|vid| version_numbers.get(&vid).copied()),
                    runs: 0,
                    failed_runs: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_calls: 0,
                });
            entry.runs = runs;
            entry.failed_runs = failed_runs;
        }
        for (ver_id, in_tok, out_tok) in usage_aggs {
            let entry = by_ver_map
                .entry(ver_id)
                .or_insert_with(|| AgentAnalyticsVersionDto {
                    agent_version_id: ver_id,
                    version: ver_id.and_then(|vid| version_numbers.get(&vid).copied()),
                    runs: 0,
                    failed_runs: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_calls: 0,
                });
            entry.input_tokens = in_tok;
            entry.output_tokens = out_tok;
        }
        for (ver_id, calls) in tool_ver_aggs {
            let entry = by_ver_map
                .entry(ver_id)
                .or_insert_with(|| AgentAnalyticsVersionDto {
                    agent_version_id: ver_id,
                    version: ver_id.and_then(|vid| version_numbers.get(&vid).copied()),
                    runs: 0,
                    failed_runs: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_calls: 0,
                });
            entry.tool_calls = calls;
        }

        let mut by_version: Vec<AgentAnalyticsVersionDto> = by_ver_map.into_values().collect();
        by_version.sort_by_key(|a| std::cmp::Reverse(a.version));

        let total_runs: i64 = by_version.iter().map(|v| v.runs).sum();
        let failed_runs: i64 = by_version.iter().map(|v| v.failed_runs).sum();
        let input_tokens: i64 = by_version.iter().map(|v| v.input_tokens).sum();
        let output_tokens: i64 = by_version.iter().map(|v| v.output_tokens).sum();
        let failure_rate = if total_runs > 0 {
            (failed_runs as f64) / (total_runs as f64)
        } else {
            0.0
        };

        let by_tool = tool_rows
            .into_iter()
            .map(
                |(tool_kind, tool_name, calls, failed_calls, approval_requests, avg_latency_ms)| {
                    AgentAnalyticsToolDto {
                        tool_kind,
                        tool_name,
                        calls,
                        failed_calls,
                        approval_requests,
                        avg_latency_ms,
                    }
                },
            )
            .collect();

        Ok(Json(AgentAnalyticsDto {
            total_runs,
            failed_runs,
            failure_rate,
            input_tokens,
            output_tokens,
            total_tool_calls,
            failed_tool_calls,
            avg_tool_latency_ms,
            by_version,
            by_tool,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agent_evals))
        .routes(routes!(create_eval_case))
        .routes(routes!(delete_eval_case))
        .routes(routes!(run_agent_evals))
        .routes(routes!(get_agent_analytics))
}
