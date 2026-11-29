//! Live SSE run execution: incremental model deltas, persistence, and replay publication.
//!
//! The HTTP handler returns as soon as the channel exists; every frame below reaches the client
//! as it is produced instead of after the whole model response has been buffered.

use std::convert::Infallible;

use agents_auth::sessions::Principal;
use agents_kernel::RunId;
use agents_llm::client::{Cancel, LlmDelta};
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use tokio::sync::mpsc;
use tracing::warn;
use uuid::Uuid;

use super::super::chat_context::ChatContext;
use super::super::chat_replies::build_llm_request;
use super::super::common::{append_stream, envelope_for, frame};
use super::super::stream_store::{ReplayFrame, publish_frames};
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

/// Assigns durable `{run_id}:{seq}` cursors while forwarding each frame immediately.
struct Emitter {
    seq: u64,
    frames: Vec<StreamEventEnvelope>,
    tx: mpsc::Sender<Result<String, Infallible>>,
    run_id: RunId,
    open: bool,
}

impl Emitter {
    fn new(run_id: RunId, tx: mpsc::Sender<Result<String, Infallible>>) -> Self {
        Self {
            seq: 0,
            frames: Vec::new(),
            tx,
            run_id,
            open: true,
        }
    }

    async fn emit(&mut self, kind: StreamEventKind) {
        let envelope = envelope_for(self.run_id, self.seq, kind);
        self.seq = self.seq.saturating_add(1);
        let text = frame(&envelope);
        if self.open && self.tx.send(Ok(text)).await.is_err() {
            // A disconnected client must not abort persistence or replay publication.
            self.open = false;
        }
        self.frames.push(envelope);
    }
}

pub(super) async fn run(request: RunRequest) {
    let RunRequest {
        state,
        principal,
        session_id,
        content,
        chat,
        model,
        run_id,
        tx,
    } = request;
    let mut emitter = Emitter::new(run_id, tx);

    emitter.emit(StreamEventKind::RunStarted).await;
    let safe_user_text = sanitize_markdown_images(&content, &state.image_proxy_prefix);
    emitter
        .emit(StreamEventKind::MessageDelta {
            text: safe_user_text.clone(),
        })
        .await;

    let mut reply = String::new();
    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    let mut provider_family = "local";
    let mut failed = false;
    let mut started_tools: Vec<(usize, String)> = Vec::new();
    let mut finished_tools: Vec<usize> = Vec::new();

    match build_llm_request(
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
            let mut stream = client.stream(llm_request, Cancel::never());
            while let Some(delta) = stream.next_delta().await {
                match delta {
                    Ok(LlmDelta::Text(part)) => {
                        let safe = sanitize_markdown_images(&part, &state.image_proxy_prefix);
                        if safe.is_empty() {
                            continue;
                        }
                        reply.push_str(&safe);
                        emitter
                            .emit(StreamEventKind::MessageDelta { text: safe })
                            .await;
                    }
                    Ok(LlmDelta::ToolCallDelta(call)) => {
                        let call_id = call
                            .id
                            .clone()
                            .unwrap_or_else(|| format!("tool-{}", call.index));
                        if let Some(name) = call.name.as_deref().filter(|name| !name.is_empty()) {
                            if !started_tools.iter().any(|(index, _)| *index == call.index) {
                                started_tools.push((call.index, call_id.clone()));
                                emitter
                                    .emit(StreamEventKind::ToolCallStarted {
                                        call_id,
                                        name: name.to_owned(),
                                    })
                                    .await;
                            }
                        } else if !finished_tools.contains(&call.index) {
                            finished_tools.push(call.index);
                            emitter.emit(StreamEventKind::ToolResult { call_id }).await;
                        }
                    }
                    Ok(LlmDelta::Usage(usage)) => {
                        input_tokens = usage.input_tokens;
                        output_tokens = usage.output_tokens;
                    }
                    Ok(LlmDelta::Done) => break,
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            for (index, call_id) in &started_tools {
                if !finished_tools.contains(index) {
                    emitter
                        .emit(StreamEventKind::ToolResult {
                            call_id: call_id.clone(),
                        })
                        .await;
                }
            }
        }
        None => {
            // Deterministic local echo keeps every existing contract test byte-for-byte stable.
            let marker = if chat.citations.is_empty() {
                ""
            } else {
                " [1]"
            };
            reply = sanitize_markdown_images(
                &format!("Echo: {content}{marker}"),
                &state.image_proxy_prefix,
            );
            emitter
                .emit(StreamEventKind::MessageDelta {
                    text: reply.clone(),
                })
                .await;
        }
    }

    if persist(
        &state,
        principal,
        session_id,
        &safe_user_text,
        &reply,
        &chat,
        &model,
        provider_family,
        input_tokens,
        output_tokens,
        run_id,
    )
    .await
    .is_err()
    {
        failed = true;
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
    chat: &ChatContext,
    model: &str,
    provider_family: &str,
    input_tokens: u64,
    output_tokens: u64,
    run_id: RunId,
) -> Result<(), ()> {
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
        "INSERT INTO chat_runs (id, tenant_id, session_id, user_id, status, last_seq) \
         VALUES ($1, $2, $3, $4, 'running', $5)",
    )
    .bind(run_id.as_uuid())
    .bind(principal.tenant_id.as_uuid())
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .bind(next_seq.saturating_add(1))
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;

    let citation_values: Vec<serde_json::Value> = if chat.is_incognito {
        Vec::new()
    } else {
        chat.citations
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ())?
    };
    let attachment_values: Vec<serde_json::Value> = chat
        .attachments
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ())?;
    for (seq, role, content, citations, attachments) in [
        (
            next_seq,
            "user",
            safe_user_text,
            &[][..],
            attachment_values.as_slice(),
        ),
        (
            next_seq.saturating_add(1),
            "assistant",
            reply,
            citation_values.as_slice(),
            &[][..],
        ),
    ] {
        sqlx::query(
            "INSERT INTO chat_messages \
             (id, tenant_id, session_id, seq, role, content, exclude_from_memory, citations, attachments) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(session_id)
        .bind(seq)
        .bind(role)
        .bind(sqlx::types::Json(content))
        .bind(chat.is_incognito)
        .bind(sqlx::types::Json(citations))
        .bind(sqlx::types::Json(attachments))
        .execute(tx.conn())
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
              input_tokens, output_tokens, occurred_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(run_id.as_uuid())
        .bind(provider_family)
        .bind(model)
        .bind(i64::try_from(input_tokens).unwrap_or(0))
        .bind(i64::try_from(output_tokens).unwrap_or(0))
        .execute(tx.conn())
        .await
        .map_err(|_| ())?;
    }
    sqlx::query(
        "UPDATE chat_runs SET status = 'completed', last_seq = $2, updated_at = now() WHERE id = $1",
    )
    .bind(run_id.as_uuid())
    .bind(next_seq.saturating_add(1))
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;
    tx.commit().await.map_err(|_| ())?;
    Ok(())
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
