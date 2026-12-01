//! HTTP surface for durable pipeline runs: start, list, read, resume, and cancel.

use agents_db::rbac::AccessLevel;
use agents_kernel::ErrorCode;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{PipelineRunDto, PipelineRunsPage, ResumePipelineRunRequest, RunPipelineRequest};
use super::not_found;
use super::pipeline_runs::{StartRun, advance, cancel, start};
use super::pipeline_store::{self, clamp_limit};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal};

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
                input: body.input.as_deref(),
                approved_step_indices: &approved,
                idempotency_key: body.idempotency_key.as_deref(),
                kb_scope_ids: body.kb_scope_ids.as_deref(),
                caller_kb_scope: None,
            },
        )
        .await?;
        Ok(Json(run).into_response())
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
        let limit = clamp_limit(query.limit);
        let (rows, next_cursor) =
            pipeline_store::page_runs(&mut tx, id, query.cursor, limit).await?;
        let data = rows.into_iter().map(pipeline_store::run_dto).collect();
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
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(pipeline_store::run_dto(run)).into_response())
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
        (status = 404), (status = 409)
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
        let run = advance(&state, &principal, id, &approved, None).await?;
        Ok(Json(run).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/pipeline-runs/{id}/cancel", tag = "pipelines",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PipelineRunDto), (status = 404), (status = 409))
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
        Ok(Json(run).into_response())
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
