//! One chat turn from an accepted question to its last frame, on tasks of its own.
//!
//! The request handler only waits for the head of the response. A client that leaves, at any moment,
//! drops that wait and nothing else. Until the first frame an error still reaches the client as a
//! plain HTTP error; after it, the run ends with a terminal frame.

use std::sync::Arc;

use agents_auth::sessions::Principal;
use agents_kernel::{ApiError, ErrorCode, RunId};
use agents_memory::guard::{MemoryAccessContext, guard_memory_read, guard_memory_write};
use agents_runtime::stream::StreamEventKind;
use axum::response::Response;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::super::chat_context::{ChatContext, append_sources_to_prompt};
use super::super::chat_grounding::fetch_attachment_vision_parts;
use super::super::chat_guard::{compiled_policy, scan_input};
use super::super::chat_replies::resolve_model_for_turn;
use super::super::common::{
    PostMessageRequest, PrismIntent, internal, memory_scope, sse_stream_response,
};
use super::super::decision::{MODE_AUTO, route_turn, unrouted_turn};
use super::super::prism_turn::preflight_edit_intent;
use super::super::run_control::RunControl;
use super::super::run_log::{LiveReceiver, RunOutput};
use super::super::run_store::{RunKey, RunStatus, abandon, claim};
use super::chat_stream::{self, RunRequest};
use crate::AppState;
use crate::routes_kb_mcp::hybrid_search::{HybridSearchOptions, hybrid_kb_search};
use crate::routes_kb_mcp::retrieval::current_scope;
use crate::routes_prisms_billing::shared::tenant_tx;

pub(super) struct Turn {
    pub state: AppState,
    pub principal: Principal,
    pub session_id: Uuid,
    pub run_id: RunId,
    pub body: PostMessageRequest,
}

type Head = oneshot::Sender<Result<LiveReceiver, ApiError>>;

/// Starts the turn and waits until it streams or has been refused.
///
/// # Errors
/// Whatever the turn refused with before its first frame.
pub(super) async fn start(turn: Turn) -> Result<Response, ApiError> {
    let run_id = turn.run_id;
    let (head, ready) = oneshot::channel();
    tokio::spawn(supervise(turn, head));
    let live = ready.await.map_err(|_| internal())??;
    Ok(sse_stream_response(live, run_id))
}

/// Owns the run row and the log around the turn, so that neither an early error nor a panic leaves
/// a run without an end.
async fn supervise(turn: Turn, head: Head) {
    let (state, principal) = (turn.state.clone(), turn.principal);
    let key = RunKey {
        session_id: turn.session_id,
        run_id: turn.run_id,
    };
    let wants_auto =
        turn.body.routing.as_deref() == Some(MODE_AUTO) && turn.body.agent_id.is_none();
    let status = match claim(&state, &principal, key, wants_auto).await {
        Ok(status) => status,
        Err(error) => {
            let _ = head.send(Err(error));
            return;
        }
    };
    let (tx, rx) = mpsc::unbounded_channel();
    let output = Arc::new(RunOutput::logged(&state, key, tx));
    let control = RunControl::start(state.clone(), principal, key, status);
    let run_output = Arc::clone(&output);
    let finished = tokio::spawn(async move {
        match prepare(turn, control, run_output).await {
            Ok(request) => {
                let _ = head.send(Ok(rx));
                chat_stream::run(request).await;
            }
            Err(error) => {
                let _ = head.send(Err(error));
            }
        }
    })
    .await;
    if finished.is_err() {
        tracing::error!("a chat run panicked");
    }
    if !output.ended() {
        // A replay starts after frame 0, so the end must not be that frame.
        if output.is_empty() {
            output.send(StreamEventKind::RunStarted { prompt_revs: None });
        }
        let status = abandon(&state, &principal, key).await;
        output.send(match status {
            Ok(RunStatus::Cancelled) => StreamEventKind::RunCancelled {
                user_message_id: None,
                assistant_message_id: None,
            },
            Ok(RunStatus::Completed) => StreamEventKind::completed_without_messages(),
            Ok(RunStatus::Failed | RunStatus::Running) | Err(_) => StreamEventKind::RunFailed {
                reason: "the run ended early".to_owned(),
            },
        });
    }
    // The client's stream ends when `output` is dropped, so a reconnect right after the last frame
    // finds the whole run.
    output.close().await;
}

/// Routing, context, files and knowledge: everything before the first frame. A Stop ends each wait
/// on another service, and the turn then goes on to [`chat_stream::run`] without a model call.
async fn prepare(
    turn: Turn,
    control: RunControl,
    output: Arc<RunOutput>,
) -> Result<RunRequest, ApiError> {
    let Turn {
        state,
        principal,
        session_id: id,
        run_id,
        body,
    } = turn;
    let stop = control.stop.clone();
    if let Some(PrismIntent::Create(intent)) = &body.prism_intent
        && matches!(intent.kind, Some(agents_prism::PrismKind::Motion))
    {
        crate::routes_prisms_billing::motion_gate::require_motion_capability(
            agents_worker::motion::MotionCapability::Authoring,
            principal.tenant_id,
        )?;
    }
    // An edit of an older version than the head is refused before any model call, including
    // routing's decision call.
    if let Some(PrismIntent::Edit(intent)) = &body.prism_intent {
        let mut tx = tenant_tx(&state, &principal).await?;
        preflight_edit_intent(&mut tx, principal.user_id, intent).await?;
        tx.commit().await.map_err(|_| internal())?;
    }
    // Routing and the L1 verdict come first, in a committed read transaction of their own, so
    // the decision call never runs while a Postgres connection is held (§5).
    let routed = if stop.is_cancelled() {
        None
    } else {
        tokio::select! {
            biased;
            routed = route_turn(&state, &principal, id, &body, &body.content) => Some(routed?),
            () = stop.cancelled() => None,
        }
    };
    let (mut route, checked) = match routed {
        Some(route) => (route, true),
        None => (unrouted_turn(&state, &principal, id, &body).await?, false),
    };
    // An Auto turn runs the agent the router chose, which is not the session's bound agent.
    let mut load_body = body.clone();
    if route.is_auto
        && let Some(agent_id) = route.agent_id
    {
        load_body.agent_id = Some(agent_id);
    }
    // Compiling is pure CPU work, deliberately before the transaction opens so a turn never holds
    // a Postgres connection while the rule set is built.
    let policy =
        compiled_policy(&state, principal.tenant_id, &route.ai_policy).map_err(|()| internal())?;
    let mut chat = {
        let mut read_tx = tenant_tx(&state, &principal).await?;
        let chat = ChatContext::load(
            &mut read_tx,
            &principal,
            id,
            run_id.as_uuid(),
            &load_body,
            route.ai_policy.clone(),
            &policy,
        )
        .await?;
        route.follow_pin(&mut read_tx, chat.agent_id).await?;
        read_tx.commit().await.map_err(|_| internal())?;
        chat
    };
    if body.content.trim().is_empty() && chat.attachments.is_empty() {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    // Fetch S3/local bytes for visual attachments and run hybrid KB pre-search strictly AFTER
    // releasing the DB transaction so no outbound network call holds a Postgres connection.
    if !chat.visual_refs.is_empty() && !stop.is_cancelled() {
        tokio::select! {
            biased;
            parts = fetch_attachment_vision_parts(&state.storage, &chat.visual_refs) => {
                chat.vision_parts = parts?;
            }
            () = stop.cancelled() => {}
        }
    }
    // The search leaves the server before the run starts, so the run's own scan is too late.
    let input = scan_input(&policy, &body.content);
    let refused = input.blocked || route.blocked_reason.is_some();
    if !refused
        && !chat.is_incognito
        && !chat.kb_scope.is_empty()
        && !body.content.trim().is_empty()
        && !stop.is_cancelled()
    {
        let query: String = input.masked.trim().chars().take(1000).collect();
        let actor = principal.actor();
        let options = HybridSearchOptions {
            query,
            limit: 5,
            ..HybridSearchOptions::default()
        };
        // Routing and the files took their time, and access may have gone since the scope was made.
        let search = async {
            let scope = current_scope(&state, &actor, &chat.kb_scope).await?;
            hybrid_kb_search(&state, &actor, &scope, &options).await
        };
        let found = tokio::select! {
            biased;
            found = search => Some(found?),
            () = stop.cancelled() => None,
        };
        if let Some(search) = found {
            append_sources_to_prompt(&mut chat.system_prompt, &search.hits, chat.cite_sources);
            if chat.cite_sources {
                chat.citations = search.hits;
            }
        }
    }
    if !chat.is_incognito {
        let scope = memory_scope(chat.project_id);
        let context = MemoryAccessContext::new(scope, false);
        guard_memory_read(&scope, &context).map_err(|_| internal())?;
        guard_memory_write(&scope, &context).map_err(|_| internal())?;
    }
    // Outbound LLM calls must not hold a tenant database connection.
    let model =
        resolve_model_for_turn(&state, chat.model.as_deref(), !chat.vision_parts.is_empty());
    Ok(RunRequest {
        state,
        principal,
        session_id: id,
        content: body.content,
        chat,
        model,
        policy,
        route,
        checked,
        run_id,
        control,
        output,
    })
}
