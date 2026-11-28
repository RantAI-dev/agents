//! Durable SSE replay for the caller's chat runs.

use agents_kernel::{ApiError, ErrorCode, RunId};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::common::{ApiResult, frame, internal, sse_response};
use super::stream_store::{StoreError, replay_after};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(replay_chat_stream))
}

#[utoipa::path(
    get,
    path = "/v1/chats/{id}/runs/{runId}/stream",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("runId" = Uuid, Path, description = "Chat run UUID v7")
    ),
    responses(
        (status = 200, description = "SSE frames after Last-Event-ID", body = String),
        (status = 400, description = "Malformed Last-Event-ID cursor"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Run not found for this chat and user")
    )
)]
async fn replay_chat_stream(
    State(state): State<AppState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let found = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM chat_runs WHERE id = $1 AND session_id = $2 AND user_id = $3",
        )
        .bind(run_id)
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if found.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;

        let typed_run = RunId::from_uuid(run_id);
        let last_event_id = headers
            .get("last-event-id")
            .and_then(|value| value.to_str().ok());
        let cursor = match last_event_id {
            Some(raw) => {
                let (run, _) = raw
                    .rsplit_once(':')
                    .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
                if run != run_id.to_string() {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
                raw.to_owned()
            }
            None => format!("{run_id}:0"),
        };
        let outcome = replay_after(state.redis_url.as_deref(), typed_run, Some(&cursor))
            .await
            .map_err(|err| match err {
                StoreError::InvalidCursor => ApiError::new(ErrorCode::InvalidRequest),
                StoreError::NotFound => ApiError::new(ErrorCode::NotFound),
                StoreError::InvalidUrl
                | StoreError::Transport
                | StoreError::Protocol
                | StoreError::Redis => internal(),
            })?;
        let body = outcome.events.iter().map(frame).collect();
        Ok(sse_response(body, typed_run))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
