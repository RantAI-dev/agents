//! Reading saved routing tests and runs back out (`docs/design/routing-tests.md`): rows to wire
//! types, agent names resolved only for agents the reader may use, and each case's latest result.

use std::collections::HashMap;

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, format_iso_utc, format_iso_utc_opt};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::common::internal;
use super::routing_eval::StoredRoutingResult;
use super::routing_tests_dto::{
    ExpectedDto, RoutingResultDto, RoutingTestCaseDto, RoutingTestRunDto,
};
use crate::routes_kb_mcp::visible_resource_ids;

/// Agent names for agents the reader may use; anything else stays absent (rendered `null`).
pub(super) async fn resolve_names(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, String>, ApiError> {
    let mut unique: Vec<Uuid> = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() {
        return Ok(HashMap::new());
    }
    let visible = visible_resource_ids(tx, principal.user_id, "agents", "agent", &unique).await?;
    if visible.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT a.id, v.name FROM agents a \
         JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
         WHERE a.id = ANY($1) AND a.deleted_at IS NULL",
    )
    .bind(&visible)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows.into_iter().collect())
}

pub(super) fn stored_to_dto(
    result: &StoredRoutingResult,
    names: &HashMap<Uuid, String>,
) -> RoutingResultDto {
    RoutingResultDto {
        case_id: Some(result.case_id),
        outcome: Some(result.outcome.clone()),
        picked_agent_id: result.picked_agent_id,
        picked_agent_name: result
            .picked_agent_id
            .and_then(|id| names.get(&id).cloned()),
        confidence: result.confidence,
        runner_up_agent_id: result.runner_up_agent_id,
        runner_up_agent_name: result
            .runner_up_agent_id
            .and_then(|id| names.get(&id).cloned()),
        runner_up_confidence: result.runner_up_confidence,
        engine: result.engine.clone(),
        model: result.model.clone(),
        latency_ms: result.latency_ms,
        shortlisted: result.shortlisted,
        blocked: result.outcome == "blocked",
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct CaseRow {
    pub(super) id: Uuid,
    pub(super) message: String,
    pub(super) expected_kind: String,
    pub(super) expected_agent_id: Option<Uuid>,
    pub(super) created_by: Option<Uuid>,
    pub(super) updated_by: Option<Uuid>,
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
}

pub(super) const CASE_ROW_COLUMNS: &str = "id, message, expected_kind, expected_agent_id, created_by, \
    updated_by, created_at, updated_at";

/// The newest graded run and when it read the cases. Cancelled and failed-to-run runs carry no
/// results, so they must not hide the last real ones.
async fn latest_finished_results(
    tx: &mut TenantTx<'_>,
) -> Result<(Option<DateTime<Utc>>, Vec<StoredRoutingResult>), ApiError> {
    type FinishedRun = (Option<DateTime<Utc>>, Jsonb<Vec<StoredRoutingResult>>);
    let row: Option<FinishedRun> = sqlx::query_as(
        "SELECT started_at, results FROM routing_test_runs \
         WHERE proposal_agent_id IS NULL AND status IN ('passed', 'failed') \
         ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row
        .map(|(started_at, results)| (started_at, results.0))
        .unwrap_or_default())
}

pub(super) async fn case_dtos(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    rows: Vec<CaseRow>,
) -> Result<Vec<RoutingTestCaseDto>, ApiError> {
    let (read_at, latest) = latest_finished_results(tx).await?;
    let mut name_ids: Vec<Uuid> = Vec::new();
    for row in &rows {
        if let Some(agent_id) = row.expected_agent_id {
            name_ids.push(agent_id);
        }
        if let Some(result) = latest.iter().find(|result| result.case_id == row.id) {
            if let Some(agent_id) = result.picked_agent_id {
                name_ids.push(agent_id);
            }
            if let Some(agent_id) = result.runner_up_agent_id {
                name_ids.push(agent_id);
            }
        }
    }
    let names = resolve_names(tx, principal, &name_ids).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            // A result graded against an older message or expectation says nothing about this one.
            let latest_result = latest
                .iter()
                .find(|result| {
                    result.case_id == row.id && read_at.is_some_and(|at| row.updated_at <= at)
                })
                .map(|result| stored_to_dto(result, &names));
            RoutingTestCaseDto {
                expected_agent_name: row.expected_agent_id.and_then(|id| names.get(&id).cloned()),
                id: row.id,
                message: row.message,
                expected: ExpectedDto {
                    kind: row.expected_kind,
                    agent_id: row.expected_agent_id,
                },
                latest_result,
                created_by: row.created_by,
                updated_by: row.updated_by,
                created_at: format_iso_utc(row.created_at),
                updated_at: format_iso_utc(row.updated_at),
            }
        })
        .collect())
}

#[derive(sqlx::FromRow)]
pub(super) struct RunRow {
    pub(super) id: Uuid,
    pub(super) status: String,
    pub(super) engine: Option<String>,
    pub(super) policy_version: i32,
    pub(super) suite_sha256: Option<String>,
    pub(super) total_cases: i32,
    pub(super) completed_cases: i32,
    pub(super) passed_cases: i32,
    pub(super) unavailable_cases: i32,
    pub(super) pass_rate: Option<f32>,
    pub(super) results: Jsonb<Vec<StoredRoutingResult>>,
    pub(super) error_code: Option<String>,
    pub(super) created_by: Option<Uuid>,
    pub(super) created_at: DateTime<Utc>,
    pub(super) started_at: Option<DateTime<Utc>>,
    pub(super) finished_at: Option<DateTime<Utc>>,
}

pub(super) const RUN_ROW_COLUMNS: &str = "id, status, engine, policy_version, suite_sha256, total_cases, \
    completed_cases, passed_cases, unavailable_cases, pass_rate, results, error_code, \
    created_by, created_at, started_at, finished_at";

/// The one engine and model behind every answer of a run, or `None` when it was mixed (a failover)
/// or nothing answered. Two runs compare only when this matches.
fn answered_by(results: &[StoredRoutingResult]) -> Option<(String, String)> {
    let mut seen = results
        .iter()
        .filter(|result| !result.model.is_empty())
        .map(|result| (&result.engine, &result.model));
    let first = seen.next()?;
    seen.all(|other| other == first)
        .then(|| (first.0.clone(), first.1.clone()))
}

pub(super) fn run_dto(row: RunRow, results: Vec<RoutingResultDto>) -> RoutingTestRunDto {
    let (answered_engine, answered_model) = answered_by(&row.results.0).unzip();
    RoutingTestRunDto {
        answered_engine,
        answered_model,
        id: row.id,
        status: row.status,
        engine: row.engine,
        policy_version: row.policy_version,
        suite_sha256: row.suite_sha256,
        total_cases: row.total_cases,
        completed_cases: row.completed_cases,
        passed_cases: row.passed_cases,
        unavailable_cases: row.unavailable_cases,
        pass_rate: row.pass_rate,
        error_code: row.error_code,
        results,
        created_by: row.created_by,
        created_at: format_iso_utc(row.created_at),
        started_at: format_iso_utc_opt(row.started_at),
        finished_at: format_iso_utc_opt(row.finished_at),
    }
}

pub(super) async fn run_dto_with_results(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    row: RunRow,
) -> Result<RoutingTestRunDto, ApiError> {
    let mut name_ids: Vec<Uuid> = Vec::new();
    for result in &row.results.0 {
        if let Some(agent_id) = result.picked_agent_id {
            name_ids.push(agent_id);
        }
        if let Some(agent_id) = result.runner_up_agent_id {
            name_ids.push(agent_id);
        }
    }
    let names = resolve_names(tx, principal, &name_ids).await?;
    let results: Vec<RoutingResultDto> = row
        .results
        .0
        .iter()
        .map(|result| stored_to_dto(result, &names))
        .collect();
    Ok(run_dto(row, results))
}
