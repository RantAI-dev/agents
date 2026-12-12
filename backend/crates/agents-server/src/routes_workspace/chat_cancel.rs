//! Stopping a chat run.

use agents_kernel::{ApiError, ErrorCode, RunId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::common::{ApiResult, CancelRunResponse};
use super::run_store::{RunKey, cancel};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::authenticate;

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(cancel_chat_run))
}

#[utoipa::path(
    post,
    path = "/v1/chats/{id}/runs/{runId}/cancel",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("runId" = Uuid, Path, description = "Chat run UUID v7")
    ),
    responses(
        (status = 200, description = "How the run stands now. Repeating the call changes nothing. A run id this chat has not seen yet is stopped in advance: its question, if it still arrives, is stored without an answer", body = CancelRunResponse),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat not found for this user, or the run id is not a UUID v7")
    )
)]
async fn cancel_chat_run(
    State(state): State<AppState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        // No run can have such an id, so it must not leave a row behind.
        if run_id.get_version_num() != 7 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let key = RunKey {
            session_id: id,
            run_id: RunId::from_uuid(run_id),
        };
        let status = cancel(&state, &principal, key).await?;
        Ok(Json(CancelRunResponse {
            id: run_id,
            status: status.as_str().to_owned(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
