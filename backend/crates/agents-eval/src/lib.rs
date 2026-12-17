//! Standalone deterministic PR replay & nightly live eval CLI.
//! Never depended on by `agents-server`.

pub mod motion_render;
mod motion_render_child;
pub mod nightly;
pub mod stats;
pub mod stubs;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use agents_kernel::{RunId, TenantId};
use agents_runtime::compact::{ConversationMessage, compact_messages, memory_eligible_messages};
use agents_runtime::harness::{
    Harness, HarnessConfig, HarnessStopReason, ModelAction, Tool, ToolKind,
};
use agents_runtime::stream::{InMemoryStreamLog, ReplayResult, StreamEventKind};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Barrier, watch};
use tokio::time::Instant;

use stubs::{RecordingBilling, ScriptedModel, StubBehavior, StubTool, tool_call};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaySummary {
    pub scenario_count: usize,
    pub passed: usize,
    pub failed: usize,
    pub scenarios: Vec<ScenarioResult>,
}

pub(crate) fn check(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned())
    }
}

pub(crate) fn report(name: &str, outcome: Result<String, String>) -> ScenarioResult {
    match outcome {
        Ok(detail) => ScenarioResult {
            name: name.to_owned(),
            passed: true,
            detail,
        },
        Err(detail) => ScenarioResult {
            name: name.to_owned(),
            passed: false,
            detail,
        },
    }
}

/// Runs all six deterministic replay scenarios directly through the production
/// harness with scripted stubs. No network, no model spend, no database.
#[must_use]
pub async fn run_pr_replay_suite() -> ReplaySummary {
    let scenarios = vec![
        report("multi_step_and_billing", scenario_multi_step().await),
        report("cancellation_mid_tool", scenario_cancellation().await),
        report("doom_spiral", scenario_doom_spiral().await),
        report("step_budget_synthesis", scenario_step_budget().await),
        report("stream_replay", scenario_stream_replay().await),
        report("safe_compaction", scenario_safe_compaction().await),
    ];
    let passed = scenarios.iter().filter(|scenario| scenario.passed).count();
    ReplaySummary {
        scenario_count: scenarios.len(),
        passed,
        failed: scenarios.len().saturating_sub(passed),
        scenarios,
    }
}

pub(crate) async fn scenario_multi_step() -> Result<String, String> {
    let tenant = TenantId::new();
    let run = RunId::new();
    let barrier = Arc::new(Barrier::new(2));
    let side_effects = Arc::new(AtomicUsize::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(StubTool::new(
            "read_a",
            ToolKind::ReadOnly,
            StubBehavior::Barrier(Arc::clone(&barrier)),
        )),
        Arc::new(StubTool::new(
            "read_b",
            ToolKind::ReadOnly,
            StubBehavior::Barrier(barrier),
        )),
        Arc::new(StubTool::new(
            "write",
            ToolKind::SideEffect,
            StubBehavior::Count(Arc::clone(&side_effects)),
        )),
    ];
    let model = ScriptedModel::new(vec![
        ModelAction::ToolCalls(vec![
            tool_call("read_a", serde_json::json!({})),
            tool_call("read_b", serde_json::json!({})),
            tool_call("write", serde_json::json!({ "value": 1 })),
        ]),
        ModelAction::Final("all done".to_owned()),
    ]);
    let model_view = model.clone();
    let billing = RecordingBilling::allowing();
    let billing_view = billing.clone();
    let harness = Harness::new(model, billing, tools, HarnessConfig::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = harness
        .run(
            tenant,
            run,
            cancel_rx,
            vec![ConversationMessage::User {
                content: "go".to_owned(),
            }],
        )
        .await;

    check(
        result.stop_reason == HarnessStopReason::Completed,
        "expected graceful completion",
    )?;
    check(result.final_text == "all done", "expected final synthesis")?;
    check(
        result.tool_calls_executed == 3,
        "expected all three tools to execute",
    )?;
    check(
        result.tool_calls_cancelled == 0,
        "no tool should be cancelled",
    )?;
    check(
        billing_view.reservations() == 2 && result.billing_reservations == 2,
        "billing must reserve once per model attempt",
    )?;
    check(
        side_effects.load(Ordering::SeqCst) == 1,
        "side-effecting tool must run exactly once",
    )?;
    let expected_id = format!("{run}:1:0");
    check(
        result.transcript.iter().any(
            |message| matches!(message, ConversationMessage::ToolCall { call_id, .. } if *call_id == expected_id),
        ),
        "tool calls must use durable {run_id}:{step}:{idx} ids",
    )?;
    check(
        model_view.call_count() == 2,
        "expected exactly two model attempts",
    )?;
    Ok("3 tools, 2 reservations, durable ids, parallel reads + one serial write".to_owned())
}

pub(crate) async fn scenario_cancellation() -> Result<String, String> {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubTool::new(
        "slow",
        ToolKind::ReadOnly,
        StubBehavior::Slow(Duration::from_secs(10)),
    ))];
    let model = ScriptedModel::new(vec![ModelAction::ToolCalls(vec![tool_call(
        "slow",
        serde_json::json!({}),
    )])]);
    let harness = Arc::new(Harness::new(
        model,
        RecordingBilling::allowing(),
        tools,
        HarnessConfig {
            tool_timeout_ms: 15_000,
            ..HarnessConfig::default()
        },
    ));
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let tenant = TenantId::new();
    let run = RunId::new();
    let task = tokio::spawn(async move { harness.run(tenant, run, cancel_rx, Vec::new()).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = cancel_tx.send(true);
    let started = Instant::now();
    let result = task
        .await
        .map_err(|error| format!("harness task failed: {error}"))?;

    check(
        result.stop_reason == HarnessStopReason::Cancelled,
        "cancellation must stop the harness",
    )?;
    check(
        result.tool_calls_cancelled == 1,
        "the in-flight tool must be cancelled",
    )?;
    check(
        started.elapsed() < Duration::from_millis(1_000),
        "cancellation must not wait for the 10s tool",
    )?;
    Ok(format!(
        "cancelled in {}ms instead of 10s",
        started.elapsed().as_millis()
    ))
}

pub(crate) async fn scenario_doom_spiral() -> Result<String, String> {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubTool::new(
        "failing",
        ToolKind::ReadOnly,
        StubBehavior::Fail("same error"),
    ))];
    let calls = vec![
        ModelAction::ToolCalls(vec![tool_call(
            "failing",
            serde_json::json!({ "same": true }),
        )]);
        8
    ];
    let model = ScriptedModel::new(calls);
    let model_view = model.clone();
    let harness = Harness::new(
        model,
        RecordingBilling::allowing(),
        tools,
        HarnessConfig::default(),
    );
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = harness
        .run(TenantId::new(), RunId::new(), cancel_rx, Vec::new())
        .await;

    let repeats = match result.stop_reason {
        HarnessStopReason::DoomSpiralDetected { repeats, .. } => repeats,
        other => return Err(format!("expected doom spiral, got {other:?}")),
    };
    check(repeats >= 3, "doom spiral threshold must be reached")?;
    check(
        result.tool_calls_executed == 2,
        "the third identical call must be halted before execution",
    )?;
    check(
        model_view.call_count() == 3,
        "no fourth model turn after detection",
    )?;
    Ok(format!("halted on repeat #{repeats} after 2 executions"))
}

pub(crate) async fn scenario_step_budget() -> Result<String, String> {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubTool::new(
        "echo",
        ToolKind::ReadOnly,
        StubBehavior::Echo,
    ))];
    let calls = vec![
        ModelAction::ToolCalls(vec![tool_call("echo", serde_json::json!({"n": 1}))]),
        ModelAction::ToolCalls(vec![tool_call("echo", serde_json::json!({"n": 2}))]),
    ];
    let model = ScriptedModel::new(calls).with_synthesis("synthesized after budget");
    let model_view = model.clone();
    let billing = RecordingBilling::allowing();
    let billing_view = billing.clone();
    let harness = Harness::new(
        model,
        billing,
        tools,
        HarnessConfig {
            max_steps: 2,
            ..HarnessConfig::default()
        },
    );
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = harness
        .run(TenantId::new(), RunId::new(), cancel_rx, Vec::new())
        .await;

    check(
        result.stop_reason == HarnessStopReason::StepBudgetExhausted,
        "budget exit must be graceful",
    )?;
    check(
        result.final_text == "synthesized after budget",
        "final tool_choice_none synthesis turn must run",
    )?;
    check(result.tool_calls_executed == 2, "two budgeted steps only")?;
    check(
        model_view.call_count() == 2 && billing_view.reservations() == 3,
        "synthesis is an extra billed model turn with no tool calls",
    )?;
    Ok("budget hit, one tool_choice_none synthesis turn, no abrupt failure".to_owned())
}

pub(crate) async fn scenario_stream_replay() -> Result<String, String> {
    let tick = Arc::new(AtomicI64::new(0));
    let clock_tick = Arc::clone(&tick);
    let clock = move || {
        DateTime::<Utc>::UNIX_EPOCH
            .checked_add_signed(TimeDelta::seconds(clock_tick.load(Ordering::SeqCst)))
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
    };
    let mut log = InMemoryStreamLog::with_clock(2, Duration::from_secs(60), clock);
    let run = RunId::new();
    let first = log.append(run, StreamEventKind::RunStarted { prompt_revs: None });
    for _ in 0..4 {
        log.append(run, StreamEventKind::Heartbeat);
    }

    let replayed = match log.replay_after(&first.cursor) {
        Ok(ReplayResult::Events(events)) => events,
        other => return Err(format!("expected replay after disconnect, got {other:?}")),
    };
    check(replayed.len() == 4, "grace replay must not drop events")?;
    check(
        replayed.iter().all(|event| event.seq > 0 && event.seq <= 4),
        "replayed cursors must be monotonic",
    )?;

    tick.store(10, Ordering::SeqCst);
    log.append(run, StreamEventKind::Heartbeat);
    tick.store(20, Ordering::SeqCst);
    log.append(
        run,
        StreamEventKind::MessageDelta {
            text: "resumed".to_owned(),
        },
    );
    let resumed = match log.replay_after(&first.cursor) {
        Ok(ReplayResult::Events(events)) => events,
        other => return Err(format!("expected resumed replay, got {other:?}")),
    };
    check(resumed.len() == 6, "resume must cover all six events")?;

    tick.store(200, Ordering::SeqCst);
    log.append(run, StreamEventKind::completed_without_messages());
    check(
        matches!(log.replay_after(&first.cursor), Ok(ReplayResult::Gap(_))),
        "trimmed cursor must surface an explicit StreamGap",
    )?;
    Ok(format!(
        "cursor {} replayed 4 then 6 events; late reconnect gapped",
        first.cursor
    ))
}

pub(crate) async fn scenario_safe_compaction() -> Result<String, String> {
    let messages = vec![
        ConversationMessage::System {
            content: "system".to_owned(),
            memory_block: false,
        },
        ConversationMessage::System {
            content: "user memory block".to_owned(),
            memory_block: true,
        },
        ConversationMessage::User {
            content: "q1".to_owned(),
        },
        ConversationMessage::Assistant {
            content: "a1".to_owned(),
        },
        ConversationMessage::ToolCall {
            call_id: "c1".to_owned(),
            name: "search".to_owned(),
            arguments: "{}".to_owned(),
        },
        ConversationMessage::ToolResult {
            call_id: "c1".to_owned(),
            content: "r1".to_owned(),
            is_error: false,
        },
        ConversationMessage::User {
            content: "q2".to_owned(),
        },
        ConversationMessage::Assistant {
            content: "a2".to_owned(),
        },
        ConversationMessage::ToolCall {
            call_id: "c2".to_owned(),
            name: "fetch".to_owned(),
            arguments: "{}".to_owned(),
        },
        ConversationMessage::ToolResult {
            call_id: "c2".to_owned(),
            content: "r2".to_owned(),
            is_error: false,
        },
        ConversationMessage::User {
            content: "q3".to_owned(),
        },
    ];

    let compacted = compact_messages(&messages, 3);
    check(
        matches!(
            compacted.messages.first(),
            Some(ConversationMessage::System {
                memory_block: false,
                ..
            })
        ),
        "system block must never be compacted",
    )?;
    check(
        compacted.messages.iter().any(|message| {
            matches!(
                message,
                ConversationMessage::System {
                    memory_block: true,
                    ..
                }
            )
        }),
        "memory block must never be compacted",
    )?;
    check(
        compacted.messages.iter().any(|message| {
            matches!(
                message,
                ConversationMessage::CompactionSummary {
                    exclude_from_memory: true,
                    ..
                }
            )
        }),
        "summary must be tagged exclude_from_memory",
    )?;

    let mut calls = BTreeSet::new();
    let mut results = BTreeSet::new();
    for message in &compacted.messages {
        match message {
            ConversationMessage::ToolCall { call_id, .. } => {
                calls.insert(call_id.as_str());
            }
            ConversationMessage::ToolResult { call_id, .. } => {
                results.insert(call_id.as_str());
            }
            _ => {}
        }
    }
    check(calls == results, "compaction must not orphan tool pairs")?;

    let eligible = memory_eligible_messages(&compacted.messages);
    check(
        eligible.iter().all(|message| {
            matches!(
                message,
                ConversationMessage::User { .. } | ConversationMessage::Assistant { .. }
            )
        }),
        "compaction summaries must never feed memory",
    )?;
    Ok(format!(
        "kept {} messages, {} pairs intact, {} memory-eligible turns",
        compacted.messages.len(),
        calls.len(),
        eligible.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn full_replay_suite_passes() {
        let summary = run_pr_replay_suite().await;
        assert_eq!(summary.scenario_count, 6);
        assert_eq!(summary.failed, 0, "failures: {:?}", summary.scenarios);
        assert_eq!(summary.passed, 6);
    }

    #[tokio::test]
    async fn summary_serializes_to_concise_json() {
        let summary = run_pr_replay_suite().await;
        let json = serde_json::to_string(&summary).unwrap_or_default();
        assert!(json.contains("\"scenarioCount\":6"));
        assert!(json.contains("\"failed\":0"));
    }
}
