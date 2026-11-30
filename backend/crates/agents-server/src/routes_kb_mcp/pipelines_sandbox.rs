//! Pipeline definitions and persisted runs, plus deck and layout validation.

use agents_db::rbac::AccessLevel;
use agents_kernel::{ErrorCode, format_iso_utc};
use agents_pipeline::{MAX_PIPELINE_STEPS, PipelineEngine};
use agents_sandbox::{evaluate_layout_guard, validate_deck};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreatePipelineRequest, DeckFieldError, PipelineDto, PipelineRunDto, PipelineStepDto,
    PipelinesPage, RunPipelineRequest, ValidateDeckRequest, ValidateDeckResponse,
};
use super::pipeline_execution::{definitions, execute_real, run_status, step_states};
use super::{grant_creator, invalid, not_found, valid_name, visible_resource_ids, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

const PIPELINE_COLUMNS: &str =
    "id, owner_user_id, name, description, steps_json, version, created_at, updated_at";

#[derive(sqlx::FromRow)]
struct PipelineRow {
    id: Uuid,
    owner_user_id: Uuid,
    name: String,
    description: String,
    steps_json: Jsonb<Vec<PipelineStepDto>>,
    version: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

fn pipeline_dto(row: PipelineRow, viewer_id: Uuid) -> PipelineDto {
    PipelineDto {
        id: row.id,
        name: row.name,
        description: row.description,
        steps: row.steps_json.0,
        version: row.version,
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
        owned_by_me: row.owner_user_id == viewer_id,
    }
}

#[utoipa::path(
    get, path = "/v1/pipelines", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = PipelinesPage))
)]
async fn list_pipelines(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let ids =
            visible_resource_ids(&mut tx, principal.user_id, "pipelines", "pipeline", &[]).await?;
        let limit = page_limit(query.limit);
        let rows: Vec<PipelineRow> = sqlx::query_as(&format!(
            "SELECT {PIPELINE_COLUMNS} FROM pipelines WHERE id = ANY($1) AND deleted_at IS NULL
                AND ($2::uuid IS NULL OR id < $2) ORDER BY id DESC LIMIT $3",
        ))
        .bind(ids)
        .bind(query.cursor)
        .bind(limit)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.id, limit);
        let viewer = principal.user_id.as_uuid();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PipelinesPage {
            data: rows
                .into_iter()
                .map(|row| pipeline_dto(row, viewer))
                .collect(),
            next_cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/pipelines", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreatePipelineRequest,
    responses((status = 201, body = PipelineDto), (status = 400))
)]
async fn create_pipeline(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(mut body): Json<CreatePipelineRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if !valid_name(&body.name)
            || !(1..=MAX_PIPELINE_STEPS).contains(&body.steps.len())
            || body
                .steps
                .iter()
                .any(|step| !valid_name(&step.name) || !valid_name(&step.tool_name))
        {
            return Err(invalid());
        }
        let defs = definitions(&body.steps);
        PipelineEngine::validate_definitions(&defs).map_err(|_| invalid())?;
        for (step, def) in body.steps.iter_mut().zip(defs) {
            step.index = Some(def.index);
            step.requires_approval = Some(def.requires_approval);
            step.schema_sha256 = Some(def.schema_sha256);
            step.args_hash = Some(def.args_hash);
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let id = Uuid::now_v7();
        let row: PipelineRow = sqlx::query_as(&format!(
            "INSERT INTO pipelines (id, tenant_id, owner_user_id, name, description, steps_json)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING {PIPELINE_COLUMNS}",
        ))
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.name.trim())
        .bind(body.description.unwrap_or_default())
        .bind(Jsonb(body.steps))
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        grant_creator(&mut tx, principal.user_id, "pipeline", id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((
            StatusCode::CREATED,
            Json(pipeline_dto(row, principal.user_id.as_uuid())),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/pipelines/{id}", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404))
)]
async fn delete_pipeline(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(principal.user_id, "pipelines", "pipeline", id, "delete", AccessLevel::Admin);
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let deleted = sqlx::query(
            "UPDATE pipelines SET deleted_at = now(), updated_at = now() WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id).execute(tx.conn()).await.map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(not_found());
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/pipelines/{id}/run", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = RunPipelineRequest,
    responses((status = 200, body = PipelineRunDto), (status = 400), (status = 404))
)]
async fn run_pipeline(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<RunPipelineRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (steps, version): (Jsonb<Vec<PipelineStepDto>>, i32) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let req = resource_request(principal.user_id, "pipelines", "pipeline", id, "run", AccessLevel::Edit);
            authorize(&mut tx, &req, ErrorCode::NotFound).await?;
            let row = sqlx::query_as(
                "SELECT steps_json, version FROM pipelines WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(not_found)?;
            tx.commit().await.map_err(|_| internal())?;
            row
        };
        let defs = definitions(&steps.0);
        let approved = body.approved_step_indices.unwrap_or_default();
        if approved.iter().any(|&index| index >= defs.len()) {
            return Err(invalid());
        }
        PipelineEngine::validate_definitions(&defs).map_err(|_| internal())?;
        let run = execute_real(
            &state,
            &principal,
            id,
            version,
            &defs,
            &approved,
            body.input.as_deref(),
            AccessLevel::Edit,
        )
        .await?;
        let run_id = run.run_id.as_uuid();
        let status = run_status(run.status);
        let step_states = step_states(run);
        let mut tx = tenant_tx(&state, &principal).await?;
        let (created_at, updated_at): (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
            "INSERT INTO pipeline_runs (id, tenant_id, pipeline_id, actor_user_id, status, step_states_json)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING created_at, updated_at",
        )
        .bind(run_id).bind(principal.tenant_id.as_uuid()).bind(id).bind(principal.user_id.as_uuid())
        .bind(status).bind(Jsonb(&step_states)).fetch_one(tx.conn()).await.map_err(write_error)?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PipelineRunDto { id: run_id, pipeline_id: id, status: status.to_owned(), step_states,
            created_at: format_iso_utc(created_at), updated_at: format_iso_utc(updated_at) }).into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/sandbox/validate-deck", tag = "sandbox",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = ValidateDeckRequest,
    responses((status = 200, body = ValidateDeckResponse), (status = 401))
)]
async fn validate_deck_route(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<ValidateDeckRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tx = tenant_tx(&state, &principal).await?;
        tx.commit().await.map_err(|_| internal())?;
        let deck_error = validate_deck(&body.deck).err().map(|errors| {
            errors
                .into_iter()
                .map(|err| DeckFieldError {
                    field: err.field,
                    code: err.code.to_owned(),
                    message: err.message,
                })
                .collect()
        });
        let effective_report = match (body.layout_report, body.audit_in_browser) {
            (Some(report), _) => Some(report),
            (None, Some(true)) if deck_error.is_none() => {
                state.sandbox.audit_deck_in_browser(&body.deck).await.ok()
            }
            _ => None,
        };
        let (layout_ok, layout_status, layout_violations) = match effective_report.as_ref() {
            Some(report) => match evaluate_layout_guard(report) {
                Ok(()) => (true, "passed".to_owned(), Vec::new()),
                Err(violations) => (false, "failed".to_owned(), violations),
            },
            None => (false, "not_run".to_owned(), Vec::new()),
        };
        Ok(Json(ValidateDeckResponse {
            valid: deck_error.is_none(),
            deck_error,
            layout_ok,
            layout_status,
            layout_violations,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/sandbox/status", tag = "sandbox",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = agents_sandbox::SandboxRuntimeStatus), (status = 401))
)]
async fn sandbox_status_route(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let _principal = authenticate(&state, &method, &uri, &headers).await?;
        let status = state.sandbox.probe_status().await;
        Ok(Json(status).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/sandbox/sessions/{session_id}/pause", tag = "sandbox",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("session_id" = String, Path, description = "Caller-scoped sandbox session identifier")),
    responses((status = 204, description = "Session microVM paused to snapshot"), (status = 400), (status = 401))
)]
async fn pause_sandbox_session_route(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let scope = agents_sandbox::SandboxSessionScope::new(
            principal.tenant_id,
            principal.user_id,
            &session_id,
        )
        .ok_or_else(invalid)?;
        let _ = state.sandbox.pause_session(&scope).await;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/sandbox/sessions/{session_id}", tag = "sandbox",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("session_id" = String, Path, description = "Caller-scoped sandbox session identifier")),
    responses((status = 204, description = "Session microVM destroyed"), (status = 400), (status = 401))
)]
async fn delete_sandbox_session_route(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let scope = agents_sandbox::SandboxSessionScope::new(
            principal.tenant_id,
            principal.user_id,
            &session_id,
        )
        .ok_or_else(invalid)?;
        let _ = state.sandbox.destroy_session(&scope).await;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_pipelines, create_pipeline))
        .routes(routes!(delete_pipeline))
        .routes(routes!(run_pipeline))
        .routes(routes!(validate_deck_route))
        .routes(routes!(sandbox_status_route))
        .routes(routes!(pause_sandbox_session_route))
        .routes(routes!(delete_sandbox_session_route))
}
