//! Tool calls with outside effects: an MCP server or a pipeline.
//!
//! Such a call runs on a task of its own, which the turn may stop waiting for but never ends. The
//! task, not the turn, knows how the call came out, so the task writes its telemetry row. A call that
//! ends up waiting for an approval after the turn is gone has nobody to ask, so that approval is
//! withdrawn.

use std::future::Future;
use std::time::Instant;

use agents_auth::sessions::Principal;
use agents_kernel::RunId;
use agents_llm::client::Cancel;
use serde_json::Value;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::common::ChatCitationDto;
use super::kb_citations::number_pipeline;
use super::kb_tool_output::ToolExecOutput;
use super::kb_tools::AgenticLoopContext;
use super::mcp_dispatch::{
    AuthorizedBoundPipeline, AuthorizedMcpTool, McpDispatchOutcome, dispatch_mcp_tool,
    record_tool_event,
};
use super::run_store::{RunKey, RunStatus, state_of};
use super::tool_calls::tool_error;
use crate::AppState;
use crate::routes_kb_mcp::mcp_invocations::{AbandonedRequest, withdraw_pending};
use crate::routes_kb_mcp::pipeline_runs::{
    BoundPipelineRun, abandon_bound_run, run_bound_pipeline,
};
use crate::routes_kb_mcp::retrieval::AuthorizedKbScope;

/// Everything one call's telemetry row needs, held by whoever sees the call end.
pub(super) struct ToolAudit {
    state: AppState,
    principal: Principal,
    enabled: bool,
    agent_id: Option<Uuid>,
    agent_version_id: Option<Uuid>,
    run_id: Uuid,
    /// `None` for an agent preview or an eval: no chat run, so no Stop either.
    session_id: Option<Uuid>,
    started: Instant,
}

impl ToolAudit {
    pub(super) fn start(
        state: &AppState,
        principal: Principal,
        ctx: &AgenticLoopContext<'_>,
    ) -> Self {
        Self {
            state: state.clone(),
            principal,
            enabled: ctx.record_telemetry,
            agent_id: ctx.agent_id,
            agent_version_id: ctx.agent_version_id,
            run_id: ctx.run_id,
            session_id: ctx.session_id,
            started: Instant::now(),
        }
    }

    pub(super) async fn record(&self, kind: &str, name: &str, ok: bool, approval_required: bool) {
        if !self.enabled {
            return;
        }
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(0);
        record_tool_event(
            &self.state,
            &self.principal,
            self.agent_id,
            self.agent_version_id,
            self.run_id,
            kind,
            name,
            ok,
            approval_required,
            elapsed_ms,
        )
        .await;
    }

    /// Whether the run has already ended or lost its chat, which the turn may not have noticed yet.
    async fn run_is_over(&self) -> bool {
        let Some(session_id) = self.session_id else {
            return false;
        };
        let key = RunKey {
            session_id,
            run_id: RunId::from_uuid(self.run_id),
        };
        state_of(&self.state, &self.principal, key)
            .await
            .is_ok_and(|run| run.is_none_or(|run| run.status != RunStatus::Running))
    }

    async fn withdraw(&self, waiting: Waiting) {
        let (state, principal) = (&self.state, &self.principal);
        let withdrawn = match waiting {
            Waiting::Request(id) => {
                withdraw_pending(state, principal, AbandonedRequest::Invocation(id)).await
            }
            Waiting::Pipeline(run_id) => abandon_bound_run(state, principal, run_id).await,
        };
        if withdrawn.is_err() {
            tracing::warn!("an approval left by a stopped turn was not withdrawn");
        }
    }
}

/// What waits for a person after the call returned.
#[derive(Clone, Copy)]
enum Waiting {
    Request(Uuid),
    Pipeline(Uuid),
}

pub(super) struct CallEnd {
    pub exec: ToolExecOutput,
    pub approval_request: Option<Value>,
    waiting: Option<Waiting>,
}

impl CallEnd {
    fn without_approval(exec: ToolExecOutput) -> Self {
        Self {
            exec,
            approval_request: None,
            waiting: None,
        }
    }
}

/// Runs the call to its end, whatever the turn does. `None` means the turn was stopped first.
pub(super) async fn run_detached(
    stop: &Cancel,
    audit: ToolAudit,
    kind: &'static str,
    name: String,
    call: impl Future<Output = CallEnd> + Send + 'static,
) -> Option<CallEnd> {
    let (tx, mut rx) = oneshot::channel();
    tokio::spawn(async move {
        // On a task of its own, so that a panic is recorded like any other failure.
        let end = tokio::spawn(call).await.unwrap_or_else(|_| {
            CallEnd::without_approval(tool_error("Tool call failed", "tool_call_failed"))
        });
        let waiting = end.waiting;
        audit
            .record(kind, &name, end.exec.ok, waiting.is_some())
            .await;
        if let Some(waiting) = waiting
            && audit.run_is_over().await
        {
            audit.withdraw(waiting).await;
            return;
        }
        // Whoever takes the answer out of the channel shows it. If nobody can any more, the approval
        // goes too.
        if tx.send(end).is_err()
            && let Some(waiting) = waiting
        {
            audit.withdraw(waiting).await;
        }
    });
    tokio::select! {
        biased;
        end = &mut rx => end.ok(),
        () = stop.cancelled() => {
            // Closing first: an answer is either in the channel now or will never be.
            rx.close();
            rx.try_recv().ok()
        }
    }
}

pub(super) async fn mcp_call(
    state: AppState,
    principal: Principal,
    tool: AuthorizedMcpTool,
    args: Value,
) -> CallEnd {
    match dispatch_mcp_tool(&state, &principal, &tool, &args).await {
        McpDispatchOutcome::Executed {
            ok,
            summary,
            payload,
        } => CallEnd::without_approval(ToolExecOutput {
            ok,
            summary,
            payload,
            new_citations: Vec::new(),
        }),
        McpDispatchOutcome::ApprovalRequired {
            invocation_id,
            summary,
            approval_request,
            payload,
        } => CallEnd {
            exec: ToolExecOutput {
                ok: false,
                summary,
                payload,
                new_citations: Vec::new(),
            },
            approval_request: Some(approval_request),
            waiting: Some(Waiting::Request(invocation_id)),
        },
    }
}

pub(super) async fn pipeline_call(
    state: AppState,
    principal: Principal,
    pipeline: AuthorizedBoundPipeline,
    scope: AuthorizedKbScope,
    input: Option<String>,
    citations: Vec<ChatCitationDto>,
) -> CallEnd {
    let run = run_bound_pipeline(
        &state,
        &principal,
        pipeline.pipeline_id,
        input.as_deref(),
        Some(&scope),
    )
    .await;
    match run {
        Ok(BoundPipelineRun {
            run_id,
            ok,
            awaiting_approval,
            summary,
            mut payload,
            cites,
        }) => {
            let new_citations = number_pipeline(&citations, &mut payload, &cites);
            CallEnd {
                exec: ToolExecOutput {
                    ok,
                    summary,
                    payload,
                    new_citations,
                },
                approval_request: None,
                waiting: awaiting_approval.then_some(Waiting::Pipeline(run_id)),
            }
        }
        Err(_) => CallEnd::without_approval(tool_error(
            &format!("Pipeline '{}' failed", pipeline.name),
            "pipeline_execution_failed",
        )),
    }
}
