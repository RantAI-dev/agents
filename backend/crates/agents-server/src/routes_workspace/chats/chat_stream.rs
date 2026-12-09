//! Live SSE run execution: incremental model deltas, persistence, and replay publication.
//!
//! The HTTP handler returns as soon as the channel exists; every frame below reaches the client
//! as it is produced instead of after the whole model response has been buffered.

use std::convert::Infallible;

use agents_auth::sessions::Principal;
use agents_kernel::RunId;
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use tokio::sync::mpsc;
use tracing::warn;
use uuid::Uuid;

use super::super::answer_outcome::{AnswerOutcome, RunAnswer};
use super::super::chat_context::ChatContext;
use super::super::chat_replies::build_llm_request;
use super::super::common::{ChatAttachmentDto, ChatCitationDto, append_stream};
use super::super::kb_tools::{AgenticLoopContext, SseEmitter, run_agentic_llm_loop};
use super::super::memory_engine::{
    enqueue_memory_extraction, process_memory_extraction_job, should_spawn_memory_synthesis,
    update_session_summary_index,
};
use super::super::stream_store::{ReplayFrame, publish_frames};
use super::message_store::{ChatMessageInsert, insert_chat_message};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

pub(super) struct RunRequest {
    pub state: AppState,
    pub principal: Principal,
    pub session_id: Uuid,
    pub content: String,
    pub chat: ChatContext,
    pub model: String,
    pub run_id: RunId,
    pub tx: mpsc::Sender<Result<String, Infallible>>,
}

pub(super) async fn run(request: RunRequest) {
    let RunRequest {
        state,
        principal,
        session_id,
        content,
        mut chat,
        model,
        run_id,
        tx,
    } = request;
    let mut emitter = SseEmitter::new(run_id, tx);

    emitter.emit(StreamEventKind::RunStarted).await;
    let safe_user_text = sanitize_markdown_images(&content, &state.image_proxy_prefix);
    emitter
        .emit(StreamEventKind::MessageDelta {
            text: safe_user_text.clone(),
        })
        .await;

    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    let mut provider_family = "local";
    let mut failed = false;
    // Nothing retracts a local echo; the model path takes the loop's verdict instead.
    let mut answer = RunAnswer::from_retraction(None);

    let reply = match build_llm_request(
        &state,
        &content,
        &model,
        &chat.system_prompt,
        &chat.history,
        &chat.tools,
        &chat.vision_parts,
    ) {
        Some((client, llm_request, family)) => {
            provider_family = family;
            let loop_ctx = AgenticLoopContext {
                kb_scope: &chat.kb_scope,
                mcp_tools: &chat.mcp_tools,
                bound_pipelines: &chat.bound_pipelines,
                memory_policy: Some(chat.memory_policy),
                session_id: Some(session_id),
                cite_sources: chat.cite_sources,
                record_telemetry: !chat.is_incognito,
                agent_id: chat.agent_id,
                agent_version_id: chat.agent_version_id,
                run_id: run_id.as_uuid(),
            };
            let turn = run_agentic_llm_loop(
                &state,
                &principal,
                &client,
                llm_request,
                &loop_ctx,
                chat.citations.clone(),
                &mut emitter,
            )
            .await;
            chat.citations = turn.citations;
            input_tokens = turn.input_tokens;
            output_tokens = turn.output_tokens;
            failed = turn.failed;
            answer = turn.answer;
            turn.reply
        }
        None => {
            // Deterministic local echo keeps every existing contract test byte-for-byte stable.
            let marker = if chat.citations.is_empty() {
                ""
            } else {
                " [1]"
            };
            let echo = sanitize_markdown_images(
                &format!("Echo: {content}{marker}"),
                &state.image_proxy_prefix,
            );
            emitter
                .emit(StreamEventKind::MessageDelta { text: echo.clone() })
                .await;
            echo
        }
    };

    // Design §4.3 order: the withdrawal / mask frames are announced before the tombstone is
    // written, and the emitter keeps them in the frame log so Redis replay reproduces the run.
    for redaction in &answer.redactions {
        emitter.emit_redact(redaction).await;
    }
    if let AnswerOutcome::Retracted { reason_code } = &answer.outcome {
        emitter.emit_retract(reason_code).await;
    }

    let extraction_job = match persist(
        &state,
        principal,
        session_id,
        &safe_user_text,
        &reply,
        &answer,
        &chat,
        &model,
        provider_family,
        input_tokens,
        output_tokens,
        run_id,
        failed,
    )
    .await
    {
        Ok(job_id) => job_id,
        Err(()) => {
            failed = true;
            None
        }
    };
    if let Some(job_id) = extraction_job
        && should_spawn_memory_synthesis(&state, &safe_user_text)
    {
        tokio::spawn(process_memory_extraction_job(
            state.clone(),
            principal,
            job_id,
        ));
    }

    if !chat.citations.is_empty() && !chat.is_incognito {
        match chat
            .citations
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(citations) => {
                emitter.emit(StreamEventKind::Citations { citations }).await;
            }
            Err(_) => failed = true,
        }
    }
    if failed {
        emitter
            .emit(StreamEventKind::RunFailed {
                reason: "model or persistence failure".to_owned(),
            })
            .await;
    } else {
        emitter.emit(StreamEventKind::RunCompleted).await;
    }

    publish(&state, run_id, &emitter.frames).await;
}

#[allow(
    clippy::too_many_arguments,
    reason = "one argument per persisted column group"
)]
async fn persist(
    state: &AppState,
    principal: Principal,
    session_id: Uuid,
    safe_user_text: &str,
    reply: &str,
    answer: &RunAnswer,
    chat: &ChatContext,
    model: &str,
    provider_family: &str,
    input_tokens: u64,
    output_tokens: u64,
    run_id: RunId,
    run_failed: bool,
) -> Result<Option<Uuid>, ()> {
    let mut tx = tenant_tx(state, &principal).await.map_err(|_| ())?;
    // Serialize concurrent appends on the same session so MAX(seq)+1 never collides.
    let locked = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM chat_sessions \
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
           AND (expires_at IS NULL OR expires_at > now()) FOR UPDATE",
    )
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ())?;
    if locked.is_none() {
        return Err(());
    }
    let next_seq = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| ())?;

    sqlx::query(
        "INSERT INTO chat_runs \
         (id, tenant_id, session_id, user_id, status, last_seq, agent_id, agent_version_id) \
         VALUES ($1, $2, $3, $4, 'running', $5, $6, $7)",
    )
    .bind(run_id.as_uuid())
    .bind(principal.tenant_id.as_uuid())
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .bind(next_seq.saturating_add(1))
    .bind(chat.agent_id)
    .bind(chat.agent_version_id)
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;

    let citations: &[ChatCitationDto] = if chat.is_incognito {
        &[]
    } else {
        chat.citations.as_slice()
    };
    let attachments: &[ChatAttachmentDto] = chat.attachments.as_slice();
    let user_msg_id = Uuid::now_v7();
    let assistant_msg_id = Uuid::now_v7();
    let exclude_from_memory = chat.is_incognito || !chat.memory_policy.enqueue_extraction;
    let assistant_content = answer.persisted_content(reply);
    let rows = [
        (
            user_msg_id,
            next_seq,
            "user",
            safe_user_text,
            &[][..],
            attachments,
            "active",
            Option::<&str>::None,
        ),
        (
            assistant_msg_id,
            next_seq.saturating_add(1),
            "assistant",
            assistant_content.as_str(),
            citations,
            &[][..],
            answer.message_status(),
            answer.retraction_reason(),
        ),
    ];
    for (msg_id, seq, role, content, citations, attachments, status, retraction_reason) in rows {
        insert_chat_message(
            &mut tx,
            session_id,
            ChatMessageInsert {
                id: msg_id,
                seq,
                role,
                content: content.to_owned(),
                exclude_from_memory,
                citations,
                attachments,
                status,
                retraction_reason,
            },
        )
        .await
        .map_err(|_| ())?;
    }
    if !chat.attachments.is_empty() {
        let attached_ids: Vec<Uuid> = chat.attachments.iter().map(|a| a.id).collect();
        sqlx::query(
            "UPDATE chat_attachments SET chat_id = $1 \
             WHERE id = ANY($2) AND user_id = $3 AND chat_id IS NULL",
        )
        .bind(session_id)
        .bind(&attached_ids)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| ())?;
    }

    // Incognito suppresses caller-safe usage telemetry entirely.
    if !chat.is_incognito {
        sqlx::query(
            "INSERT INTO usage_events \
             (id, tenant_id, user_id, run_id, provider_family, catalog_model, \
              input_tokens, output_tokens, agent_id, agent_version_id, occurred_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(run_id.as_uuid())
        .bind(provider_family)
        .bind(model)
        .bind(i64::try_from(input_tokens).unwrap_or(0))
        .bind(i64::try_from(output_tokens).unwrap_or(0))
        .bind(chat.agent_id)
        .bind(chat.agent_version_id)
        .execute(tx.conn())
        .await
        .map_err(|_| ())?;
    }
    let terminal_status = if run_failed { "failed" } else { "completed" };
    sqlx::query(
        "UPDATE chat_runs SET status = $3, last_seq = $2, updated_at = now() WHERE id = $1",
    )
    .bind(run_id.as_uuid())
    .bind(next_seq.saturating_add(1))
    .bind(terminal_status)
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;
    update_session_summary_index(&mut tx, session_id, chat.is_incognito, safe_user_text)
        .await
        .map_err(|_| ())?;
    let job_id = enqueue_memory_extraction(
        &mut tx,
        &principal,
        session_id,
        chat.project_id,
        user_msg_id,
        chat.memory_policy,
    )
    .await
    .map_err(|_| ())?;
    tx.commit().await.map_err(|_| ())?;
    Ok(job_id)
}

async fn publish(state: &AppState, run_id: RunId, frames: &[StreamEventEnvelope]) {
    match state.redis_url.as_deref() {
        Some(url) => {
            let replay: Vec<ReplayFrame> = frames.iter().map(ReplayFrame::from_envelope).collect();
            if let Err(err) = publish_frames(Some(url), run_id, &replay).await {
                warn!(?err, "failed to publish chat run replay frames");
            }
        }
        None => {
            for envelope in frames {
                let _ = append_stream(run_id, envelope.kind.clone());
            }
        }
    }
}
