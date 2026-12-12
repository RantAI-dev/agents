//! Live SSE run execution: incremental model deltas, persistence, and replay publication.
//!
//! The HTTP handler returns as soon as the channel exists; every frame below reaches the client
//! as it is produced instead of after the whole model response has been buffered.

use std::convert::Infallible;
use std::sync::Arc;

use agents_auth::sessions::Principal;
use agents_guard::CompiledPolicy;
use agents_kernel::RunId;
use agents_llm::client::Cancel;
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use chrono::Utc;
use tokio::sync::mpsc;
use tracing::{info, warn};
use uuid::Uuid;

use super::super::answer_outcome::{AnswerOutcome, RunAnswer};
use super::super::chat_context::ChatContext;
use super::super::chat_guard::{OutputGuard, PII_INPUT_REASON, PiiTally, scan_input};
use super::super::chat_replies::build_llm_request;
use super::super::common::{ChatAttachmentDto, ChatCitationDto, INCOGNITO_TTL, append_stream};
use super::super::decision::RoutedTurn;
use super::super::decision_engine::{collect_comparison, comparison_budget};
use super::super::kb_tools::{AgenticLoopContext, SseEmitter, run_agentic_llm_loop};
use super::super::memory_engine::{
    enqueue_memory_extraction, process_memory_extraction_job, should_spawn_memory_synthesis,
    update_session_summary_index,
};
use super::super::output_guard::{AnswerGuard, AnswerWatch, OutputVerdict};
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
    /// Compiled L0 policy for the tenant, cached per `(tenant, version)` in `AppState`.
    pub policy: Arc<CompiledPolicy>,
    /// Who answers this turn and why, plus the L1 verdict the run has to act on.
    pub route: RoutedTurn,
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
        policy,
        mut route,
        run_id,
        tx,
    } = request;
    let mut emitter = SseEmitter::new(run_id, tx);

    emitter
        .emit(StreamEventKind::RunStarted { prompt_revs: None })
        .await;

    // The user's own bubble shows what they typed; only the model input and the stored history
    // are masked. A `block` finding refuses the turn before any model call is built.
    let input = scan_input(&policy, &content);
    let input_blocked = input.blocked;
    // The answer's agent is named before the echo so the client can label the bubble while it
    // streams. A refused turn names nobody: there is no answer to attribute.
    if !input_blocked
        && route.blocked_reason.is_none()
        && let Some(frame) = route.frame()
    {
        emitter.emit(frame).await;
    }
    let safe_user_text = sanitize_markdown_images(&content, &state.image_proxy_prefix);
    emitter
        .emit(StreamEventKind::MessageDelta {
            text: safe_user_text.clone(),
        })
        .await;

    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    // Prompt provenance for `chat_runs.prompt_revs` (§3): stamped only when a model answered
    // through the agentic loop. Echo and refused turns build no answer prompt, so they stay
    // NULL; the tool-loop rev rides along only because the loop ran.
    let mut prompt_revs: Option<String> = None;
    let mut provider_family = "local";
    let mut failed = false;
    let mut record_usage = true;
    let mut output_tally = PiiTally::default();
    // A refused turn is the only path that starts withdrawn; the model path takes its verdict.
    let mut answer: RunAnswer;
    // Started only when the answer model runs: an echo or a refused turn has nothing to check.
    let mut answer_guard: Option<AnswerGuard> = None;

    let reply = if let Some(reason) = route.blocked_reason.clone() {
        // The tenant's topic layer refuses the turn: no model call at all, and the same tombstone
        // and `retract` frame the L0 path produces, with its own reason code (§4.3).
        record_usage = false;
        answer = RunAnswer::from_retraction(Some(reason));
        String::new()
    } else if input_blocked {
        record_usage = false;
        answer = RunAnswer::from_retraction(Some(PII_INPUT_REASON.to_owned()));
        String::new()
    } else {
        match build_llm_request(
            &state,
            &input.masked,
            &model,
            &chat.system_prompt,
            &chat.history,
            &chat.tools,
            &chat.vision_parts,
            Some(&policy),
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
                    policy: Some(&policy),
                };
                let (guard, cancel) = match route.answer_safety.as_ref() {
                    Some(safety) => {
                        let (guard, cancel) = AnswerGuard::start(
                            &state,
                            &principal,
                            chat.is_incognito,
                            safety,
                            &input.masked,
                            session_id,
                            route.policy_version,
                        );
                        (Some(guard), cancel)
                    }
                    None => (None, Cancel::never()),
                };
                answer_guard = guard;
                let watch = AnswerWatch {
                    cancel,
                    guard: answer_guard.as_mut(),
                };
                let turn = run_agentic_llm_loop(
                    &state,
                    &principal.actor(),
                    &client,
                    llm_request,
                    &loop_ctx,
                    chat.citations.clone(),
                    &mut emitter,
                    watch,
                )
                .await;
                chat.citations = turn.citations;
                input_tokens = turn.input_tokens;
                output_tokens = turn.output_tokens;
                failed = turn.failed;
                output_tally = turn.pii_output;
                answer = turn.answer;
                let tool_loop_rev =
                    agents_prompts::prompt(agents_prompts::PromptId::ToolLoop).provenance();
                prompt_revs = Some(match &chat.prompt_revs {
                    Some(base) => format!("{base} {tool_loop_rev}"),
                    None => tool_loop_rev,
                });
                turn.reply
            }
            None => {
                // Deterministic local echo keeps every existing contract test byte-for-byte stable.
                let marker = if chat.citations.is_empty() {
                    ""
                } else {
                    " [1]"
                };
                let raw_echo = sanitize_markdown_images(
                    &format!("Echo: {content}{marker}"),
                    &state.image_proxy_prefix,
                );
                let mut guard = OutputGuard::new(Some(&policy));
                let mut echo = guard.push(&raw_echo);
                echo.push_str(&guard.finish());
                if !echo.is_empty() {
                    emitter
                        .emit(StreamEventKind::MessageDelta { text: echo.clone() })
                        .await;
                }
                let (echo_answer, echo_tally) = guard.verdict(&echo);
                output_tally = echo_tally;
                answer = echo_answer;
                echo
            }
        }
    };

    // The final check on the whole answer, awaited before the message is persisted: an answer the
    // safety model refuses is never stored as active and never reaches the next turn's history.
    if let Some(guard) = answer_guard.take() {
        let output = guard.finish(&reply).await;
        if let Some(reason) = output.reason_code()
            && answer.retraction_reason().is_none()
        {
            // L0's own reason code wins when it already retracted: it names the stricter rule.
            answer = RunAnswer::from_retraction(Some(reason.to_owned()));
            // A deliberate withdrawal is not a model failure, whatever cancellation the run saw.
            failed = false;
        }
        if let OutputVerdict::Monitor { categories } = &output {
            info!(
                categories = categories.len(),
                "chat answer kept under the safety model's monitor mode"
            );
        }
    }

    // Counts only: the entity label comes from the policy, never from the matched text.
    info!(
        input_pii = %input.tally.summary(),
        output_pii = %output_tally.summary(),
        input_blocked,
        answer_retracted = !matches!(&answer.outcome, AnswerOutcome::Delivered),
        "chat turn L0 personal-data guard"
    );

    // Design §4.3 order: the withdrawal / mask frames are announced before the tombstone is
    // written, and the emitter keeps them in the frame log so Redis replay reproduces the run.
    for redaction in &answer.redactions {
        emitter.emit_redact(redaction).await;
    }
    if let AnswerOutcome::Retracted { reason_code } = &answer.outcome {
        emitter.emit_retract(reason_code).await;
    }

    // The other engine ran beside this turn; its result is collected only now, after every token
    // has been emitted and the route is fixed, so it cannot reach the user's path (§5.1).
    route.shadow = collect_comparison(route.comparison.take(), comparison_budget(&state)).await;

    let extraction_job = match persist(
        &state,
        principal,
        session_id,
        &safe_user_text,
        &input.masked,
        &reply,
        &answer,
        &chat,
        &route,
        &model,
        provider_family,
        input_tokens,
        output_tokens,
        run_id,
        failed,
        record_usage,
        input_blocked,
        prompt_revs,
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
    masked_prompt: &str,
    reply: &str,
    answer: &RunAnswer,
    chat: &ChatContext,
    route: &RoutedTurn,
    model: &str,
    provider_family: &str,
    input_tokens: u64,
    output_tokens: u64,
    run_id: RunId,
    run_failed: bool,
    record_usage: bool,
    input_blocked: bool,
    prompt_revs: Option<String>,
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
         (id, tenant_id, session_id, user_id, status, last_seq, agent_id, agent_version_id, prompt_revs) \
         VALUES ($1, $2, $3, $4, 'running', $5, $6, $7, $8)",
    )
    .bind(run_id.as_uuid())
    .bind(principal.tenant_id.as_uuid())
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .bind(next_seq.saturating_add(1))
    .bind(chat.agent_id)
    .bind(chat.agent_version_id)
    .bind(prompt_revs)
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
    let refused = input_blocked || route.blocked_reason.is_some();
    let exclude_from_memory =
        chat.is_incognito || !chat.memory_policy.enqueue_extraction || refused;
    let assistant_content = answer.persisted_content(reply);
    // The retained copy of a withdrawn answer (§4.3 step 4). Hashing and sealing happen here, before
    // the insert, so the transaction below only writes: a key failure fails the turn rather than
    // silently keeping nothing while the tenant was promised a copy.
    let retained = match answer.retraction_reason() {
        Some(reason_code) => {
            let text = answer.retained_text(reply, masked_prompt).ok_or(())?;
            super::super::retention::prepare(
                state,
                principal.tenant_id,
                route.retracted_retention,
                chat.is_incognito,
                assistant_msg_id,
                reason_code,
                &text,
            )?
        }
        None => None,
    };
    // The user row names no agent; the assistant row records which agent answered and why, so a
    // later turn can be sticky and the client can show "Answered by X" from history (§3.4).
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
            None,
            None,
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
            route.agent_id,
            route.decision_id,
        ),
    ];
    for (
        msg_id,
        seq,
        role,
        content,
        citations,
        attachments,
        status,
        retraction_reason,
        routed_agent_id,
        decision_id,
    ) in rows
    {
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
                routed_agent_id,
                route_step: (role == "assistant").then_some(route.step),
                decision_id,
            },
        )
        .await
        .map_err(|_| ())?;
    }
    // Same transaction as the tombstone: the row either lands with the retraction or not at all, so
    // a message can never be withdrawn while the copy the tenant asked for is missing.
    if let Some(retained) = &retained {
        super::super::retention::store(&mut tx, retained).await?;
    }
    if route.has_decision
        && let Some(decision_id) = route.decision_id
    {
        insert_decision_event(&mut tx, &principal, session_id, route, decision_id).await?;
    }
    if !chat.attachments.is_empty() {
        let attached_ids: Vec<Uuid> = chat.attachments.iter().map(|a| a.id).collect();
        sqlx::query(
            "UPDATE chat_attachments SET chat_id = $1, is_incognito = $4, \
                    expires_at = CASE WHEN is_incognito = $4 THEN expires_at \
                                      WHEN $4 THEN $5 END \
             WHERE id = ANY($2) AND user_id = $3 AND chat_id IS NULL",
        )
        .bind(session_id)
        .bind(&attached_ids)
        .bind(principal.user_id.as_uuid())
        // A file can be uploaded before Incognito is switched on or off; the chat it is sent in
        // decides how long it is kept.
        .bind(chat.is_incognito)
        .bind(Utc::now() + chrono::TimeDelta::hours(INCOGNITO_TTL))
        .execute(tx.conn())
        .await
        .map_err(|_| ())?;
    }

    // Incognito suppresses caller-safe usage telemetry entirely; a refused turn never called a
    // model, so it has no chat usage to record.
    if !chat.is_incognito && record_usage {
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
    // A refused turn must not be handed to a background extraction call either: that would make
    // the model read the very text the input guard just refused. A topic block is refused for the
    // same reason.
    let job_id = if refused {
        None
    } else {
        enqueue_memory_extraction(
            &mut tx,
            &principal,
            session_id,
            chat.project_id,
            user_msg_id,
            chat.memory_policy,
        )
        .await
        .map_err(|_| ())?
    };
    tx.commit().await.map_err(|_| ())?;
    Ok(job_id)
}

/// Writes the tenancy-scoped audit row for one turn that called the router.
///
/// The row carries no prompt text: categories, the agents considered and the numbers are the whole
/// record (§7 "Decision log"). It is inserted in the same transaction as the messages, so a message
/// never points at a decision that was not stored.
async fn insert_decision_event(
    tx: &mut agents_db::TenantTx<'_>,
    principal: &Principal,
    session_id: Uuid,
    route: &RoutedTurn,
    decision_id: Uuid,
) -> Result<(), ()> {
    sqlx::query(
        "INSERT INTO decision_events \
         (id, tenant_id, session_id, user_id, policy_version, route_step, agent_ids, confidence, \
          policy_action, categories, model, latency_ms, engine, shadow_engine, shadow_agent_id, \
          shadow_latency_ms, agreed, prompt_rev, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 now())",
    )
    .bind(decision_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .bind(route.policy_version)
    .bind(route.step)
    .bind(&route.answering_agents)
    .bind(route.confidence)
    .bind(route.policy_action)
    .bind(&route.categories)
    .bind(&route.decision_model)
    .bind(route.latency_ms)
    .bind(route.engine)
    .bind(route.shadow_engine())
    .bind(route.shadow_agent_id())
    .bind(route.shadow_latency_ms())
    .bind(route.agreed())
    .bind(&route.prompt_rev)
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;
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
