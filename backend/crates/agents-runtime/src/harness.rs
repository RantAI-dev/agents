//! Production tool loop: per-tool deadlines, cancellation, doom-spiral detection,
//! bounded parallelism, durable call ids and a graceful final synthesis turn.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use agents_core::step_budget::StepBudget;
use agents_kernel::{RunId, TenantId};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, watch};

use crate::compact::ConversationMessage;
use crate::{BillingError, BillingPort};

pub const DEFAULT_MAX_STEPS: u32 = 8;
pub const DEFAULT_TOOL_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;
pub const DEFAULT_DOOM_SPIRAL_THRESHOLD: usize = 3;
pub const DEFAULT_MAX_PARALLEL_READ_ONLY: usize = 4;
pub const BINARY_OUTPUT_NOTICE: &str = "[binary tool output suppressed]";

pub type BoxedFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Read-only tools may run in parallel; side-effecting tools never may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    ReadOnly,
    SideEffect,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("tool failed: {0}")]
pub struct ToolError(pub String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("model request failed: {0}")]
pub struct ModelError(pub String);

/// A typed tool the harness may dispatch. Receives the cancel watcher so it can
/// propagate cancellation to MCP `notifications/cancelled` or a sandbox kill.
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn kind(&self) -> ToolKind;
    fn execute(
        &self,
        arguments: serde_json::Value,
        cancel: watch::Receiver<bool>,
    ) -> BoxedFuture<'_, Result<Vec<u8>, ToolError>>;
}

/// What the model decided to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelAction {
    ToolCalls(Vec<ModelToolCall>),
    Final(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelToolCall {
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRequest {
    pub run_id: RunId,
    pub step: u32,
    /// Set on the single synthesis turn after the step budget is exhausted.
    pub tool_choice_none: bool,
    pub tool_names: Vec<String>,
    pub messages: Vec<ConversationMessage>,
}

pub trait ModelPort: Send + Sync {
    fn generate(
        &self,
        request: ModelRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxedFuture<'_, Result<ModelAction, ModelError>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessConfig {
    pub max_steps: u32,
    pub tool_timeout_ms: u64,
    pub max_tool_output_bytes: usize,
    pub doom_spiral_threshold: usize,
    /// Upper bound on simultaneously executing read-only tools.
    pub max_parallel_read_only: usize,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_MAX_STEPS,
            tool_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
            max_tool_output_bytes: DEFAULT_MAX_TOOL_OUTPUT_BYTES,
            doom_spiral_threshold: DEFAULT_DOOM_SPIRAL_THRESHOLD,
            max_parallel_read_only: DEFAULT_MAX_PARALLEL_READ_ONLY,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessStopReason {
    Completed,
    Cancelled,
    DoomSpiralDetected { signature: String, repeats: usize },
    StepBudgetExhausted,
    BillingBlocked(BillingError),
    ModelFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessRunResult {
    pub final_text: String,
    pub stop_reason: HarnessStopReason,
    pub steps_used: u32,
    pub tool_calls_executed: usize,
    pub tool_calls_cancelled: usize,
    pub billing_reservations: usize,
    pub transcript: Vec<ConversationMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedOutput {
    pub content: String,
    pub truncated: bool,
    pub binary: bool,
}

/// Null bytes mean binary content: replace it with a safe notice rather than
/// feeding raw bytes into the model prompt. Oversized text gets a truncation tag.
#[must_use]
pub fn sanitize_tool_output(raw: &[u8], max_bytes: usize) -> SanitizedOutput {
    if raw.contains(&0) {
        return SanitizedOutput {
            content: BINARY_OUTPUT_NOTICE.to_owned(),
            truncated: false,
            binary: true,
        };
    }
    match raw.get(..max_bytes) {
        Some(head) => SanitizedOutput {
            content: String::from_utf8_lossy(head).into_owned(),
            truncated: raw.len() > max_bytes,
            binary: false,
        },
        None => SanitizedOutput {
            content: String::from_utf8_lossy(raw).into_owned(),
            truncated: false,
            binary: false,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub call_id: String,
    pub name: String,
    pub output: SanitizedOutput,
    pub is_error: bool,
    pub cancelled: bool,
    pub timed_out: bool,
}

impl ToolOutcome {
    fn with(call_id: String, name: String, content: &str) -> Self {
        Self {
            call_id,
            name,
            output: SanitizedOutput {
                content: content.to_owned(),
                truncated: false,
                binary: false,
            },
            is_error: false,
            cancelled: false,
            timed_out: false,
        }
    }

    fn cancelled(call_id: String, name: String) -> Self {
        Self {
            is_error: false,
            cancelled: true,
            ..Self::with(call_id, name, "tool call cancelled")
        }
    }

    fn timed_out(call_id: String, name: String) -> Self {
        Self {
            is_error: true,
            timed_out: true,
            ..Self::with(call_id, name, "tool call timed out")
        }
    }

    fn error(call_id: String, name: String, message: &str) -> Self {
        Self {
            is_error: true,
            ..Self::with(call_id, name, message)
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct ToolCounters {
    executed: usize,
    cancelled: usize,
}

fn is_cancelled(receiver: &watch::Receiver<bool>) -> bool {
    *receiver.borrow()
}

fn normalize_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// Recursive canonical form so identical arguments produce one signature
/// regardless of JSON key insertion order.
fn canonical_args(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut fields: Vec<String> = map
                .iter()
                .map(|(key, nested)| format!("{key}:{}", canonical_args(nested)))
                .collect();
            fields.sort();
            format!("{{{}}}", fields.join(","))
        }
        serde_json::Value::Array(values) => {
            let items: Vec<String> = values.iter().map(canonical_args).collect();
            format!("[{}]", items.join(","))
        }
        other => other.to_string(),
    }
}

async fn execute_tool(
    tool: &dyn Tool,
    name: &str,
    call_id: String,
    arguments: serde_json::Value,
    timeout_ms: u64,
    max_bytes: usize,
    cancel: watch::Receiver<bool>,
) -> ToolOutcome {
    if is_cancelled(&cancel) {
        return ToolOutcome::cancelled(call_id, name.to_owned());
    }
    let mut cancel_watch = cancel.clone();
    let tool_future = tool.execute(arguments, cancel.clone());
    let raced = tokio::select! {
        biased;
        _ = cancel_watch.changed() => None,
        result = tokio::time::timeout(Duration::from_millis(timeout_ms), tool_future) => Some(result),
    };
    match raced {
        None => ToolOutcome::cancelled(call_id, name.to_owned()),
        Some(Err(_)) => ToolOutcome::timed_out(call_id, name.to_owned()),
        Some(Ok(Ok(raw))) => {
            let output = sanitize_tool_output(&raw, max_bytes);
            let mut outcome = ToolOutcome::with(call_id, name.to_owned(), &output.content);
            outcome.output = output;
            outcome
        }
        Some(Ok(Err(error))) => ToolOutcome::error(call_id, name.to_owned(), &error.0),
    }
}

pub struct Harness<M, B> {
    model: M,
    billing: B,
    tools: BTreeMap<String, Arc<dyn Tool>>,
    config: HarnessConfig,
}

impl<M, B> Harness<M, B>
where
    M: ModelPort,
    B: BillingPort,
{
    pub fn new(model: M, billing: B, tools: Vec<Arc<dyn Tool>>, config: HarnessConfig) -> Self {
        let mut registry = BTreeMap::new();
        for tool in tools {
            registry.insert(tool.name().to_owned(), tool);
        }
        Self {
            model,
            billing,
            tools: registry,
            config,
        }
    }

    pub const fn config(&self) -> &HarnessConfig {
        &self.config
    }

    pub async fn run(
        &self,
        tenant_id: TenantId,
        run_id: RunId,
        cancel: watch::Receiver<bool>,
        initial_messages: Vec<ConversationMessage>,
    ) -> HarnessRunResult {
        let mut messages = initial_messages;
        let mut budget = StepBudget::new(self.config.max_steps);
        let mut step: u32 = 0;
        let mut call_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut last_error: Option<(String, usize)> = None;
        let mut counters = ToolCounters::default();
        let mut billing_reservations = 0usize;
        let mut final_text = String::new();

        let names: Vec<&str> = self.tools.keys().map(String::as_str).collect();
        let tool_names = agents_core::prompt::sort_tool_names(&names);

        let stop_reason = 'harness: loop {
            if is_cancelled(&cancel) {
                break 'harness HarnessStopReason::Cancelled;
            }
            if let Err(error) = self.billing.reserve_attempt(tenant_id, run_id) {
                break 'harness HarnessStopReason::BillingBlocked(error);
            }
            billing_reservations += 1;

            let budget_exhausted = budget.remaining() == 0;
            let request = ModelRequest {
                run_id,
                step,
                tool_choice_none: budget_exhausted,
                tool_names: tool_names.clone(),
                messages: messages.clone(),
            };
            let action = match self.model.generate(request, cancel.clone()).await {
                Ok(action) => action,
                Err(error) => {
                    break 'harness HarnessStopReason::ModelFailed(error.0);
                }
            };

            match action {
                ModelAction::Final(text) => {
                    final_text = text;
                    let reason = if budget_exhausted {
                        HarnessStopReason::StepBudgetExhausted
                    } else {
                        HarnessStopReason::Completed
                    };
                    break 'harness reason;
                }
                ModelAction::ToolCalls(calls) => {
                    if budget_exhausted || !budget.consume_one() {
                        // The model ignored tool_choice_none: never start new side
                        // effects after the budget is spent.
                        final_text = "Step budget exhausted; no further tools executed.".to_owned();
                        break 'harness HarnessStopReason::StepBudgetExhausted;
                    }
                    step += 1;

                    let mut spiral: Option<String> = None;
                    for call in &calls {
                        let signature = format!(
                            "{}|{}",
                            normalize_name(&call.name),
                            canonical_args(&call.arguments)
                        );
                        let count = call_counts.entry(signature.clone()).or_insert(0);
                        *count += 1;
                        if *count >= self.config.doom_spiral_threshold {
                            spiral = Some(signature);
                            break;
                        }
                    }
                    if let Some(signature) = spiral {
                        let repeats = call_counts.get(&signature).copied().unwrap_or(0);
                        break 'harness HarnessStopReason::DoomSpiralDetected {
                            signature,
                            repeats,
                        };
                    }

                    for (idx, call) in calls.iter().enumerate() {
                        let call_id = format!("{run_id}:{step}:{idx}");
                        messages.push(ConversationMessage::ToolCall {
                            call_id,
                            name: call.name.clone(),
                            arguments: canonical_args(&call.arguments),
                        });
                    }

                    let outcomes = self
                        .execute_batch(&calls, run_id, step, &cancel, &mut counters)
                        .await;
                    for outcome in &outcomes {
                        messages.push(ConversationMessage::ToolResult {
                            call_id: outcome.call_id.clone(),
                            content: outcome.output.content.clone(),
                            is_error: outcome.is_error,
                        });
                    }

                    let batch_error = if !outcomes.is_empty() && outcomes.iter().all(|o| o.is_error)
                    {
                        outcomes
                            .first()
                            .map(|outcome| outcome.output.content.clone())
                    } else {
                        None
                    };
                    match (last_error.take(), batch_error) {
                        (Some((previous, count)), Some(current)) if previous == current => {
                            let repeats = count + 1;
                            if repeats >= self.config.doom_spiral_threshold {
                                break 'harness HarnessStopReason::DoomSpiralDetected {
                                    signature: format!("error:{current}"),
                                    repeats,
                                };
                            }
                            last_error = Some((current, repeats));
                        }
                        (_, Some(current)) => {
                            last_error = Some((current, 1));
                        }
                        _ => {}
                    }
                }
            }

            if is_cancelled(&cancel) {
                break 'harness HarnessStopReason::Cancelled;
            }
        };

        HarnessRunResult {
            final_text,
            stop_reason,
            steps_used: step,
            tool_calls_executed: counters.executed,
            tool_calls_cancelled: counters.cancelled,
            billing_reservations,
            transcript: messages,
        }
    }

    async fn execute_batch(
        &self,
        calls: &[ModelToolCall],
        run_id: RunId,
        step: u32,
        cancel: &watch::Receiver<bool>,
        counters: &mut ToolCounters,
    ) -> Vec<ToolOutcome> {
        let mut outcomes: Vec<Option<ToolOutcome>> = Vec::with_capacity(calls.len());
        for _ in 0..calls.len() {
            outcomes.push(None);
        }

        let mut read_only: Vec<usize> = Vec::new();
        let mut side_effects: Vec<usize> = Vec::new();
        for (idx, call) in calls.iter().enumerate() {
            match self.tools.get(&call.name).map(|tool| tool.kind()) {
                Some(ToolKind::ReadOnly) => read_only.push(idx),
                Some(ToolKind::SideEffect) | None => side_effects.push(idx),
            }
        }

        // Read-only tools race in a JoinSet behind a permit semaphore, so at
        // most `max_parallel_read_only` run at once. Results are re-ordered by
        // call index to preserve the model's emission order in the transcript.
        let permits = Arc::new(Semaphore::new(self.config.max_parallel_read_only.max(1)));
        let mut set = tokio::task::JoinSet::new();
        for idx in read_only {
            if let Some(call) = calls.get(idx)
                && let Some(tool) = self.tools.get(&call.name)
            {
                let tool = Arc::clone(tool);
                let arguments = call.arguments.clone();
                let name = call.name.clone();
                let call_id = format!("{run_id}:{step}:{idx}");
                let timeout_ms = self.config.tool_timeout_ms;
                let max_bytes = self.config.max_tool_output_bytes;
                let child_cancel = cancel.clone();
                let semaphore = Arc::clone(&permits);
                set.spawn(async move {
                    let _permit = semaphore.acquire().await.ok();
                    let outcome = execute_tool(
                        tool.as_ref(),
                        &name,
                        call_id,
                        arguments,
                        timeout_ms,
                        max_bytes,
                        child_cancel,
                    )
                    .await;
                    (idx, outcome)
                });
            }
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((idx, outcome)) = joined
                && let Some(slot) = outcomes.get_mut(idx)
            {
                *slot = Some(outcome);
            }
        }

        // Side-effecting tools execute strictly serially, in call order.
        for idx in side_effects {
            if is_cancelled(cancel) {
                break;
            }
            if let Some(call) = calls.get(idx)
                && let Some(tool) = self.tools.get(&call.name)
            {
                let call_id = format!("{run_id}:{step}:{idx}");
                let outcome = execute_tool(
                    tool.as_ref(),
                    &call.name,
                    call_id,
                    call.arguments.clone(),
                    self.config.tool_timeout_ms,
                    self.config.max_tool_output_bytes,
                    cancel.clone(),
                )
                .await;
                if let Some(slot) = outcomes.get_mut(idx) {
                    *slot = Some(outcome);
                }
            }
        }

        for (idx, call) in calls.iter().enumerate() {
            if !matches!(outcomes.get(idx), Some(Some(_))) {
                let call_id = format!("{run_id}:{step}:{idx}");
                let outcome = ToolOutcome::error(call_id, call.name.clone(), "unknown tool");
                if let Some(slot) = outcomes.get_mut(idx) {
                    *slot = Some(outcome);
                }
            }
        }

        for outcome in outcomes.iter().flatten() {
            if outcome.cancelled {
                counters.cancelled += 1;
            } else {
                counters.executed += 1;
            }
        }

        outcomes.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_binary_and_truncates_text() {
        let binary = sanitize_tool_output(&[1, 0, 2, 3], 16);
        assert!(binary.binary);
        assert_eq!(binary.content, BINARY_OUTPUT_NOTICE);

        let truncated = sanitize_tool_output(b"abcdefghij", 4);
        assert!(truncated.truncated);
        assert_eq!(truncated.content, "abcd");
    }

    #[test]
    fn canonical_args_are_key_order_independent() {
        let first: serde_json::Value = serde_json::json!({"b": 1, "a": [2, 3]});
        let second: serde_json::Value = serde_json::json!({"a": [2, 3], "b": 1});
        assert_eq!(canonical_args(&first), canonical_args(&second));
    }

    #[test]
    fn unknown_tool_yields_synthetic_error_with_durable_id() {
        let run_id = RunId::new();
        let outcome = ToolOutcome::error(
            format!("{run_id}:1:0"),
            "missing".to_owned(),
            "unknown tool",
        );
        assert!(outcome.call_id.ends_with(":1:0"));
        assert!(outcome.is_error);
    }
}
