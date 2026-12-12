//! One model tool call inside the agentic loop: which backend runs it, its budget, and what a Stop
//! does to it.
//!
//! A read or a database write is simply dropped when the person stops the turn. A call that leaves
//! for an MCP server or a pipeline may already have had its effect, so it keeps running on a task of
//! its own and writes its own audit rows; only the turn stops waiting for it.

use std::future::Future;

use agents_auth::sessions::{ActorRef, Principal};
use agents_kernel::ApiError;
use agents_llm::client::Cancel;
use serde_json::{Value, json};
use uuid::Uuid;

use super::kb_tool_output::ToolExecOutput;
use super::kb_tools::{AgenticLoopContext, MAX_KB_TOOL_CALLS, execute_kb_tool, is_kb_tool};
use super::mcp_dispatch::{McpDispatchOutcome, dispatch_mcp_tool};
use super::memory_tools::{execute_memory_tool, is_memory_tool};
use super::tool_call_masking::mask_input_json;
use crate::AppState;
use crate::routes_kb_mcp::pipeline_runs::run_bound_pipeline;

pub(super) const MAX_TOTAL_TOOL_CALLS: usize = 8;

/// Tool calls this turn has already spent.
#[derive(Debug, Default)]
pub(super) struct ToolBudget {
    pub kb: usize,
    pub total: usize,
}

/// What one call produced, and how telemetry and the client should name it.
pub(super) struct ToolRun {
    pub exec: ToolExecOutput,
    pub kind: &'static str,
    pub canonical_name: String,
    pub approval_request: Option<Value>,
    pub approval_required: bool,
}

/// A failed tool result with no citations; keeps every error branch one line.
pub(super) fn tool_error(summary: &str, error: &str) -> ToolExecOutput {
    ToolExecOutput {
        ok: false,
        summary: summary.to_owned(),
        payload: json!({ "error": error }),
        new_citations: Vec::new(),
    }
}

fn stopped() -> ToolExecOutput {
    tool_error("Stopped", "stopped")
}

fn budget_exhausted(summary: String, mut payload: Value) -> ToolExecOutput {
    if let Some(fields) = payload.as_object_mut() {
        fields.insert(
            "instruction".to_owned(),
            json!(agents_prompts::prompt(agents_prompts::PromptId::ToolBudget).text),
        );
    }
    ToolExecOutput {
        ok: false,
        summary,
        payload,
        new_citations: Vec::new(),
    }
}

/// The call's answer, or `None` when the person stopped the turn first; the call is then dropped.
async fn unless_stopped<T>(stop: &Cancel, call: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = stop.cancelled() => None,
        answer = call => Some(answer),
    }
}

/// Like [`unless_stopped`], for a call with outside effects: it is left to finish by itself.
async fn unless_stopped_detached<T: Send + 'static>(
    stop: &Cancel,
    call: impl Future<Output = T> + Send + 'static,
) -> Option<Result<T, tokio::task::JoinError>> {
    unless_stopped(stop, tokio::spawn(call)).await
}

#[allow(clippy::too_many_arguments, reason = "one argument per loop input")]
pub(super) async fn run_tool_call(
    state: &AppState,
    actor: &ActorRef,
    ctx: &AgenticLoopContext<'_>,
    name: &str,
    args: &Value,
    budget: &mut ToolBudget,
    citation_offset: usize,
    stop: &Cancel,
) -> ToolRun {
    // Tool dispatch takes a session principal; a turn's tools run as the background one.
    let principal = Principal::background(*actor);
    let mut run = ToolRun {
        exec: tool_error("Unknown tool", "unknown_tool"),
        kind: "other",
        canonical_name: name.to_owned(),
        approval_request: None,
        approval_required: false,
    };
    if budget.total >= MAX_TOTAL_TOOL_CALLS {
        run.exec = budget_exhausted(
            format!("Tool budget exhausted ({MAX_TOTAL_TOOL_CALLS}/{MAX_TOTAL_TOOL_CALLS})"),
            json!({ "error": "tool_budget_exhausted" }),
        );
    } else if is_kb_tool(name) {
        run.kind = "kb";
        if budget.kb >= MAX_KB_TOOL_CALLS {
            run.exec = budget_exhausted(
                format!("KB tool budget exhausted ({MAX_KB_TOOL_CALLS}/{MAX_KB_TOOL_CALLS})"),
                json!({ "error": "kb_tool_budget_exhausted", "maxCalls": MAX_KB_TOOL_CALLS }),
            );
        } else {
            budget.kb = budget.kb.saturating_add(1);
            budget.total = budget.total.saturating_add(1);
            let call = execute_kb_tool(state, actor, ctx.kb_scope, name, args, citation_offset);
            run.exec = unless_stopped(stop, call).await.unwrap_or_else(stopped);
        }
    } else if is_memory_tool(name)
        && let Some(policy) = ctx.memory_policy
    {
        run.kind = "memory";
        budget.total = budget.total.saturating_add(1);
        let session = ctx.session_id.unwrap_or_else(Uuid::nil);
        let call = execute_memory_tool(state, &principal, policy, session, name, args);
        run.exec = match unless_stopped(stop, call).await {
            Some(mut out) => {
                // Cards and past chats keep what was typed; the model gets the masked copy.
                if let Some(rules) = ctx.policy {
                    mask_input_json(rules, &mut out.payload);
                }
                ToolExecOutput {
                    ok: out.ok,
                    summary: out.summary,
                    payload: out.payload,
                    new_citations: Vec::new(),
                }
            }
            None => stopped(),
        };
    } else if let Some(tool) = ctx.mcp_tools.iter().find(|tool| tool.alias_name == name) {
        run.kind = "mcp";
        run.canonical_name = tool.tool_name.clone();
        budget.total = budget.total.saturating_add(1);
        let (state, tool, args) = (state.clone(), tool.clone(), args.clone());
        let call = async move { dispatch_mcp_tool(&state, &principal, &tool, &args).await };
        match unless_stopped_detached(stop, call).await {
            Some(Ok(McpDispatchOutcome::Executed {
                ok,
                summary,
                payload,
            })) => {
                run.exec = ToolExecOutput {
                    ok,
                    summary,
                    payload,
                    new_citations: Vec::new(),
                };
            }
            Some(Ok(McpDispatchOutcome::ApprovalRequired {
                summary,
                approval_request,
                payload,
            })) => {
                run.approval_required = true;
                run.approval_request = Some(approval_request);
                run.exec = ToolExecOutput {
                    ok: false,
                    summary,
                    payload,
                    new_citations: Vec::new(),
                };
            }
            Some(Err(_)) => run.exec = tool_error("Tool call failed", "mcp_call_failed"),
            None => run.exec = stopped(),
        }
    } else if let Some(pipeline) = ctx.bound_pipelines.iter().find(|p| p.alias_name == name) {
        run.kind = "pipeline";
        run.canonical_name = pipeline.name.clone();
        budget.total = budget.total.saturating_add(1);
        let (state, scope) = (state.clone(), ctx.kb_scope.clone());
        let pipeline_id = pipeline.pipeline_id;
        let input = args.get("input").and_then(Value::as_str).map(str::to_owned);
        let call = async move {
            let outcome: Result<(bool, String, Value), ApiError> = run_bound_pipeline(
                &state,
                &principal,
                pipeline_id,
                input.as_deref(),
                Some(&scope),
            )
            .await;
            outcome
        };
        run.exec = match unless_stopped_detached(stop, call).await {
            Some(Ok(Ok((ok, summary, payload)))) => ToolExecOutput {
                ok,
                summary,
                payload,
                new_citations: Vec::new(),
            },
            Some(_) => tool_error(
                &format!("Pipeline '{}' failed", pipeline.name),
                "pipeline_execution_failed",
            ),
            None => stopped(),
        };
    }
    run
}
