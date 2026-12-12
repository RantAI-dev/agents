//! Tenant-scoped agent eval cases and async multi-trial runs. Execution lives in
//! `agent_eval_runner`; grading and the publish check live in `agent_eval_grading`.

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::agent_eval_grading::{
    StoredEvalCaseOutcome, SuiteCase, clean_criteria, clean_history, clean_list,
    load_publish_check, suite_sha256,
};
use super::agent_eval_runner::{EVAL_JOB_KIND, reconcile_stale_runs};
use super::agent_evals_dto::{
    AgentEvalCaseDto, AgentEvalRunDto, AgentEvalsResponse, CreateEvalCaseRequest,
    EvalCaseOutcomeDto, EvalHistoryTurnDto, RunAgentEvalsRequest, UpdateEvalCaseRequest,
};
use super::shared::{authenticate, authorize, authorize_agent_write, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};

pub(crate) const MAX_EVAL_CASES_PER_AGENT: i64 = 30;
const MAX_NAME_CHARS: usize = 200;
const MAX_PROMPT_CHARS: usize = 4_000;

pub(crate) const CASE_COLUMNS: &str = "id, agent_id, name, prompt, history, criteria, \
    reference_answer, source, expected_contains, forbidden_contains, expected_tools, \
    created_at, updated_at";

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct EvalCaseRow {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub name: String,
    pub prompt: String,
    pub history: Jsonb<Vec<EvalHistoryTurnDto>>,
    pub criteria: Jsonb<Vec<String>>,
    pub reference_answer: Option<String>,
    pub source: String,
    pub expected_contains: Jsonb<Vec<String>>,
    pub forbidden_contains: Jsonb<Vec<String>>,
    pub expected_tools: Jsonb<Vec<String>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl EvalCaseRow {
    pub(crate) fn suite_case(&self) -> SuiteCase<'_> {
        SuiteCase {
            id: self.id,
            prompt: &self.prompt,
            history: &self.history.0,
            criteria: &self.criteria.0,
            reference_answer: self.reference_answer.as_deref(),
            expected_contains: &self.expected_contains.0,
            forbidden_contains: &self.forbidden_contains.0,
            expected_tools: &self.expected_tools.0,
        }
    }
}

pub(crate) const RUN_COLUMNS: &str = "id, agent_id, draft_revision, status, passed_cases, \
    total_cases, trials::integer AS trials, completed_trials, total_trials, pass_rate, \
    judge_model, error_code, results_json, run_by, created_at, started_at, finished_at";

#[derive(sqlx::FromRow)]
pub(crate) struct EvalRunRow {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub draft_revision: i32,
    pub status: String,
    pub passed_cases: i32,
    pub total_cases: i32,
    pub trials: i32,
    pub completed_trials: i32,
    pub total_trials: i32,
    pub pass_rate: Option<f32>,
    pub judge_model: Option<String>,
    pub error_code: Option<String>,
    pub results_json: Jsonb<Vec<StoredEvalCaseOutcome>>,
    pub run_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

pub(crate) fn eval_case_dto(r: EvalCaseRow) -> AgentEvalCaseDto {
    AgentEvalCaseDto {
        id: r.id,
        agent_id: r.agent_id,
        name: r.name,
        prompt: r.prompt,
        history: r.history.0,
        criteria: r.criteria.0,
        reference_answer: r.reference_answer,
        source: r.source,
        expected_contains: r.expected_contains.0,
        forbidden_contains: r.forbidden_contains.0,
        expected_tools: r.expected_tools.0,
        created_at: format_iso_utc(r.created_at),
        updated_at: format_iso_utc(r.updated_at),
    }
}

/// Keeps only the outcomes of a case: everything cleared here quotes or is derived from the answer.
fn hide_answer_details(case: &mut EvalCaseOutcomeDto) {
    for trial in &mut case.trials {
        trial.reply_preview.clear();
        trial.failure_reasons.clear();
        trial.tools_called.clear();
        trial.tool_statuses.clear();
        for criterion in &mut trial.criteria {
            criterion.reason.clear();
        }
    }
}

/// An eval run answers with its runner's knowledge, tools and personal context, so access to the
/// agent is not access to the answers.
pub(crate) fn eval_run_dto(r: EvalRunRow, viewer: UserId) -> AgentEvalRunDto {
    let details_hidden = r.run_by != Some(viewer.as_uuid());
    let mut results: Vec<EvalCaseOutcomeDto> = r
        .results_json
        .0
        .into_iter()
        .map(StoredEvalCaseOutcome::into_v2)
        .collect();
    if details_hidden {
        results.iter_mut().for_each(hide_answer_details);
    }
    let duration_ms = match (r.started_at, r.finished_at) {
        (Some(started), Some(finished)) => (finished - started).num_milliseconds().max(0),
        _ => results
            .iter()
            .flat_map(|case| case.trials.iter())
            .map(|trial| i64::try_from(trial.elapsed_ms).unwrap_or(0))
            .sum(),
    };
    AgentEvalRunDto {
        id: r.id,
        agent_id: r.agent_id,
        draft_revision: r.draft_revision,
        status: r.status,
        passed_count: r.passed_cases,
        total_count: r.total_cases,
        trials: r.trials,
        completed_trials: r.completed_trials,
        total_trials: r.total_trials,
        pass_rate: r.pass_rate,
        judge_model: r.judge_model,
        error_code: r.error_code,
        duration_ms,
        results,
        details_hidden,
        created_at: format_iso_utc(r.created_at),
        started_at: r.started_at.map(format_iso_utc),
        finished_at: r.finished_at.map(format_iso_utc),
    }
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

fn has_any_check(
    criteria: &[String],
    expected_contains: &[String],
    forbidden_contains: &[String],
    expected_tools: &[String],
) -> bool {
    !criteria.is_empty()
        || !expected_contains.is_empty()
        || !forbidden_contains.is_empty()
        || !expected_tools.is_empty()
}

fn parse_source(source: Option<String>) -> Result<String, ApiError> {
    match source.as_deref() {
        None | Some("manual") => Ok("manual".to_owned()),
        Some("test_panel") => Ok("test_panel".to_owned()),
        Some(_) => Err(invalid()),
    }
}

fn clean_reference(reference: Option<String>) -> Result<Option<String>, ApiError> {
    match reference {
        None => Ok(None),
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.chars().count() > super::agent_eval_grading::MAX_REFERENCE_CHARS {
                Err(invalid())
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
    }
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db| db.code())
        .as_deref()
        == Some("23505")
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}/evals",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Agent eval cases, active and recent finished runs, and the publish check", body = AgentEvalsResponse),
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

        // A dead run must never wedge the agent behind the one-active-run index.
        reconcile_stale_runs(&mut tx, Some(id))
            .await
            .map_err(|_| internal())?;

        let current_draft_revision: i32 = sqlx::query_scalar(
            "SELECT draft_revision FROM agents WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let case_rows: Vec<EvalCaseRow> = sqlx::query_as(&format!(
            "SELECT {CASE_COLUMNS} FROM agent_eval_cases WHERE agent_id = $1 \
             ORDER BY created_at ASC LIMIT 50"
        ))
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;

        let active_row: Option<EvalRunRow> = sqlx::query_as(&format!(
            "SELECT {RUN_COLUMNS} FROM agent_eval_runs \
             WHERE agent_id = $1 AND status IN ('queued', 'running') \
             ORDER BY created_at DESC, id DESC LIMIT 1"
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;

        let run_rows: Vec<EvalRunRow> = sqlx::query_as(&format!(
            "SELECT {RUN_COLUMNS} FROM agent_eval_runs \
             WHERE agent_id = $1 AND status IN ('passed', 'failed', 'error', 'cancelled') \
             ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC LIMIT 12"
        ))
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;

        let publish_check = load_publish_check(&mut tx, id, current_draft_revision)
            .await
            .map_err(|_| internal())?;

        tx.commit().await.map_err(|_| internal())?;

        let gate_required = !case_rows.is_empty();
        let cases: Vec<AgentEvalCaseDto> = case_rows.into_iter().map(eval_case_dto).collect();
        Ok(Json(AgentEvalsResponse {
            cases,
            recent_runs: run_rows
                .into_iter()
                .map(|row| eval_run_dto(row, principal.user_id))
                .collect(),
            active_run: active_row.map(|row| eval_run_dto(row, principal.user_id)),
            publish_check,
            current_draft_revision,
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
        (status = 400, description = "Invalid case payload, no checks, or cap reached"),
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
            || name.chars().count() > MAX_NAME_CHARS
            || prompt.is_empty()
            || prompt.chars().count() > MAX_PROMPT_CHARS
        {
            return Err(invalid());
        }
        let history =
            clean_history(body.history.as_deref().unwrap_or_default()).map_err(|()| invalid())?;
        let criteria = clean_criteria(body.criteria.unwrap_or_default()).map_err(|()| invalid())?;
        let reference_answer = clean_reference(body.reference_answer)?;
        let source = parse_source(body.source)?;
        let expected_contains = clean_list(body.expected_contains);
        let forbidden_contains = clean_list(body.forbidden_contains);
        let expected_tools = clean_list(body.expected_tools);
        if !has_any_check(
            &criteria,
            &expected_contains,
            &forbidden_contains,
            &expected_tools,
        ) {
            return Err(invalid());
        }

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
                .map_err(|_| internal())?;
        if existing_count >= MAX_EVAL_CASES_PER_AGENT {
            return Err(invalid());
        }

        let row: EvalCaseRow = sqlx::query_as(&format!(
            "INSERT INTO agent_eval_cases \
               (id, tenant_id, agent_id, name, prompt, history, criteria, \
                reference_answer, source, expected_contains, forbidden_contains, \
                expected_tools, created_by, updated_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13) \
             RETURNING {CASE_COLUMNS}"
        ))
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(name)
        .bind(prompt)
        .bind(Jsonb(history))
        .bind(Jsonb(criteria))
        .bind(reference_answer)
        .bind(source)
        .bind(Jsonb(expected_contains))
        .bind(Jsonb(forbidden_contains))
        .bind(Jsonb(expected_tools))
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;

        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(eval_case_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch,
    path = "/v1/agents/{id}/evals/cases/{caseId}",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Agent UUID v7"),
        ("caseId" = Uuid, Path, description = "Eval case UUID v7")
    ),
    request_body = UpdateEvalCaseRequest,
    responses(
        (status = 200, description = "Eval case updated", body = AgentEvalCaseDto),
        (status = 400, description = "Invalid case payload or the result would have no checks"),
        (status = 404, description = "Agent or case not found")
    )
)]
async fn update_eval_case(
    State(state): State<AppState>,
    Path((id, case_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateEvalCaseRequest>,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize_agent_write(&mut tx, principal.user_id, id).await?;

        let current: EvalCaseRow = sqlx::query_as(&format!(
            "SELECT {CASE_COLUMNS} FROM agent_eval_cases WHERE agent_id = $1 AND id = $2"
        ))
        .bind(id)
        .bind(case_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let name = match &body.name {
            None => current.name.clone(),
            Some(None) => return Err(invalid()),
            Some(Some(value)) => {
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.chars().count() > MAX_NAME_CHARS {
                    return Err(invalid());
                }
                trimmed.to_owned()
            }
        };
        let prompt = match &body.prompt {
            None => current.prompt.clone(),
            Some(None) => return Err(invalid()),
            Some(Some(value)) => {
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.chars().count() > MAX_PROMPT_CHARS {
                    return Err(invalid());
                }
                trimmed.to_owned()
            }
        };
        let history = match &body.history {
            None => current.history.0.clone(),
            Some(None) => Vec::new(),
            Some(Some(turns)) => clean_history(turns).map_err(|()| invalid())?,
        };
        let criteria = match body.criteria.clone() {
            None => current.criteria.0.clone(),
            Some(None) => Vec::new(),
            Some(Some(items)) => clean_criteria(items).map_err(|()| invalid())?,
        };
        let reference_answer = match &body.reference_answer {
            None => current.reference_answer.clone(),
            Some(None) => None,
            Some(Some(value)) => clean_reference(Some(value.clone()))?,
        };
        let source = match &body.source {
            None => current.source.clone(),
            Some(None) => return Err(invalid()),
            Some(Some(value)) => parse_source(Some(value.clone()))?,
        };
        let expected_contains = match &body.expected_contains {
            None => current.expected_contains.0.clone(),
            Some(None) => Vec::new(),
            Some(Some(items)) => clean_list(Some(items.clone())),
        };
        let forbidden_contains = match &body.forbidden_contains {
            None => current.forbidden_contains.0.clone(),
            Some(None) => Vec::new(),
            Some(Some(items)) => clean_list(Some(items.clone())),
        };
        let expected_tools = match &body.expected_tools {
            None => current.expected_tools.0.clone(),
            Some(None) => Vec::new(),
            Some(Some(items)) => clean_list(Some(items.clone())),
        };
        if !has_any_check(
            &criteria,
            &expected_contains,
            &forbidden_contains,
            &expected_tools,
        ) {
            return Err(invalid());
        }

        let row: EvalCaseRow = sqlx::query_as(&format!(
            "UPDATE agent_eval_cases SET name = $3, prompt = $4, history = $5, \
               criteria = $6, reference_answer = $7, source = $8, \
               expected_contains = $9, forbidden_contains = $10, expected_tools = $11, \
               updated_by = $12, updated_at = now() \
             WHERE agent_id = $1 AND id = $2 RETURNING {CASE_COLUMNS}"
        ))
        .bind(id)
        .bind(case_id)
        .bind(name)
        .bind(prompt)
        .bind(Jsonb(history))
        .bind(Jsonb(criteria))
        .bind(reference_answer)
        .bind(source)
        .bind(Jsonb(expected_contains))
        .bind(Jsonb(forbidden_contains))
        .bind(Jsonb(expected_tools))
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;

        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(eval_case_dto(row)).into_response())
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
            .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;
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
    request_body = RunAgentEvalsRequest,
    responses(
        (status = 202, description = "Eval run queued", body = AgentEvalRunDto),
        (status = 400, description = "Invalid trials value or no eval cases configured"),
        (status = 404, description = "Agent not found or caller lacks edit access"),
        (status = 409, description = "An eval run is already active for this agent")
    )
)]
async fn run_agent_evals(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        // The body is optional: no bytes at all means the default trial count. (An
        // `Option<Json<_>>` extractor rejects an empty JSON body instead of yielding None.)
        let trials = if body.is_empty() {
            3
        } else {
            serde_json::from_slice::<RunAgentEvalsRequest>(&body)
                .map_err(|_| invalid())?
                .trials
                .unwrap_or(3)
        };
        if !matches!(trials, 1 | 3 | 5) {
            return Err(invalid());
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        authorize_agent_write(&mut tx, principal.user_id, id).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await?;
        reconcile_stale_runs(&mut tx, Some(id))
            .await
            .map_err(|_| internal())?;

        let draft_revision: i32 = sqlx::query_scalar(
            "SELECT draft_revision FROM agents WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let case_rows: Vec<EvalCaseRow> = sqlx::query_as(&format!(
            "SELECT {CASE_COLUMNS} FROM agent_eval_cases WHERE agent_id = $1 \
             ORDER BY created_at ASC LIMIT 30"
        ))
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        if case_rows.is_empty() {
            return Err(invalid());
        }
        let suite_cases: Vec<SuiteCase<'_>> =
            case_rows.iter().map(EvalCaseRow::suite_case).collect();
        let hash = suite_sha256(&suite_cases);
        let total_cases = i32::try_from(case_rows.len()).unwrap_or(0);
        let total_trials = total_cases.saturating_mul(trials);

        let run_id = Uuid::now_v7();
        let row: EvalRunRow = sqlx::query_as(&format!(
            "INSERT INTO agent_eval_runs \
               (id, tenant_id, agent_id, run_by, draft_revision, status, trials, \
                total_cases, total_trials, suite_sha256, results_json) \
             VALUES ($1, $2, $3, $4, $5, 'queued', $6, $7, $8, $9, '[]'::jsonb) \
             RETURNING {RUN_COLUMNS}"
        ))
        .bind(run_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(draft_revision)
        .bind(trials)
        .bind(total_cases)
        .bind(total_trials)
        .bind(hash)
        .fetch_one(tx.conn())
        .await
        .map_err(|error| {
            if is_unique_violation(&error) {
                ApiError::new(ErrorCode::EvalRunActive)
            } else {
                internal()
            }
        })?;

        // Run row and job commit together: a failed enqueue leaves no queued run behind.
        let job_id = agents_worker::queue::enqueue_job_in_tx(
            &mut tx,
            principal.tenant_id,
            principal.user_id,
            EVAL_JOB_KIND,
            json!({ "runId": run_id, "agentId": id }),
        )
        .await
        .map_err(|_| internal())?;
        sqlx::query("UPDATE agent_eval_runs SET job_id = $1 WHERE id = $2")
            .bind(job_id)
            .bind(run_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;

        tx.commit().await.map_err(|_| internal())?;
        Ok((
            StatusCode::ACCEPTED,
            Json(eval_run_dto(row, principal.user_id)),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post,
    path = "/v1/agents/{id}/evals/runs/{runId}/cancel",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Agent UUID v7"),
        ("runId" = Uuid, Path, description = "Eval run UUID v7")
    ),
    responses(
        (status = 200, description = "Eval run cancelled", body = AgentEvalRunDto),
        (status = 404, description = "Agent or run not found"),
        (status = 409, description = "The run has already finished")
    )
)]
async fn cancel_agent_eval_run(
    State(state): State<AppState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize_agent_write(&mut tx, principal.user_id, id).await?;

        let row: Option<EvalRunRow> = sqlx::query_as(&format!(
            "UPDATE agent_eval_runs SET status = 'cancelled', finished_at = now() \
             WHERE agent_id = $1 AND id = $2 AND status IN ('queued', 'running') \
             RETURNING {RUN_COLUMNS}"
        ))
        .bind(id)
        .bind(run_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some(row) = row {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(eval_run_dto(row, principal.user_id)).into_response());
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_eval_runs WHERE agent_id = $1 AND id = $2)",
        )
        .bind(id)
        .bind(run_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if exists {
            Err(ApiError::new(ErrorCode::Conflict))
        } else {
            Err(ApiError::new(ErrorCode::NotFound))
        }
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agent_evals))
        .routes(routes!(create_eval_case))
        .routes(routes!(update_eval_case))
        .routes(routes!(delete_eval_case))
        .routes(routes!(run_agent_evals))
        .routes(routes!(cancel_agent_eval_run))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_without_a_known_runner_is_hidden_from_everyone() {
        let viewer = UserId::new();
        let dto = |run_by| {
            eval_run_dto(
                EvalRunRow {
                    id: Uuid::now_v7(),
                    agent_id: Uuid::now_v7(),
                    draft_revision: 1,
                    status: "passed".to_owned(),
                    passed_cases: 0,
                    total_cases: 0,
                    trials: 1,
                    completed_trials: 0,
                    total_trials: 0,
                    pass_rate: None,
                    judge_model: None,
                    error_code: None,
                    results_json: Jsonb(Vec::new()),
                    run_by,
                    created_at: Utc::now(),
                    started_at: None,
                    finished_at: None,
                },
                viewer,
            )
        };
        assert!(dto(None).details_hidden);
        assert!(!dto(Some(viewer.as_uuid())).details_hidden);
    }
}
