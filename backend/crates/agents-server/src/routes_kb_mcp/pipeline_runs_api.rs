//! HTTP surface for durable pipeline runs: start, list, read, resume, and cancel.

use std::collections::HashMap;

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    PipelineRunDto, PipelineRunsPage, PipelineStepStateDto, ResumePipelineRunRequest,
    RunPipelineRequest,
};
use super::not_found;
use super::pipeline_runs::{StartRun, advance, cancel, start};
use super::pipeline_store::{self, clamp_limit};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::routes_workspace::citation_access::settle_citations_in_json;
use crate::routes_workspace::common::{ApiResult, PageQuery, internal};

/// A step keeps the passages its search found. They are shown only to a runner who may still read
/// their documents.
async fn settle_runs(
    tx: &mut TenantTx<'_>,
    user: UserId,
    runs: &mut [PipelineRunDto],
) -> Result<(), ApiError> {
    let mut outputs: Vec<&mut Value> = runs
        .iter_mut()
        .flat_map(|run| &mut run.step_states)
        .filter_map(|step| step.output.as_mut())
        .collect();
    settle_citations_in_json(tx, user, &mut outputs).await
}

/// The same for the run a start, a resume or a cancel answers with.
pub(super) async fn settled_run(
    state: &AppState,
    principal: &Principal,
    mut run: PipelineRunDto,
) -> Result<PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    settle_runs(&mut tx, principal.user_id, std::slice::from_mut(&mut run)).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(run)
}

#[utoipa::path(
    post, path = "/v1/pipelines/{id}/runs", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = RunPipelineRequest,
    responses((status = 200, body = PipelineRunDto), (status = 400), (status = 404))
)]
async fn start_pipeline_run(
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
    get, path = "/v1/pipelines/{id}/runs", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = PipelineRunsPage), (status = 404))
)]
async fn list_pipeline_runs(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "pipelines",
            "pipeline",
            id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        // One bounded statement pair recovers any run whose worker died, so a list never shows a
        // permanently wedged `running` step. The partial lease index keeps this cheap.
        pipeline_store::recover_expired_leases(&mut tx, None).await?;
        let limit = clamp_limit(query.limit);
        let (rows, next_cursor) =
            pipeline_store::page_runs(&mut tx, id, query.cursor, limit).await?;
        let run_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
        // ONE query for the whole page: never a per-run lookup.
        let steps = pipeline_store::load_steps_for_runs(&mut tx, &run_ids).await?;
        let mut by_run: HashMap<Uuid, Vec<PipelineStepStateDto>> = HashMap::new();
        for row in &steps {
            by_run
                .entry(row.run_id)
                .or_default()
                .push(super::pipeline_store::step_state(row));
        }
        let viewer = principal.user_id.as_uuid();
        let mut data: Vec<PipelineRunDto> = rows
            .into_iter()
            .map(|row| {
                let redact = row.actor_user_id != viewer;
                let states = by_run.remove(&row.id).unwrap_or_default();
                pipeline_store::run_dto_for_viewer(row, states, redact)
            })
            .collect();
        settle_runs(&mut tx, principal.user_id, &mut data).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PipelineRunsPage { data, next_cursor }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/pipeline-runs/{id}", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PipelineRunDto), (status = 404))
)]
async fn get_pipeline_run(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let mut run = pipeline_store::load_run(&mut tx, id)
            .await?
            .ok_or_else(not_found)?;
        let req = resource_request(
            principal.user_id,
            "pipelines",
            "pipeline",
            run.pipeline_id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        // Recovery is scoped to this run, so a wedged step is reported as `outcome_unknown` (or
        // safely reclaimed) instead of looking alive forever.
        let recovered = pipeline_store::recover_expired_leases(&mut tx, Some(id)).await?;
        if !recovered.is_empty()
            && let Some(reloaded) = pipeline_store::load_run(&mut tx, id).await?
        {
            run = reloaded;
        }
        let steps = pipeline_store::load_steps(&mut tx, id).await?;
        let states = pipeline_store::step_states(&steps);
        let redact = run.actor_user_id != principal.user_id.as_uuid();
        let mut body = pipeline_store::run_dto_for_viewer(run, states, redact);
        settle_runs(&mut tx, principal.user_id, std::slice::from_mut(&mut body)).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(body).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/pipeline-runs/{id}/resume", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = ResumePipelineRunRequest,
    responses(
        (status = 200, body = PipelineRunDto),
        (status = 403), (status = 404), (status = 409)
    )
)]
async fn resume_pipeline_run(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<ResumePipelineRunRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let approved = body.approved_step_indices.unwrap_or_default();
        if approved
            .iter()
            .any(|&index| index >= agents_pipeline::MAX_PIPELINE_STEPS)
        {
            return Err(agents_kernel::ApiError::new(ErrorCode::InvalidRequest));
        }
        // Only the runner may resume: a resume inherits the runner's approvals and MCP credentials,
        // so letting a same-tenant colleague continue the run would act as that person.
        {
            let mut tx = tenant_tx(&state, &principal).await?;
            let run = pipeline_store::load_run(&mut tx, id)
                .await?
                .ok_or_else(not_found)?;
            let req = resource_request(
                principal.user_id,
                "pipelines",
                "pipeline",
                run.pipeline_id,
                "view",
                AccessLevel::View,
            );
            authorize(&mut tx, &req, ErrorCode::NotFound).await?;
            if run.actor_user_id != principal.user_id.as_uuid() {
                return Err(ApiError::new(ErrorCode::PermissionDenied));
            }
            tx.commit().await.map_err(|_| internal())?;
        }
        let run = advance(&state, &principal, id, &approved, None).await?;
        Ok(Json(settled_run(&state, &principal, run).await?).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/pipeline-runs/{id}/cancel", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PipelineRunDto), (status = 403), (status = 404), (status = 409))
)]
async fn cancel_pipeline_run(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let run = cancel(&state, &principal, id).await?;
        Ok(Json(settled_run(&state, &principal, run).await?).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(start_pipeline_run, list_pipeline_runs))
        .routes(routes!(get_pipeline_run))
        .routes(routes!(resume_pipeline_run))
        .routes(routes!(cancel_pipeline_run))
}
