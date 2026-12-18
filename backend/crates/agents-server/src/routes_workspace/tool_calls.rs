//! One model tool call inside the agentic loop: which backend runs it, its budget, and what a Stop
//! does to it.
//!
//! A read or a database write is simply dropped when the person stops the turn. A call that leaves
//! for an MCP server or a pipeline may already have had its effect, so it keeps running on a task of
//! its own (see [`super::tool_detached`]); only the turn stops waiting for it.

use std::future::Future;

use agents_auth::sessions::{ActorRef, Principal};
use agents_llm::client::Cancel;
use serde_json::{Value, json};
use uuid::Uuid;

use super::common::ChatCitationDto;
use super::kb_tool_output::ToolExecOutput;
use super::kb_tools::{AgenticLoopContext, MAX_KB_TOOL_CALLS, execute_kb_tool, is_kb_tool};
use super::memory_stage::StagedMemory;
use super::memory_tools::{execute_memory_tool, is_memory_tool};
use super::tool_call_masking::mask_input_json;
use super::tool_detached::{ToolAudit, mcp_call, pipeline_call, run_detached};
use crate::AppState;
use crate::routes_image_generation::tools::{execute_image_tool, is_image_tool};

pub(super) const MAX_TOTAL_TOOL_CALLS: usize = 8;

/// Tool calls this turn has already spent.
#[derive(Debug, Default)]
pub(super) struct ToolBudget {
    pub kb: usize,
    pub total: usize,
}

/// What one call produced, and how the client should name it. Its telemetry row is already written,
/// or will be by the task the call still runs on.
pub(super) struct ToolRun {
    pub exec: ToolExecOutput,
    pub canonical_name: String,
    pub approval_request: Option<Value>,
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

#[allow(clippy::too_many_arguments, reason = "one argument per loop input")]
pub(super) async fn run_tool_call(
    state: &AppState,
    actor: &ActorRef,
    ctx: &AgenticLoopContext<'_>,
    name: &str,
    args: &Value,
    budget: &mut ToolBudget,
    memory: &mut StagedMemory,
    citations: &[ChatCitationDto],
    stop: &Cancel,
) -> ToolRun {
    // Tool dispatch takes a session principal; a turn's tools run as the background one.
    let principal = Principal::background(*actor);
    let audit = ToolAudit::start(state, principal, ctx);
    let mut run = ToolRun {
        exec: tool_error("Unknown tool", "unknown_tool"),
        canonical_name: name.to_owned(),
        approval_request: None,
    };
    let mut kind = "other";
    if budget.total >= MAX_TOTAL_TOOL_CALLS {
        run.exec = budget_exhausted(
            format!("Tool budget exhausted ({MAX_TOTAL_TOOL_CALLS}/{MAX_TOTAL_TOOL_CALLS})"),
            json!({ "error": "tool_budget_exhausted" }),
        );
    } else if is_kb_tool(name) {
        kind = "kb";
        if budget.kb >= MAX_KB_TOOL_CALLS {
            run.exec = budget_exhausted(
                format!("KB tool budget exhausted ({MAX_KB_TOOL_CALLS}/{MAX_KB_TOOL_CALLS})"),
                json!({ "error": "kb_tool_budget_exhausted", "maxCalls": MAX_KB_TOOL_CALLS }),
            );
        } else {
            budget.kb = budget.kb.saturating_add(1);
            budget.total = budget.total.saturating_add(1);
            let call = execute_kb_tool(state, actor, ctx.kb_scope, name, args, citations);
            run.exec = unless_stopped(stop, call).await.unwrap_or_else(stopped);
        }
    } else if is_memory_tool(name)
        && let Some(policy) = ctx.memory_policy
    {
        kind = "memory";
        budget.total = budget.total.saturating_add(1);
        let session = ctx.session_id.unwrap_or_else(Uuid::nil);
        let call = execute_memory_tool(state, &principal, policy, session, memory, name, args);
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
    } else if is_image_tool(name) {
        kind = "image";
        budget.total = budget.total.saturating_add(1);
        let call = execute_image_tool(state, actor, ctx.session_id, name, args);
        run.exec = unless_stopped(stop, call).await.unwrap_or_else(stopped);
    } else if crate::routes_assets::search::is_asset_tool(name) {
        kind = "asset";
        budget.total = budget.total.saturating_add(1);
        let call = crate::routes_assets::search::execute_search_assets_tool(
            state,
            actor,
            ctx.session_id,
            ctx.run_id,
            args,
        );
        run.exec = match unless_stopped(stop, call).await {
            Some(mut out) => {
                if let Some(rules) = ctx.policy {
                    mask_input_json(rules, &mut out.payload);
                }
                out
            }
            None => stopped(),
        };
    } else if let Some(tool) = ctx.mcp_tools.iter().find(|tool| tool.alias_name == name) {
        run.canonical_name = tool.tool_name.clone();
        budget.total = budget.total.saturating_add(1);
        let call = mcp_call(state.clone(), principal, tool.clone(), args.clone());
        let end = run_detached(stop, audit, "mcp", run.canonical_name.clone(), call).await;
        (run.exec, run.approval_request) =
            end.map_or_else(|| (stopped(), None), |end| (end.exec, end.approval_request));
        return run;
    } else if let Some(pipeline) = ctx.bound_pipelines.iter().find(|p| p.alias_name == name) {
        run.canonical_name = pipeline.name.clone();
        budget.total = budget.total.saturating_add(1);
        let input = args.get("input").and_then(Value::as_str).map(str::to_owned);
        let scope = ctx.kb_scope.clone();
        let known = citations.to_vec();
        let call = pipeline_call(
            state.clone(),
            principal,
            pipeline.clone(),
            scope,
            input,
            known,
        );
        let end = run_detached(stop, audit, "pipeline", run.canonical_name.clone(), call).await;
        run.exec = end.map_or_else(stopped, |end| end.exec);
        return run;
    }
    audit
        .record(kind, &run.canonical_name, run.exec.ok, false)
        .await;
    run
}
