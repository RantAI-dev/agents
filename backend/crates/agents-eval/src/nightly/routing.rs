//! Auto-Agent routing and production harness scenarios (15).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use agents_kernel::{AgentId, RunId, TenantId};
use agents_runtime::compact::ConversationMessage;
use agents_runtime::harness::{
    BoxedFuture, Harness, HarnessConfig, HarnessStopReason, ModelAction, Tool, ToolError, ToolKind,
};
use agents_runtime::routing::{AgentCard, RouteDecision, RoutingConfig, route};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::ScenarioResult;
use crate::stubs::{RecordingBilling, ScriptedModel, StubBehavior, StubTool, tool_call};

fn cards() -> (AgentId, AgentId, AgentId, Vec<AgentCard>) {
    let default_id = AgentId::new();
    let billing_id = AgentId::new();
    let support_id = AgentId::new();
    let cards = vec![
        AgentCard {
            agent_id: billing_id,
            name: "BillingAgent".to_owned(),
            description: "handles invoices refunds payments".to_owned(),
            tags: vec!["billing".to_owned(), "payments".to_owned()],
        },
        AgentCard {
            agent_id: support_id,
            name: "SupportAgent".to_owned(),
            description: "handles customer support tickets".to_owned(),
            tags: vec!["support".to_owned(), "tickets".to_owned()],
        },
    ];
    (default_id, billing_id, support_id, cards)
}

fn config(default_id: AgentId) -> RoutingConfig {
    RoutingConfig {
        similarity_threshold: 0.2,
        default_agent_id: default_id,
    }
}

fn matched(query: &str, cards: &[AgentCard], cfg: RoutingConfig) -> Option<AgentId> {
    match route(query, cards, cfg) {
        RouteDecision::Matched { agent_id, .. } => Some(agent_id),
        RouteDecision::Default { .. } => None,
    }
}

async fn auto_route_billing_specialist() -> Result<String, String> {
    let (default_id, billing_id, _, cards) = cards();
    let decision = route(
        "please refund invoices payments",
        &cards,
        config(default_id),
    );
    match decision {
        RouteDecision::Matched { agent_id, score } if agent_id == billing_id => {
            Ok(format!("billing specialist matched at {score:.3}"))
        }
        other => Err(format!("expected billing match, got {other:?}")),
    }
}

async fn auto_route_support_specialist() -> Result<String, String> {
    let (default_id, _, support_id, cards) = cards();
    let got = matched("customer support ticket", &cards, config(default_id));
    crate::check(got == Some(support_id), "expected support specialist")?;
    Ok("support specialist matched".to_owned())
}

async fn auto_route_default_fallback() -> Result<String, String> {
    let (default_id, _, _, cards) = cards();
    let expected = RouteDecision::Default {
        agent_id: default_id,
    };
    crate::check(
        route("zzz qqq unrelated", &cards, config(default_id)) == expected,
        "unrelated query must fall back to the default assistant",
    )?;
    Ok("unrelated query routed to default agent".to_owned())
}

async fn auto_route_tie_breaks_by_lowest_id() -> Result<String, String> {
    let default_id = AgentId::new();
    let first = AgentId::new();
    let second = AgentId::new();
    let twins = vec![
        AgentCard {
            agent_id: first,
            name: "Twin".to_owned(),
            description: "identical".to_owned(),
            tags: vec!["identical".to_owned()],
        },
        AgentCard {
            agent_id: second,
            name: "Twin".to_owned(),
            description: "identical".to_owned(),
            tags: vec!["identical".to_owned()],
        },
    ];
    let lower = if first < second { first } else { second };
    crate::check(
        matched("identical", &twins, config(default_id)) == Some(lower),
        "equal scores must choose the lowest agent id",
    )?;
    Ok("tie resolved by lowest agent id".to_owned())
}

async fn auto_route_is_deterministic() -> Result<String, String> {
    let (default_id, _, _, cards) = cards();
    let cfg = config(default_id);
    let first = route("refund invoices payments", &cards, cfg);
    let second = route("refund invoices payments", &cards, cfg);
    crate::check(first == second, "routing must be deterministic")?;
    Ok(format!("repeatable decision: {first:?}"))
}

async fn auto_route_threshold_fallback() -> Result<String, String> {
    let (default_id, _, _, cards) = cards();
    let cfg = RoutingConfig {
        similarity_threshold: 1.1,
        default_agent_id: default_id,
    };
    crate::check(
        matched("refund invoice", &cards, cfg).is_none(),
        "an unreachable threshold must never match a specialist",
    )?;
    Ok("strict threshold falls back to default".to_owned())
}

async fn tool_timeout_bounds_execution() -> Result<String, String> {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubTool::new(
        "slow",
        ToolKind::ReadOnly,
        StubBehavior::Slow(Duration::from_secs(10)),
    ))];
    let model = ScriptedModel::new(vec![
        ModelAction::ToolCalls(vec![tool_call("slow", serde_json::json!({}))]),
        ModelAction::Final("timeout handled".to_owned()),
    ]);
    let harness = Harness::new(
        model,
        RecordingBilling::allowing(),
        tools,
        HarnessConfig {
            tool_timeout_ms: 20,
            ..HarnessConfig::default()
        },
    );
    let (_cancel, cancel_rx) = watch::channel(false);
    let started = Instant::now();
    let result = harness
        .run(TenantId::new(), RunId::new(), cancel_rx, Vec::new())
        .await;
    crate::check(
        result.stop_reason == HarnessStopReason::Completed,
        "a timed-out tool must not abort the run",
    )?;
    crate::check(result.final_text == "timeout handled", "synthesis missing")?;
    crate::check(
        result.tool_calls_executed == 1 && started.elapsed() < Duration::from_secs(1),
        "tool deadline must bound wall-clock time",
    )?;
    Ok(format!(
        "10s tool bounded to {}ms",
        started.elapsed().as_millis()
    ))
}

async fn doom_spiral_normalizes_json_key_order() -> Result<String, String> {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubTool::new(
        "failing",
        ToolKind::ReadOnly,
        StubBehavior::Fail("same failure"),
    ))];
    let model = ScriptedModel::new(vec![
        ModelAction::ToolCalls(vec![tool_call(
            "failing",
            serde_json::json!({"a": 1, "b": 2}),
        )]),
        ModelAction::ToolCalls(vec![tool_call(
            "failing",
            serde_json::json!({"b": 2, "a": 1}),
        )]),
        ModelAction::ToolCalls(vec![tool_call(
            "failing",
            serde_json::json!({"a": 1, "b": 2}),
        )]),
        ModelAction::Final("unreachable".to_owned()),
    ]);
    let view = model.clone();
    let harness = Harness::new(
        model,
        RecordingBilling::allowing(),
        tools,
        HarnessConfig::default(),
    );
    let (_cancel, cancel_rx) = watch::channel(false);
    let result = harness
        .run(TenantId::new(), RunId::new(), cancel_rx, Vec::new())
        .await;
    crate::check(
        matches!(
            result.stop_reason,
            HarnessStopReason::DoomSpiralDetected { .. }
        ),
        "key-order variants must share one doom-spiral signature",
    )?;
    crate::check(result.tool_calls_executed == 2, "third call must be halted")?;
    crate::check(view.call_count() == 3, "no fourth model turn")?;
    Ok("canonical arguments collapsed three retries into one spiral".to_owned())
}

async fn multi_turn_delegation_retains_context() -> Result<String, String> {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(StubTool::new(
        "delegate",
        ToolKind::ReadOnly,
        StubBehavior::Echo,
    ))];
    let model = ScriptedModel::new(vec![
        ModelAction::ToolCalls(vec![tool_call(
            "delegate",
            serde_json::json!({"task": "summary"}),
        )]),
        ModelAction::Final("handoff complete".to_owned()),
    ]);
    let harness = Harness::new(
        model,
        RecordingBilling::allowing(),
        tools,
        HarnessConfig::default(),
    );
    let (_cancel, cancel_rx) = watch::channel(false);
    let result = harness
        .run(
            TenantId::new(),
            RunId::new(),
            cancel_rx,
            vec![
                ConversationMessage::User {
                    content: "draft the summary".to_owned(),
                },
                ConversationMessage::Assistant {
                    content: "context retained".to_owned(),
                },
            ],
        )
        .await;
    crate::check(
        result.stop_reason == HarnessStopReason::Completed
            && result.final_text == "handoff complete",
        "delegation must complete",
    )?;
    let has = |content: &str| {
        result.transcript.iter().any(|message| match message {
            ConversationMessage::User { content: text }
            | ConversationMessage::Assistant { content: text } => text == content,
            _ => false,
        })
    };
    crate::check(
        has("draft the summary") && has("context retained"),
        "initial turns must survive the tool loop",
    )?;
    let mut ids = BTreeSet::new();
    for message in &result.transcript {
        if let Some(id) = message.call_id() {
            ids.insert(id);
        }
    }
    crate::check(ids.len() == 1, "delegation must carry one durable call id")?;
    Ok("two prior turns plus one delegated call preserved".to_owned())
}

/// A slow tool that announces execution, so cancellation is never raced
/// against task scheduling.
struct CancellableTool {
    started: Arc<Notify>,
}

impl Tool for CancellableTool {
    fn name(&self) -> &str {
        "slow"
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn execute(
        &self,
        _arguments: serde_json::Value,
        _cancel: watch::Receiver<bool>,
    ) -> BoxedFuture<'_, Result<Vec<u8>, ToolError>> {
        let started = Arc::clone(&self.started);
        Box::pin(async move {
            // The harness owns cancellation: observing the watcher here would
            // race it and report an error instead of a cancelled tool call.
            started.notify_one();
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok(b"slow done".to_vec())
        })
    }
}

async fn cancellation_mid_tool_stops_fast() -> Result<String, String> {
    let started = Arc::new(Notify::new());
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(CancellableTool {
        started: Arc::clone(&started),
    })];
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
    let task = tokio::spawn(async move {
        harness
            .run(TenantId::new(), RunId::new(), cancel_rx, Vec::new())
            .await
    });
    started.notified().await;
    let _ = cancel_tx.send(true);
    let began = Instant::now();
    let result = task
        .await
        .map_err(|error| format!("harness task failed: {error}"))?;
    let detail = format!(
        "{:?}; cancelled={}; elapsed={}ms",
        result.stop_reason,
        result.tool_calls_cancelled,
        began.elapsed().as_millis()
    );
    crate::check(
        result.stop_reason == HarnessStopReason::Cancelled
            && result.tool_calls_cancelled == 1
            && began.elapsed() < Duration::from_secs(1),
        &format!("an in-flight tool must be cancelled promptly: {detail}"),
    )?;
    Ok(format!(
        "cancelled in {}ms instead of 10s",
        began.elapsed().as_millis()
    ))
}

/// Runs the fifteen routing scenarios in a stable order.
#[must_use]
pub(super) async fn run() -> Vec<ScenarioResult> {
    macro_rules! case {
        ($name:literal, $future:expr) => {
            crate::report($name, $future.await)
        };
    }
    vec![
        case!(
            "auto_route_billing_specialist",
            auto_route_billing_specialist()
        ),
        case!(
            "auto_route_support_specialist",
            auto_route_support_specialist()
        ),
        case!("auto_route_default_fallback", auto_route_default_fallback()),
        case!(
            "auto_route_tie_breaks_by_lowest_id",
            auto_route_tie_breaks_by_lowest_id()
        ),
        case!("auto_route_is_deterministic", auto_route_is_deterministic()),
        case!(
            "auto_route_threshold_fallback",
            auto_route_threshold_fallback()
        ),
        case!(
            "tool_timeout_bounds_execution",
            tool_timeout_bounds_execution()
        ),
        case!(
            "cancel_mid_tool_stops_fast",
            cancellation_mid_tool_stops_fast()
        ),
        case!(
            "doom_spiral_halts_before_third_execution",
            crate::scenario_doom_spiral()
        ),
        case!(
            "doom_spiral_normalizes_json_key_order",
            doom_spiral_normalizes_json_key_order()
        ),
        case!(
            "tool_choice_none_synthesis_on_budget",
            crate::scenario_step_budget()
        ),
        case!(
            "parallel_reads_one_serial_write",
            crate::scenario_multi_step()
        ),
        case!(
            "compaction_keeps_memory_and_tool_pairs",
            crate::scenario_safe_compaction()
        ),
        case!(
            "multi_turn_delegation_retains_context",
            multi_turn_delegation_retains_context()
        ),
        case!(
            "stream_replay_after_disconnect",
            crate::scenario_stream_replay()
        ),
    ]
}
