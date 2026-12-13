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
    PipelinesPage, RunPipelineRequest, UpdatePipelineRequest, ValidateDeckRequest,
    ValidateDeckResponse,
};
use super::pipeline_execution::{definitions, is_mcp_step};
use super::pipeline_mapping;
use super::pipeline_runs::{StartRun, start};
use super::pipeline_runs_api::settled_run;
use super::{grant_creator, invalid, not_found, valid_name, visible_resource_ids, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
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

/// Rejects a step whose `inputMapping` could never produce usable arguments.
///
/// Validating at authoring time is what keeps a broken template from turning into `null` tool
/// arguments at run time: an unknown root, an unclosed placeholder, or a forward reference to a
/// step that has not run is a `400`, not a silent no-op. An MCP step additionally needs an object
/// mapping, because its arguments are a JSON object validated against the tool's input schema.
fn mappings_valid(steps: &[PipelineStepDto]) -> bool {
    steps.iter().enumerate().all(|(index, step)| {
        let Some(mapping) = step.input_mapping.as_ref() else {
            return true;
        };
        pipeline_mapping::validate(mapping, index) && (!is_mcp_step(step) || mapping.is_object())
    })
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
            || !mappings_valid(&body.steps)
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
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Tools).await?;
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
        // Freeze v1 so a run started now stays executable after the first edit bumps to v2.
        sqlx::query(
            "INSERT INTO pipeline_versions \
               (tenant_id, pipeline_id, version, steps_json, created_by) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, pipeline_id, version) DO NOTHING",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(row.version)
        .bind(&row.steps_json)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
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
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Tools).await?;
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
    patch, path = "/v1/pipelines/{id}", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdatePipelineRequest,
    responses((status = 200, body = PipelineDto), (status = 400), (status = 404))
)]
async fn update_pipeline(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdatePipelineRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Tools).await?;
        let req = resource_request(
            principal.user_id,
            "pipelines",
            "pipeline",
            id,
            "update",
            AccessLevel::Edit,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let current: Option<PipelineRow> = sqlx::query_as(&format!(
            "SELECT {PIPELINE_COLUMNS} FROM pipelines \
             WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(current) = current else {
            return Err(not_found());
        };
        let name = body.name.unwrap_or(current.name);
        if !valid_name(&name) {
            return Err(invalid());
        }
        let description = body.description.unwrap_or(current.description);
        let steps = match body.steps {
            Some(mut steps) => {
                if !(1..=MAX_PIPELINE_STEPS).contains(&steps.len())
                    || steps
                        .iter()
                        .any(|step| !valid_name(&step.name) || !valid_name(&step.tool_name))
                    || !mappings_valid(&steps)
                {
                    return Err(invalid());
                }
                let defs = definitions(&steps);
                PipelineEngine::validate_definitions(&defs).map_err(|_| invalid())?;
                for (step, def) in steps.iter_mut().zip(defs) {
                    step.index = Some(def.index);
                    step.requires_approval = Some(def.requires_approval);
                    step.schema_sha256 = Some(def.schema_sha256);
                    step.args_hash = Some(def.args_hash);
                }
                steps
            }
            None => current.steps_json.0.clone(),
        };
        // The version only ever moves forward, so an in-flight run keeps resolving its own
        // snapshot out of `pipeline_versions` instead of silently picking up these edits.
        let version = current.version.saturating_add(1);
        let row: PipelineRow = sqlx::query_as(&format!(
            "UPDATE pipelines \
             SET name = $2, description = $3, steps_json = $4, version = $5, updated_at = now() \
             WHERE id = $1 AND deleted_at IS NULL RETURNING {PIPELINE_COLUMNS}",
        ))
        .bind(id)
        .bind(name.trim())
        .bind(description)
        .bind(Jsonb(steps))
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(write_error)?
        .ok_or_else(not_found)?;
        sqlx::query(
            "INSERT INTO pipeline_versions \
               (tenant_id, pipeline_id, version, steps_json, created_by) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, pipeline_id, version) DO NOTHING",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(row.version)
        .bind(&row.steps_json)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(pipeline_dto(row, principal.user_id.as_uuid())).into_response())
    }
    .await;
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
        let approved = body.approved_step_indices.unwrap_or_default();
        // Same durable engine as `POST /v1/pipelines/{id}/runs`, kept for existing clients.
        let run = start(
            &state,
            &principal,
            StartRun {
                pipeline_id: id,
                input: body.input.as_ref(),
                approved_step_indices: &approved,
                idempotency_key: body.idempotency_key.as_deref(),
                kb_scope_ids: body.kb_scope_ids.as_deref(),
                caller_kb_scope: None,
            },
        )
        .await?;
        Ok(Json(settled_run(&state, &principal, run).await?).into_response())
    }
    .await;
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
        .routes(routes!(update_pipeline))
        .routes(routes!(run_pipeline))
        .routes(routes!(validate_deck_route))
        .routes(routes!(sandbox_status_route))
        .routes(routes!(pause_sandbox_session_route))
        .routes(routes!(delete_sandbox_session_route))
}
