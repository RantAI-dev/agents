//! `GET /v1/image-generations/{id}` and `POST /v1/image-generations/{id}/cancel`.

use agents_kernel::{ApiError, ErrorCode};
use agents_worker::image_generation::cancel_job_in_tx;
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, Uri, header};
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
        .routes(routes!(get_image_generation_output))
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
    get,
    path = "/v1/image-generations/{id}/output",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Image generation job UUID v7")),
    responses(
        (status = 200, description = "Generated asset bytes for the job owner"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Job or output not found for this caller")
    )
)]
async fn get_image_generation_output(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let asset_id: Option<Uuid> = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let row: Option<Option<Uuid>> = sqlx::query_scalar(
                "SELECT j.output_asset_id \
                 FROM image_generation_jobs j \
                 JOIN chat_sessions s \
                   ON s.tenant_id = j.tenant_id AND s.id = j.chat_id \
                 WHERE j.tenant_id = $1 AND j.id = $2 AND j.actor_user_id = $3 \
                   AND s.user_id = $3 AND s.deleted_at IS NULL",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(principal.user_id.as_uuid())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            row.flatten()
        };
        let Some(asset_id) = asset_id else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let (mime_type, bytes) = crate::routes_assets::access::read_authorized_rendition(
            &state,
            &principal,
            asset_id,
            "canonical",
        )
        .await?;
        // Served from the API origin: anything but a known raster type is downloaded, never rendered.
        let content_type = match mime_type.as_str() {
            "image/png" => HeaderValue::from_static("image/png"),
            "image/jpeg" => HeaderValue::from_static("image/jpeg"),
            "image/webp" => HeaderValue::from_static("image/webp"),
            _ => HeaderValue::from_static("application/octet-stream"),
        };
        let mut response = Response::new(Body::from(bytes));
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
        response.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
        Ok(response)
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
        let phase = ImageGenerationDto::phase(&snapshot.status, &snapshot.provider_state);
        let asset_thumbnail_url = ImageGenerationDto::asset_thumbnail_url(snapshot.asset_id);
        let dto = ImageGenerationDto {
            id: snapshot.id,
            proposal_id: snapshot.proposal_id,
            status: snapshot.status,
            phase,
            retry_after_ms: active.then_some(1_000),
            asset_id: snapshot.asset_id,
            asset_thumbnail_url,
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
