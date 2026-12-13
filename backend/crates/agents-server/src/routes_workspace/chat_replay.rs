//! Rejoining a chat run: the frames the client missed, then the run itself until it ends.
//!
//! A frame's number is its place in the run, so the reader always asks the log for "what follows
//! frame N". A run whose process died stops renewing its lease; the stream then ends with `failed`
//! instead of waiting for frames nobody will send.

use std::time::Duration;

use agents_auth::sessions::Principal;
use agents_kernel::{ApiError, ErrorCode, RunId};
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use serde_json::Value;
use tokio::sync::mpsc;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::citation_access::settle_citations_in_json;
use super::common::{ApiResult, envelope_for, frame, internal, sse_stream_response};
use super::run_log::{LiveSender, LogTail, RunLogReader};
use super::run_store::{RunKey, RunStatus, state_of};
use super::stream_store::StoreError;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

const WAIT: Duration = Duration::from_secs(1);
/// Failed reads of the log in a row before the follower gives up on it.
const MAX_READ_FAILURES: u32 = 10;
/// The run ended and its turn is stored; only the frames are gone. The client reads the chat again.
const REPLAY_LOST: &str = "replay_lost";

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
        (status = 200, description = "SSE frames after Last-Event-ID, then the frames of the run as it goes on, up to its `done`, `cancelled` or `failed` frame. A `failed` frame with the reason `replay_lost` says nothing about the answer: the run ended and is stored, but its last frames are gone, so read the chat instead", body = String),
        (status = 400, description = "Malformed Last-Event-ID cursor"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Run not found for this chat and user, or finished too long ago to replay: read the chat instead")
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
        let key = RunKey {
            session_id: id,
            run_id: RunId::from_uuid(run_id),
        };
        let found = state_of(&state, &principal, key).await?;
        let run = found.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let after = match headers
            .get("last-event-id")
            .and_then(|value| value.to_str().ok())
        {
            Some(raw) => {
                parse_cursor(raw, run_id).ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?
            }
            None => 0,
        };
        let mut log = RunLogReader::open(&state, key)
            .await
            .map_err(|_| internal())?;
        if log.never_issued(after) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        // Only a run that is over and whose frames are gone has nothing to offer.
        if !run.alive
            && matches!(run.status, RunStatus::Completed | RunStatus::Cancelled)
            && log.tail().await.map_err(|_| internal())? == LogTail::Missing
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(
            Follower {
                state,
                principal,
                key,
                log,
                after,
                tx,
            }
            .run(),
        );
        Ok(sse_stream_response(rx, key.run_id))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// The frame number in a `{run_id}:{seq}` cursor of this run.
fn parse_cursor(raw: &str, run_id: Uuid) -> Option<u64> {
    let (run, seq) = raw.rsplit_once(':')?;
    if run != run_id.to_string() {
        return None;
    }
    seq.parse().ok()
}

struct Follower {
    state: AppState,
    principal: Principal,
    key: RunKey,
    log: RunLogReader,
    /// The last frame the client has.
    after: u64,
    tx: LiveSender,
}

enum Step {
    Continue,
    End,
}

impl Follower {
    async fn run(mut self) {
        let mut failures = 0_u32;
        loop {
            // The client may leave while nothing is being said.
            if self.tx.is_closed() {
                return;
            }
            match self.step().await {
                Ok(Step::Continue) => failures = 0,
                Ok(Step::End) => return,
                Err(error) => {
                    failures = failures.saturating_add(1);
                    if failures >= MAX_READ_FAILURES {
                        tracing::warn!(?error, "following a chat run failed");
                        self.give_up("the run could not be followed").await;
                        return;
                    }
                    tokio::time::sleep(WAIT).await;
                }
            }
        }
    }

    async fn step(&mut self) -> Result<Step, StoreError> {
        let frames = self.log.after(self.after, WAIT).await?;
        if !frames.is_empty() {
            return self.forward(frames).await;
        }
        let ended = self.log.tail().await? == LogTail::Ended;
        if !ended {
            // A database that does not answer says nothing about the run; the next step asks again.
            let run = state_of(&self.state, &self.principal, self.key)
                .await
                .map_err(|_| StoreError::Transport)?;
            if run.is_some_and(|run| run.alive) {
                return Ok(Step::Continue);
            }
        }
        // Frames stored since the read above.
        let frames = self.log.after(self.after, Duration::ZERO).await?;
        if !frames.is_empty() {
            return self.forward(frames).await;
        }
        // `done` is never made up here, whatever the row says: a missing frame may have been the
        // withdrawal of the answer this client is showing.
        if !ended {
            self.give_up("the run stopped responding").await;
        }
        Ok(Step::End)
    }

    async fn forward(&mut self, frames: Vec<StreamEventEnvelope>) -> Result<Step, StoreError> {
        for mut envelope in frames {
            if envelope.seq != self.after.saturating_add(1) {
                self.give_up("part of the run is no longer available").await;
                return Ok(Step::End);
            }
            if let StreamEventKind::Citations { citations } = &mut envelope.kind {
                // The log holds what could be read when the answer was made. Until that is checked
                // again the frame is not sent, and the next step comes back to it.
                self.settle(citations)
                    .await
                    .map_err(|_| StoreError::Transport)?;
            }
            self.after = envelope.seq;
            if self.tx.send(Ok(frame(&envelope))).is_err() || envelope.kind.is_terminal() {
                return Ok(Step::End);
            }
        }
        Ok(Step::Continue)
    }

    async fn settle(&self, citations: &mut [Value]) -> Result<(), ApiError> {
        let mut tx = tenant_tx(&self.state, &self.principal).await?;
        let mut values: Vec<&mut Value> = citations.iter_mut().collect();
        settle_citations_in_json(&mut tx, self.principal.user_id, &mut values).await?;
        tx.commit().await.map_err(|_| internal())
    }

    /// Ends a stream whose frames cannot be had. `reason` stands unless the run's row says that the
    /// turn came to its end and is stored. A failed run did not, nor did one whose process died.
    async fn give_up(&self, reason: &str) {
        let stored = state_of(&self.state, &self.principal, self.key)
            .await
            .ok()
            .flatten()
            .is_some_and(|run| {
                run.stored && matches!(run.status, RunStatus::Completed | RunStatus::Cancelled)
            });
        let reason = if stored { REPLAY_LOST } else { reason };
        let envelope = envelope_for(
            self.key.run_id,
            self.after.saturating_add(1),
            StreamEventKind::RunFailed {
                reason: reason.to_owned(),
            },
        );
        let _ = self.tx.send(Ok(frame(&envelope)));
    }
}
