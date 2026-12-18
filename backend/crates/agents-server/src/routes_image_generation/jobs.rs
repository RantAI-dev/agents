//! `GET /v1/image-generations/{id}` and `POST /v1/image-generations/{id}/cancel`.

use agents_kernel::{ApiError, ErrorCode};
use agents_worker::image_generation::cancel_job_in_tx;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{ImageGenerationDto, ImageJobErrorDto};
use super::store::load_job_snapshot;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_image_generation))
        .routes(routes!(cancel_image_generation))
}

#[utoipa::path(
    get,
    path = "/v1/image-generations/{id}",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Image generation job UUID v7")),
    responses(
        (status = 200, description = "Job status, asset and settlement summary", body = ImageGenerationDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Job not found for this caller")
    )
)]
async fn get_image_generation(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let Some(job) = load_job_snapshot(&mut tx, id, Some(principal.user_id.as_uuid())).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(job.into_dto()).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/image-generations/{id}/cancel",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Image generation job UUID v7")),
    responses(
        (status = 200, description = "Current job state. Repeating cancel returns the terminal state unchanged", body = ImageGenerationDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Job not found for this caller")
    )
)]
async fn cancel_image_generation(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let Some(snapshot) = cancel_job_in_tx(&mut tx, principal.user_id, id)
            .await
            .map_err(|_| internal())?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        tx.commit().await.map_err(|_| internal())?;
        let active = matches!(snapshot.status.as_str(), "queued" | "running");
        let dto = ImageGenerationDto {
            id: snapshot.id,
            status: snapshot.status,
            retry_after_ms: active.then_some(1_000),
            asset_id: snapshot.asset_id,
            reserved_credits: snapshot.reserved_credits,
            charged_credits: snapshot.charged_credits,
            error: snapshot.error_code.map(|code| ImageJobErrorDto {
                code,
                message: snapshot
                    .error_message
                    .unwrap_or_else(|| "The image could not be generated.".to_owned()),
            }),
        };
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
