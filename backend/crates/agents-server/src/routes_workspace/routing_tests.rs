//! Admin → AI policy → Routing tests (`docs/design/routing-tests.md`): try a message, saved
//! cases, and test runs. Every route needs the same permission as changing AI policy
//! (`can_change_ai_policy`). Evaluation itself lives in [`super::routing_eval`] and runs through
//! the chat path's shared half; this module is HTTP, storage rules (masking, duplicates, the
//! 200-case cap) and run bookkeeping.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use agents_auth::sessions::Principal;
use agents_core::ai_policy::RouterEngine;
use agents_db::TenantTx;
use agents_db::ai_policy::{AiPolicyStore, TenantAiPolicy};
use agents_kernel::{ApiError, ErrorCode, FieldError, format_iso_utc, format_iso_utc_opt};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::chat_guard::{compiled_policy, scan_input};
use super::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};
use super::decision::resolve_default_agent;
use super::routing_eval::{
    RoutingCaseRow, StoredRoutingResult, evaluate_message, is_blocked, load_context,
    routing_suite_sha256,
};
use super::routing_test_runner::{ROUTING_JOB_KIND, reconcile_stale_routing_runs};
use super::routing_tests_dto::{
    CreateRoutingTestsRequest, ExpectedDto, RoutingResultDto, RoutingTestCaseDto,
    RoutingTestCasesPage, RoutingTestRunDto, RoutingTestRunsPage, StartRoutingRunRequest,
    TryRoutingRequest, UpdateRoutingTestRequest,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::ai_policy::can_change_ai_policy;
use crate::routes_kb_mcp::visible_resource_ids;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

const MAX_CASES_PER_TENANT: i64 = 200;
const MAX_MESSAGE_CHARS: usize = 2_000;

/// In-flight try evaluations per tenant (this process): two, then 429.
static TRY_IN_FLIGHT: OnceLock<Mutex<HashMap<Uuid, usize>>> = OnceLock::new();

struct TrySlot(Uuid);

impl Drop for TrySlot {
    fn drop(&mut self) {
        if let Ok(mut slots) = try_slots().lock()
            && let Some(count) = slots.get_mut(&self.0)
        {
            *count = count.saturating_sub(1);
        }
    }
}

fn try_slots() -> &'static Mutex<HashMap<Uuid, usize>> {
    TRY_IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn acquire_try_slot(tenant: Uuid) -> Option<TrySlot> {
    let mut slots = try_slots().lock().ok()?;
    let count = slots.entry(tenant).or_insert(0);
    if *count >= 2 {
        return None;
    }
    *count += 1;
    Some(TrySlot(tenant))
}

fn invalid_field(field: &str, code: &'static str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

async fn require_permission(tx: &mut TenantTx<'_>, principal: &Principal) -> Result<(), ApiError> {
    if can_change_ai_policy(tx, principal.user_id).await? {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::PermissionDenied))
    }
}

fn validate_engine(state: &AppState, engine: Option<RouterEngine>) -> Result<(), ApiError> {
    if engine == Some(RouterEngine::DecisionModel) && state.decision_model.is_none() {
        return Err(invalid_field(
            "/engine",
            "invalid_value",
            "This deployment has no decision model configured.",
        ));
    }
    Ok(())
}

fn validate_message(raw: &str, field: &str) -> Result<String, ApiError> {
    if raw.contains('\0') {
        return Err(invalid_field(
            field,
            "invalid_format",
            "The message must not contain a NUL character.",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_field(field, "required", "Must not be empty."));
    }
    if trimmed.chars().count() > MAX_MESSAGE_CHARS {
        return Err(invalid_field(field, "too_long", "At most 2000 characters."));
    }
    Ok(trimmed.to_owned())
}

/// Masks messages with the tenant's L0 policy before storage: a blocked message is kept only as
/// its masked form, so the stored text never carries what L0 would have refused a model.
fn mask_messages(
    state: &AppState,
    tenant: agents_kernel::TenantId,
    policy: &TenantAiPolicy,
    messages: &[String],
) -> Result<Vec<String>, ApiError> {
    let compiled = compiled_policy(state, tenant, policy).map_err(|()| internal())?;
    Ok(messages
        .iter()
        .map(|message| scan_input(&compiled, message).masked.trim().to_owned())
        .collect())
}

async fn policy_and_default(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
) -> Result<(TenantAiPolicy, Uuid), ApiError> {
    let policy = AiPolicyStore::get(tx).await.map_err(|_| internal())?;
    let default_agent_id = resolve_default_agent(tx, principal, &policy).await?;
    Ok((policy, default_agent_id))
}

/// Resolves an expectation to its stored form: naming the default agent stores `default`.
async fn resolve_expected(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    expected: &ExpectedDto,
) -> Result<(String, Option<Uuid>), ApiError> {
    match expected.kind.as_str() {
        "default" => Ok(("default".to_owned(), None)),
        "agent" => {
            let Some(agent_id) = expected.agent_id else {
                return Err(invalid_field(
                    "/expected/agentId",
                    "required",
                    "Name the expected agent.",
                ));
            };
            let (_, default_agent_id) = policy_and_default(tx, principal).await?;
            if agent_id == default_agent_id {
                Ok(("default".to_owned(), None))
            } else {
                Ok(("agent".to_owned(), Some(agent_id)))
            }
        }
        _ => Err(invalid_field(
            "/expected/kind",
            "invalid_value",
            "Use \"agent\" or \"default\".",
        )),
    }
}

/// Agent names for agents the reader may use; anything else stays absent (rendered `null`).
async fn resolve_names(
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

fn stored_to_dto(result: &StoredRoutingResult, names: &HashMap<Uuid, String>) -> RoutingResultDto {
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
struct CaseRow {
    id: Uuid,
    message: String,
    expected_kind: String,
    expected_agent_id: Option<Uuid>,
    created_by: Option<Uuid>,
    updated_by: Option<Uuid>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const CASE_ROW_COLUMNS: &str = "id, message, expected_kind, expected_agent_id, created_by, \
    updated_by, created_at, updated_at";

async fn latest_finished_results(
    tx: &mut TenantTx<'_>,
) -> Result<Vec<StoredRoutingResult>, ApiError> {
    let row: Option<Jsonb<Vec<StoredRoutingResult>>> = sqlx::query_scalar(
        "SELECT results FROM routing_test_runs \
         WHERE status IN ('passed', 'failed', 'error', 'cancelled') \
         ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map(|results| results.0).unwrap_or_default())
}

async fn case_dtos(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    rows: Vec<CaseRow>,
) -> Result<Vec<RoutingTestCaseDto>, ApiError> {
    let latest = latest_finished_results(tx).await?;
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
            let latest_result = latest
                .iter()
                .find(|result| result.case_id == row.id)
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
struct RunRow {
    id: Uuid,
    status: String,
    engine: Option<String>,
    policy_version: i32,
    suite_sha256: Option<String>,
    total_cases: i32,
    completed_cases: i32,
    passed_cases: i32,
    unavailable_cases: i32,
    pass_rate: Option<f32>,
    results: Jsonb<Vec<StoredRoutingResult>>,
    error_code: Option<String>,
    created_by: Option<Uuid>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
}

const RUN_ROW_COLUMNS: &str = "id, status, engine, policy_version, suite_sha256, total_cases, \
    completed_cases, passed_cases, unavailable_cases, pass_rate, results, error_code, \
    created_by, created_at, started_at, finished_at";

fn run_dto(row: RunRow, results: Vec<RoutingResultDto>) -> RoutingTestRunDto {
    RoutingTestRunDto {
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

async fn run_dto_with_results(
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

fn db_code(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|db| db.code())
        .as_deref()
        .map(str::to_owned)
}

#[utoipa::path(
    post, path = "/v1/admin/routing/try", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = TryRoutingRequest,
    responses(
        (status = 200, description = "One routing evaluation without an expectation", body = RoutingResultDto),
        (status = 400, description = "Invalid message or an engine this deployment cannot run"),
        (status = 401),
        (status = 403),
        (status = 429, description = "Two try evaluations are already in flight for this tenant")
    )
)]
async fn try_routing(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<TryRoutingRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let message = validate_message(&body.message, "/message")?;
        validate_engine(&state, body.engine)?;
        let Some(_slot) = acquire_try_slot(principal.tenant_id.as_uuid()) else {
            return Err(ApiError::new(ErrorCode::RateLimited));
        };
        let context = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_permission(&mut tx, &principal).await?;
            let context = load_context(&mut tx, &principal).await?;
            tx.commit().await.map_err(|_| internal())?;
            context
        };
        let evaluation =
            evaluate_message(&state, &principal, &context, &message, body.engine).await?;
        let blocked = is_blocked(&evaluation);
        let picked = if evaluation.has_route_answer && !blocked {
            evaluation.routed.agent_id
        } else {
            None
        };
        let (runner_up, runner_up_confidence) = if evaluation.has_route_answer {
            match evaluation.runner_up {
                Some((agent_id, confidence)) => (Some(agent_id), Some(confidence)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        Ok(Json(RoutingResultDto {
            case_id: None,
            outcome: None,
            picked_agent_id: picked,
            picked_agent_name: picked.and_then(|id| context.names.get(&id).cloned()),
            confidence: if picked.is_some() {
                evaluation.routed.confidence
            } else {
                None
            },
            runner_up_agent_id: runner_up,
            runner_up_agent_name: runner_up.and_then(|id| context.names.get(&id).cloned()),
            runner_up_confidence,
            engine: evaluation.routed.engine.to_owned(),
            model: evaluation.routed.decision_model.clone(),
            latency_ms: evaluation.routed.latency_ms,
            shortlisted: None,
            blocked,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/routing/tests", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("limit" = Option<i64>, Query, description = "Page size"), ("cursor" = Option<Uuid>, Query, description = "Next page cursor")),
    responses(
        (status = 200, description = "Saved routing test cases with their latest finished result", body = RoutingTestCasesPage),
        (status = 401),
        (status = 403)
    )
)]
async fn list_routing_tests(
    State(state): State<AppState>,
    Query(query): Query<PageQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        reconcile_stale_routing_runs(&mut tx)
            .await
            .map_err(|_| internal())?;
        let limit = page_limit(query.limit);
        let rows: Vec<CaseRow> = sqlx::query_as(&format!(
            "SELECT {CASE_ROW_COLUMNS} FROM routing_test_cases \
             WHERE ($1::uuid IS NULL OR (created_at, id) > ( \
               SELECT created_at, id FROM routing_test_cases WHERE id = $1)) \
             ORDER BY created_at ASC, id ASC LIMIT $2"
        ))
        .bind(query.cursor)
        .bind(limit)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let cursor = next_cursor(&rows, |row| row.id, limit);
        let data = case_dtos(&mut tx, &principal, rows).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(RoutingTestCasesPage {
            data,
            next_cursor: cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/routing/tests", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateRoutingTestsRequest,
    responses(
        (status = 201, description = "Created routing test cases", body = RoutingTestCasesPage),
        (status = 400, description = "Invalid message, duplicate, or the 200-case cap is reached"),
        (status = 401),
        (status = 403)
    )
)]
async fn create_routing_tests(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateRoutingTestsRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.messages.is_empty() || body.messages.len() > 50 {
            return Err(invalid_field(
                "/messages",
                "out_of_range",
                "Send between 1 and 50 messages.",
            ));
        }
        let mut trimmed: Vec<String> = Vec::with_capacity(body.messages.len());
        for (index, raw) in body.messages.iter().enumerate() {
            trimmed.push(validate_message(raw, &format!("/messages/{index}"))?);
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        let (policy, _default) = policy_and_default(&mut tx, &principal).await?;
        let (kind, agent_id) = resolve_expected(&mut tx, &principal, &body.expected).await?;
        let masked = mask_messages(&state, principal.tenant_id, &policy, &trimmed)?;

        // Serialize creators per tenant so the 200-case cap and duplicate check cannot race.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(format!("routing_test_cases:{}", principal.tenant_id.as_uuid()))
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        let existing_count: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM routing_test_cases")
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
        if existing_count + i64::try_from(masked.len()).unwrap_or(0) > MAX_CASES_PER_TENANT {
            return Err(invalid_field(
                "/messages",
                "too_many",
                "At most 200 routing tests per workspace.",
            ));
        }
        let existing: Vec<String> =
            sqlx::query_scalar("SELECT lower(btrim(message)) FROM routing_test_cases")
                .fetch_all(tx.conn())
                .await
                .map_err(|_| internal())?;
        let mut seen: HashSet<String> = existing.into_iter().collect();
        for (index, message) in masked.iter().enumerate() {
            let key = message.trim().to_lowercase();
            if !seen.insert(key) {
                return Err(invalid_field(
                    &format!("/messages/{index}"),
                    "duplicate",
                    "This message is already a routing test.",
                ));
            }
        }

        let mut rows: Vec<CaseRow> = Vec::with_capacity(masked.len());
        for message in &masked {
            let row: CaseRow = sqlx::query_as(&format!(
                "INSERT INTO routing_test_cases \
                   (id, tenant_id, message, expected_kind, expected_agent_id, created_by, updated_by) \
                 VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING {CASE_ROW_COLUMNS}"
            ))
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(message)
            .bind(&kind)
            .bind(agent_id)
            .bind(principal.user_id.as_uuid())
            .fetch_one(tx.conn())
            .await
            .map_err(|error| match db_code(&error).as_deref() {
                Some("23503") => invalid_field(
                    "/expected/agentId",
                    "invalid_value",
                    "Choose an agent in this workspace.",
                ),
                Some("23505") => invalid_field(
                    "/messages",
                    "duplicate",
                    "This message is already a routing test.",
                ),
                _ => internal(),
            })?;
            rows.push(row);
        }
        let data = case_dtos(&mut tx, &principal, rows).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(RoutingTestCasesPage {
            data,
            next_cursor: None,
        }))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/admin/routing/tests/{id}", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing test case UUID v7")),
    request_body = UpdateRoutingTestRequest,
    responses(
        (status = 200, description = "Routing test case updated", body = RoutingTestCaseDto),
        (status = 400, description = "Invalid message or duplicate"),
        (status = 401),
        (status = 403),
        (status = 404, description = "Case not found for this caller")
    )
)]
async fn update_routing_test(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateRoutingTestRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let trimmed = match &body.message {
            Some(raw) => Some(validate_message(raw, "/message")?),
            None => None,
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        let current: CaseRow = sqlx::query_as(&format!(
            "SELECT {CASE_ROW_COLUMNS} FROM routing_test_cases WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let (policy, _default) = policy_and_default(&mut tx, &principal).await?;
        let message = match &trimmed {
            Some(text) => mask_messages(
                &state,
                principal.tenant_id,
                &policy,
                std::slice::from_ref(text),
            )?
            .into_iter()
            .next()
            .unwrap_or_else(|| text.clone()),
            None => current.message.clone(),
        };
        if trimmed.is_some() {
            let duplicate: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM routing_test_cases \
                 WHERE lower(btrim(message)) = lower(btrim($1)) AND id <> $2)",
            )
            .bind(&message)
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            if duplicate {
                return Err(invalid_field(
                    "/message",
                    "duplicate",
                    "This message is already a routing test.",
                ));
            }
        }
        let (kind, agent_id) = match &body.expected {
            Some(expected) => resolve_expected(&mut tx, &principal, expected).await?,
            None => (current.expected_kind.clone(), current.expected_agent_id),
        };
        let row: CaseRow = sqlx::query_as(&format!(
            "UPDATE routing_test_cases \
             SET message = $3, expected_kind = $4, expected_agent_id = $5, \
                 updated_by = $6, updated_at = now() \
             WHERE id = $1 AND tenant_id = $2 RETURNING {CASE_ROW_COLUMNS}"
        ))
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(&message)
        .bind(&kind)
        .bind(agent_id)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|error| match db_code(&error).as_deref() {
            Some("23503") => invalid_field(
                "/expected/agentId",
                "invalid_value",
                "Choose an agent in this workspace.",
            ),
            Some("23505") => invalid_field(
                "/message",
                "duplicate",
                "This message is already a routing test.",
            ),
            _ => internal(),
        })?;
        let data = case_dtos(&mut tx, &principal, vec![row]).await?;
        tx.commit().await.map_err(|_| internal())?;
        let dto = data
            .into_iter()
            .next()
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/admin/routing/tests/{id}", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing test case UUID v7")),
    responses(
        (status = 204, description = "Routing test case deleted"),
        (status = 401),
        (status = 403),
        (status = 404, description = "Case not found for this caller")
    )
)]
async fn delete_routing_test(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        // Deleting a case removes the only copy of its text, tenant-scoped by RLS and id.
        let deleted = sqlx::query("DELETE FROM routing_test_cases WHERE id = $1")
            .bind(id)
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
    post, path = "/v1/admin/routing/runs", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = StartRoutingRunRequest,
    responses(
        (status = 202, description = "Routing test run queued", body = RoutingTestRunDto),
        (status = 400, description = "No cases, or an engine this deployment cannot run"),
        (status = 401),
        (status = 403),
        (status = 409, description = "A routing test run is already active for this tenant")
    )
)]
async fn start_routing_run(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let requested: Option<RouterEngine> = if body.is_empty() {
            None
        } else {
            serde_json::from_slice::<StartRoutingRunRequest>(&body)
                .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?
                .engine
        };
        validate_engine(&state, requested)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        reconcile_stale_routing_runs(&mut tx).await.map_err(|_| internal())?;
        let cases: Vec<RoutingCaseRow> = sqlx::query_as(
            "SELECT id, message, expected_kind, expected_agent_id FROM routing_test_cases \
             ORDER BY created_at ASC, id ASC",
        )
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        if cases.is_empty() {
            return Err(ApiError::new(ErrorCode::InvalidRequest)
                .message("Add at least one routing test before running them."));
        }
        let (policy, _default) = policy_and_default(&mut tx, &principal).await?;
        let hash = routing_suite_sha256(&cases);
        let total = i32::try_from(cases.len()).unwrap_or(0);
        let run_id = Uuid::now_v7();
        let row: RunRow = sqlx::query_as(&format!(
            "INSERT INTO routing_test_runs \
               (id, tenant_id, status, engine, policy_version, suite_sha256, total_cases, created_by) \
             VALUES ($1, $2, 'queued', $3, $4, $5, $6, $7) RETURNING {RUN_ROW_COLUMNS}"
        ))
        .bind(run_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(requested.map(|engine| engine.label()))
        .bind(policy.version)
        .bind(hash)
        .bind(total)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|error| {
            if db_code(&error).as_deref() == Some("23505") {
                ApiError::new(ErrorCode::RoutingRunActive)
            } else {
                internal()
            }
        })?;
        // Run row and job commit together, like agent eval runs.
        let job_id = agents_worker::queue::enqueue_job_in_tx(
            &mut tx,
            principal.tenant_id,
            principal.user_id,
            ROUTING_JOB_KIND,
            json!({"runId": run_id}),
        )
        .await
        .map_err(|_| internal())?;
        sqlx::query("UPDATE routing_test_runs SET job_id = $1 WHERE id = $2")
            .bind(job_id)
            .bind(run_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::ACCEPTED, Json(run_dto(row, Vec::new()))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/routing/runs", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "The latest 20 routing test runs, without results", body = RoutingTestRunsPage),
        (status = 401),
        (status = 403)
    )
)]
async fn list_routing_runs(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        reconcile_stale_routing_runs(&mut tx)
            .await
            .map_err(|_| internal())?;
        let rows: Vec<RunRow> = sqlx::query_as(&format!(
            "SELECT {RUN_ROW_COLUMNS} FROM routing_test_runs \
             ORDER BY created_at DESC, id DESC LIMIT 20"
        ))
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(RoutingTestRunsPage {
            data: rows
                .into_iter()
                .map(|row| run_dto(row, Vec::new()))
                .collect(),
            next_cursor: None,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/routing/runs/{id}", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing test run UUID v7")),
    responses(
        (status = 200, description = "Routing test run with results", body = RoutingTestRunDto),
        (status = 401),
        (status = 403),
        (status = 404, description = "Run not found for this caller")
    )
)]
async fn get_routing_run(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        reconcile_stale_routing_runs(&mut tx)
            .await
            .map_err(|_| internal())?;
        let row: RunRow = sqlx::query_as(&format!(
            "SELECT {RUN_ROW_COLUMNS} FROM routing_test_runs WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let dto = run_dto_with_results(&mut tx, &principal, row).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/routing/runs/{id}/cancel", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing test run UUID v7")),
    responses(
        (status = 200, description = "Routing test run cancelled", body = RoutingTestRunDto),
        (status = 401),
        (status = 403),
        (status = 404, description = "Run not found for this caller"),
        (status = 409, description = "The run has already finished")
    )
)]
async fn cancel_routing_run(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        let row: Option<RunRow> = sqlx::query_as(&format!(
            "UPDATE routing_test_runs \
             SET status = 'cancelled', finished_at = now(), updated_at = now() \
             WHERE id = $1 AND status IN ('queued', 'running') RETURNING {RUN_ROW_COLUMNS}"
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some(row) = row {
            let dto = run_dto_with_results(&mut tx, &principal, row).await?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(dto).into_response());
        }
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM routing_test_runs WHERE id = $1)")
                .bind(id)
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
        .routes(routes!(try_routing))
        .routes(routes!(list_routing_tests, create_routing_tests))
        .routes(routes!(update_routing_test, delete_routing_test))
        .routes(routes!(start_routing_run, list_routing_runs))
        .routes(routes!(get_routing_run))
        .routes(routes!(cancel_routing_run))
}
