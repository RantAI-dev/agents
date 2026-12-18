//! The streaming half of a chat turn: incremental model deltas, the checks on the answer, and the
//! terminal frame. Every frame reaches the client and the replay log as it is produced.

use std::sync::Arc;

use agents_auth::sessions::Principal;
use agents_guard::CompiledPolicy;
use agents_kernel::RunId;
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::StreamEventKind;
use tracing::info;
use uuid::Uuid;

use super::super::answer_outcome::{AnswerOutcome, RunAnswer};
use super::super::chat_context::ChatContext;
use super::super::chat_guard::{OutputGuard, PII_INPUT_REASON, PiiTally, scan_input};
use super::super::chat_replies::build_llm_request;
use super::super::citation_access::settled_for_display;
use super::super::decision::RoutedTurn;
use super::super::decision_engine::{collect_comparison, comparison_budget};
use super::super::kb_tools::{AgenticLoopContext, SseEmitter, run_agentic_llm_loop};
use super::super::memory_engine::{process_memory_extraction_job, should_spawn_memory_synthesis};
use super::super::memory_stage::StagedMemory;
use super::super::output_guard::{AnswerGuard, AnswerWatch, OutputVerdict};
use super::super::run_control::RunControl;
use super::super::run_log::RunOutput;
use super::super::run_store::{RunKey, RunStatus};
use super::turn_store::{TurnRecord, store_turn};
use crate::AppState;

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
    /// False when the person stopped the turn before `route` could be decided.
    pub checked: bool,
    pub run_id: RunId,
    pub control: RunControl,
    pub output: Arc<RunOutput>,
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
        checked,
        run_id,
        control,
        output,
    } = request;
    let mut emitter = SseEmitter::over(output);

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
        && checked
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
    let mut truncated = false;
    let mut prism_draft_ordinals: Vec<i32> = Vec::new();
    let mut record_usage = true;
    let mut output_tally = PiiTally::default();
    let mut memory = StagedMemory::default();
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
    } else if control.stop.is_cancelled() {
        // Stopped before the answer began. The refusals above come first: a Stop must not turn a
        // refused question into a stored one.
        record_usage = false;
        answer = RunAnswer::from_retraction(None);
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
                    allow_storyboard_completion: super::super::storyboard_completion::eligible(
                        &chat,
                        &input.masked,
                    ),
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
                answer_guard = route.answer_safety.as_ref().map(|safety| {
                    AnswerGuard::start(
                        &state,
                        &principal,
                        chat.is_incognito,
                        safety,
                        &input.masked,
                        session_id,
                        route.policy_version,
                        control.stream_handle.clone(),
                    )
                });
                let watch = AnswerWatch {
                    cancel: control.stream.clone(),
                    stop: control.stop.clone(),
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
                truncated = turn.truncated;
                prism_draft_ordinals = turn.prism_draft_ordinals;
                output_tally = turn.pii_output;
                answer = turn.answer;
                memory = turn.memory;
                let tool_loop_rev =
                    agents_prompts::prompt(agents_prompts::PromptId::ToolLoop).provenance();
                prompt_revs = Some(match &chat.prompt_revs {
                    Some(base) => format!("{base} {tool_loop_rev}"),
                    None => tool_loop_rev,
                });
                if turn.storyboard_completion
                    && let Some(revs) = &mut prompt_revs
                {
                    revs.push(' ');
                    revs.push_str(
                        &agents_prompts::prompt(
                            agents_prompts::PromptId::PrismMotionStoryboardComplete,
                        )
                        .provenance(),
                    );
                }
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
                let (echo, echo_answer, echo_tally) = OutputGuard::whole(&policy, &raw_echo);
                if !echo.is_empty() {
                    emitter
                        .emit(StreamEventKind::MessageDelta { text: echo.clone() })
                        .await;
                }
                output_tally = echo_tally;
                answer = echo_answer;
                echo
            }
        }
    };

    // The final check on the whole answer, awaited before the message is persisted: an answer the
    // safety model refuses is never stored as active and never reaches the next turn's history.
    // A stopped turn waits for it too; only an answer without any text has nothing to judge.
    if let Some(guard) = answer_guard.take()
        && !(control.stop.is_cancelled() && reply.is_empty())
    {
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
    emitter.emit_outcome(&answer).await;

    // The other engine ran beside this turn; its result is collected only now, after every token
    // has been emitted and the route is fixed, so it cannot reach the user's path (§5.1).
    // A stopped turn does not wait for it.
    let comparison = route.comparison.take();
    if !control.stop.is_cancelled() {
        route.shadow = collect_comparison(comparison, comparison_budget(&state)).await;
    }

    // Built before the turn is stored, so the stored status and the last frame cannot disagree.
    // The row keeps the sources as they were found; the reader gets what they may still read.
    let citations = if chat.is_incognito {
        Ok(Vec::new())
    } else {
        settled_for_display(&state, &principal.actor(), &chat.citations)
            .await
            .iter()
            .map(serde_json::to_value)
            .collect()
    };
    failed = failed || citations.is_err();
    let stored = store_turn(
        &state,
        &principal,
        RunKey { session_id, run_id },
        &TurnRecord {
            user_text: &safe_user_text,
            masked_prompt: &input.masked,
            reply: &reply,
            answer: &answer,
            memory: &memory,
            chat: &chat,
            route: &route,
            checked,
            model: &model,
            provider_family,
            input_tokens,
            output_tokens,
            failed,
            truncated,
            prism_draft_ordinals: &prism_draft_ordinals,
            record_usage,
            input_blocked,
            prompt_revs: prompt_revs.as_deref(),
        },
    )
    .await;
    let Ok(stored) = stored else {
        // The supervisor ends the run: it also knows what to do when the row cannot be written.
        return;
    };
    // Validation and the one automatic repair run after the turn committed, in a detached
    // pass: spawning it neither holds a transaction nor delays the terminal frame below.
    // Incognito turns saved no artifacts, so their checks list is empty by construction.
    let pending_prism_checks = stored.pending_prism_checks.clone();
    if !pending_prism_checks.is_empty() {
        tokio::spawn(crate::routes_prisms_billing::prism_repair::run_checks(
            state.clone(),
            principal,
            pending_prism_checks,
            Arc::clone(&policy),
        ));
    }
    for (prism_id, version) in stored.pending_motion_versions.clone() {
        let state = state.clone();
        let tenant = principal.tenant_id.as_uuid();
        tokio::spawn(async move {
            crate::routes_prisms_billing::prism_motion_post::after_motion_version_saved(
                &state, tenant, prism_id, version,
            )
            .await;
        });
    }
    if let Some(job_id) = stored.extraction_job
        && should_spawn_memory_synthesis(&state, &safe_user_text)
    {
        tokio::spawn(process_memory_extraction_job(
            state.clone(),
            principal,
            job_id,
        ));
    }
    if let Ok(citations) = citations
        && !citations.is_empty()
        && stored.assistant_message_id.is_some()
    {
        emitter.emit(StreamEventKind::Citations { citations }).await;
    }
    let user_message_id = Some(stored.user_message_id);
    let assistant_message_id = stored.assistant_message_id;
    // A cut-off partial is its own ending; a withdrawn one already ended with its retract frame.
    let cut_off =
        truncated && stored.status == RunStatus::Completed && answer.retraction_reason().is_none();
    emitter
        .emit(if cut_off {
            StreamEventKind::RunTruncated {
                user_message_id,
                assistant_message_id,
            }
        } else {
            match stored.status {
                RunStatus::Completed => StreamEventKind::RunCompleted {
                    user_message_id,
                    assistant_message_id,
                    model: (!model.is_empty()).then_some(model),
                },
                RunStatus::Cancelled => StreamEventKind::RunCancelled {
                    user_message_id,
                    assistant_message_id,
                },
                RunStatus::Failed | RunStatus::Running => StreamEventKind::RunFailed {
                    reason: "model or persistence failure".to_owned(),
                },
            }
        })
        .await;
}
