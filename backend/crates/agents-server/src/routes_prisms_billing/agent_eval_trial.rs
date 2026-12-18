//! One eval trial: agent turn (or echo), deterministic checks, then the rubric judge, with
//! usage recorded per call. Runs outside any transaction; the runner owns scheduling, the
//! heartbeat, and the fenced finish.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use agents_auth::sessions::ActorRef;
use agents_kernel::RunId;
use agents_llm::{TokenUsage, UsageSource};
use agents_runtime::stream::StreamEventKind;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use super::agent_eval_grading::{clean_history, grade_case};
use super::agent_eval_judge::{JudgeOutcome, call_judge};
use super::agent_eval_runner::PreparedEval;
use super::agent_evals::EvalCaseRow;
use super::agent_evals_dto::{EvalHistoryTurnDto, EvalToolStatusDto, EvalTrialOutcomeDto};
use super::shared::tenant_tx_for_actor;
use crate::AppState;
use crate::routes_kb_mcp::hybrid_search::{HybridSearchOptions, hybrid_kb_search};
use crate::routes_kb_mcp::retrieval::current_scope;
use crate::routes_workspace::answer_outcome::{MODEL_REFUSAL_REASON, RunAnswer};
use crate::routes_workspace::chat_context::append_sources_to_prompt;
use crate::routes_workspace::chat_guard::{OutputGuard, mask_history_message, scan_input};
use crate::routes_workspace::chat_replies::{build_llm_request, resolve_model_for_turn};
use crate::routes_workspace::kb_tools::{AgenticLoopContext, SseEmitter, run_agentic_llm_loop};
use crate::routes_workspace::output_guard::AnswerWatch;
use crate::routes_workspace::usage::{SideUsage, UsagePurpose, record_side_usage};

pub(crate) async fn record_eval_usage(
    state: &AppState,
    actor: &ActorRef,
    agent_id: Uuid,
    provider_family: &str,
    model: &str,
    usage: TokenUsage,
) {
    let Ok(mut tx) = tenant_tx_for_actor(state, actor).await else {
        warn!("eval usage transaction unavailable");
        return;
    };
    if let Err(error) = record_side_usage(
        &mut tx,
        SideUsage {
            agent_id: Some(agent_id),
            is_incognito: false,
            provider_family,
            catalog_model: model,
            purpose: UsagePurpose::Eval,
            cost_micro_usd: 0,
        },
        usage,
    )
    .await
    {
        warn!(error = ?error, "eval usage record failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        warn!(error = ?error, "eval usage commit failed");
    }
}

pub(crate) fn tool_statuses_from_frames(
    frames: &[agents_runtime::stream::StreamEventEnvelope],
) -> Vec<EvalToolStatusDto> {
    let mut out = Vec::new();
    for frame in frames {
        if let StreamEventKind::ToolResult {
            name,
            ok,
            approval_request,
            ..
        } = &frame.kind
        {
            let status = if approval_request.is_some() {
                "approval_required"
            } else if *ok == Some(true) {
                "ok"
            } else {
                "failed"
            };
            out.push(EvalToolStatusDto {
                name: name.clone().unwrap_or_default(),
                status: status.to_owned(),
            });
        }
    }
    out
}

/// The status and reason of a trial with nothing to grade. A withdrawn answer is a result of its
/// own, also when the stream broke off after it.
fn ended_without_an_answer(
    answer: &RunAnswer,
    stream_failed: bool,
) -> Option<(&'static str, &'static str)> {
    match answer.retraction_reason() {
        Some(MODEL_REFUSAL_REASON) => Some(("failed", "The model refused to answer")),
        Some(_) => Some((
            "failed",
            "The organization's chat rules withdrew this answer",
        )),
        None if stream_failed => Some(("error", "Model stream returned an error")),
        None => None,
    }
}

#[allow(clippy::too_many_arguments, reason = "one argument per trial input")]
pub(crate) async fn run_trial(
    state: &AppState,
    actor: &ActorRef,
    agent_id: Uuid,
    prepared: &PreparedEval,
    case: &EvalCaseRow,
    loop_ran: &AtomicBool,
    judge_ran: &AtomicBool,
    token: &CancellationToken,
) -> EvalTrialOutcomeDto {
    let started = Instant::now();
    let mut outcome = EvalTrialOutcomeDto {
        status: "passed".to_owned(),
        failure_reasons: Vec::new(),
        criteria: Vec::new(),
        tools_called: Vec::new(),
        tool_statuses: Vec::new(),
        reply_preview: String::new(),
        elapsed_ms: 0,
    };
    let finish = |outcome: &mut EvalTrialOutcomeDto, started: Instant| {
        outcome.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        outcome.clone()
    };
    if token.is_cancelled() {
        outcome.status = "error".to_owned();
        outcome
            .failure_reasons
            .push("worker_interrupted".to_owned());
        return finish(&mut outcome, started);
    }
    let policy = prepared.policy.as_ref();
    let masked = |text: &str| mask_history_message(policy, "user", text);
    let question = scan_input(policy, &case.prompt);
    if question.blocked {
        outcome.status = "failed".to_owned();
        outcome
            .failure_reasons
            .push("The organization's chat rules blocked this prompt".to_owned());
        return finish(&mut outcome, started);
    }
    // Masked once here, so the agent and the judge read the same transcript.
    let history: Vec<EvalHistoryTurnDto> = match clean_history(&case.history.0) {
        Ok(history) => history
            .into_iter()
            .map(|turn| EvalHistoryTurnDto {
                content: mask_history_message(policy, &turn.role, &turn.content),
                role: turn.role,
            })
            .collect(),
        Err(()) => {
            outcome.status = "error".to_owned();
            outcome
                .failure_reasons
                .push("Case history is invalid".to_owned());
            return finish(&mut outcome, started);
        }
    };

    let mut prompt_for_case = prepared.base_prompt.clone();
    // The scope was worked out when the whole run started; this trial may be minutes later.
    let kb_scope = current_scope(state, actor, &prepared.kb_scope)
        .await
        .unwrap_or_default();
    let initial_citations = if !kb_scope.is_empty() {
        let query: String = question.masked.trim().chars().take(1000).collect();
        if let Ok(search) = hybrid_kb_search(
            state,
            actor,
            &kb_scope,
            &HybridSearchOptions {
                query,
                limit: 5,
                ..HybridSearchOptions::default()
            },
        )
        .await
        {
            append_sources_to_prompt(&mut prompt_for_case, &search.hits, prepared.cite_sources);
            if prepared.cite_sources {
                search.hits
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let model = resolve_model_for_turn(state, Some(prepared.model_id.as_str()), false);
    let history_pairs: Vec<(String, String)> = history
        .iter()
        .map(|turn| (turn.role.clone(), turn.content.clone()))
        .collect();
    let eval_run_id = RunId::new();
    let (reply, answer, tools_called, failed, tool_statuses) = match build_llm_request(
        state,
        &question.masked,
        &model,
        &prompt_for_case,
        &history_pairs,
        &prepared.tools,
        &[],
        Some(policy),
    ) {
        Some((client, llm_request, provider_family)) => {
            loop_ran.store(true, Ordering::Relaxed);
            // Nobody reads an eval's stream, so its frames must not queue up anywhere.
            let (tx, rx) = mpsc::unbounded_channel();
            drop(rx);
            let mut emitter = SseEmitter::new(eval_run_id, tx);
            let loop_ctx = AgenticLoopContext {
                kb_scope: &prepared.kb_scope,
                allow_storyboard_completion: false,
                mcp_tools: &prepared.mcp_tools,
                bound_pipelines: &prepared.bound_pipelines,
                memory_policy: None,
                session_id: None,
                cite_sources: prepared.cite_sources,
                record_telemetry: false,
                agent_id: Some(agent_id),
                agent_version_id: None,
                run_id: eval_run_id.as_uuid(),
                policy: Some(policy),
            };
            let turn = run_agentic_llm_loop(
                state,
                actor,
                &client,
                llm_request,
                &loop_ctx,
                initial_citations,
                &mut emitter,
                AnswerWatch::off(),
            )
            .await;
            let statuses = tool_statuses_from_frames(&emitter.frames);
            if turn.input_tokens > 0 || turn.output_tokens > 0 {
                record_eval_usage(
                    state,
                    actor,
                    agent_id,
                    provider_family,
                    &model,
                    TokenUsage {
                        input_tokens: turn.input_tokens,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        output_tokens: turn.output_tokens,
                        reasoning_tokens: 0,
                        source: UsageSource::Provider,
                    },
                )
                .await;
            }
            (
                turn.reply,
                turn.answer,
                turn.tools_called,
                turn.failed,
                statuses,
            )
        }
        None => {
            let marker = if initial_citations.is_empty() {
                ""
            } else {
                " [1]"
            };
            let (reply, answer, _) =
                OutputGuard::whole(policy, &format!("Echo: {}{marker}", question.masked));
            (reply, answer, Vec::new(), false, Vec::new())
        }
    };
    let reply = answer.persisted_content(&reply);
    outcome.reply_preview = reply.chars().take(280).collect();
    outcome.tools_called = tools_called.clone();
    outcome.tool_statuses = tool_statuses;

    if let Some((status, reason)) = ended_without_an_answer(&answer, failed) {
        outcome.status = status.to_owned();
        outcome.failure_reasons.push(reason.to_owned());
        return finish(&mut outcome, started);
    }

    let deterministic = grade_case(
        &case.expected_contains.0,
        &case.forbidden_contains.0,
        &case.expected_tools.0,
        &reply,
        &tools_called,
    );
    if !deterministic.is_empty() {
        outcome.status = "failed".to_owned();
        outcome.failure_reasons = deterministic;
        return finish(&mut outcome, started);
    }

    if !case.criteria.0.is_empty() {
        judge_ran.store(true, Ordering::Relaxed);
        let criteria: Vec<String> = case.criteria.0.iter().map(|text| masked(text)).collect();
        let reference = case.reference_answer.as_deref().map(masked);
        let (judge_outcome, facts) = call_judge(
            state,
            &criteria,
            &question.masked,
            &history,
            &reply,
            &tools_called,
            reference.as_deref(),
        )
        .await;
        if let Some(usage) = facts.usage {
            record_eval_usage(
                state,
                actor,
                agent_id,
                facts.provider_family,
                &facts.model,
                usage,
            )
            .await;
        }
        match judge_outcome {
            JudgeOutcome::Verdicts(verdicts) => {
                let unmet: Vec<String> = verdicts
                    .iter()
                    .filter(|verdict| !verdict.met)
                    .map(|verdict| {
                        if verdict.reason.trim().is_empty() {
                            format!("Criterion {} not met", verdict.index)
                        } else {
                            format!("Criterion {}: {}", verdict.index, verdict.reason)
                        }
                    })
                    .collect();
                outcome.criteria = verdicts;
                if !unmet.is_empty() {
                    outcome.status = "failed".to_owned();
                    outcome.failure_reasons = unmet;
                }
            }
            JudgeOutcome::Unavailable => {
                outcome.status = "error".to_owned();
                outcome.failure_reasons.push("judge_unavailable".to_owned());
            }
            JudgeOutcome::Invalid => {
                outcome.status = "error".to_owned();
                outcome
                    .failure_reasons
                    .push("Judge returned an invalid verdict".to_owned());
            }
        }
    }
    finish(&mut outcome, started)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_kernel::RunId;
    use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
    use serde_json::json;

    fn result_frame(name: &str, ok: bool, approval: bool) -> StreamEventEnvelope {
        let mut frame = StreamEventEnvelope {
            cursor: format!("{}:0", RunId::new()),
            seq: 0,
            kind: StreamEventKind::ToolResult {
                call_id: "call-0".to_owned(),
                name: Some(name.to_owned()),
                summary: None,
                ok: Some(ok),
                elapsed_ms: None,
                approval_request: None,
                image_proposal: None,
            },
        };
        if approval {
            frame.kind = StreamEventKind::ToolResult {
                call_id: "call-0".to_owned(),
                name: Some(name.to_owned()),
                summary: None,
                ok: Some(false),
                elapsed_ms: None,
                approval_request: Some(json!({ "requestId": "r1" })),
                image_proposal: None,
            };
        }
        frame
    }

    #[test]
    fn a_withdrawn_answer_stays_withdrawn_when_the_stream_breaks() {
        let withdrawn = RunAnswer::from_retraction(Some("pii_output".to_owned()));
        let refused = RunAnswer::from_retraction(Some(MODEL_REFUSAL_REASON.to_owned()));
        let delivered = RunAnswer::from_retraction(None);
        let status = |answer, failed| ended_without_an_answer(answer, failed).map(|end| end.0);
        assert_eq!(status(&withdrawn, true), Some("failed"));
        assert_eq!(status(&refused, true), Some("failed"));
        assert_eq!(status(&delivered, true), Some("error"));
        assert_eq!(status(&delivered, false), None);
    }

    #[test]
    fn tool_statuses_record_approval_requirement() {
        let frames = vec![
            result_frame("kb_search", true, false),
            result_frame("danger_tool", false, true),
            result_frame("broken_tool", false, false),
        ];
        let statuses = tool_statuses_from_frames(&frames);
        let got: Vec<&str> = statuses.iter().map(|s| s.status.as_str()).collect();
        assert_eq!(got, vec!["ok", "approval_required", "failed"]);
    }
}
