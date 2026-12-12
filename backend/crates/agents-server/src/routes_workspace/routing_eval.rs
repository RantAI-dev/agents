//! Evaluating one message against the routing pool, for routing tests
//! (`docs/design/routing-tests.md`): the read half a test needs (policy, pool, default agent,
//! guard endpoint) and the classification of one evaluation into a test outcome. The evaluation
//! itself is the chat path's shared half ([`super::decision::evaluate_turn`]); nothing here
//! writes a chat, a message or a decision row, and test calls are filed as `eval` usage.

use std::collections::{HashMap, HashSet};

use agents_auth::sessions::Principal;
use agents_core::ai_policy::RouterEngine;
use agents_core::decision::Candidate;
use agents_db::TenantTx;
use agents_db::ai_policy::{AiPolicyStore, TenantAiPolicy};
use agents_db::guard_endpoint::TenantGuardEndpoint;
use agents_kernel::ApiError;
use tracing::instrument;
use uuid::Uuid;

use super::common::internal;
use super::decision::{
    MODE_AUTO, PreparedTurn, TurnEvaluation, evaluate_turn, resolve_default_agent,
};
use super::decision_engine::DecideOptions;
use super::decision_pool::{pool_cards, prefilter_cards};
use super::safety_guard::read_tenant_endpoint;
use super::usage::UsagePurpose;
use crate::AppState;

/// The read half of a routing test: everything one message needs, read in one transaction.
pub(crate) struct RoutingEvalContext {
    pub ai_policy: TenantAiPolicy,
    pub default_agent_id: Uuid,
    /// The runner's full pool, unfiltered. The prefilter narrows it per message.
    pub pool: Vec<Candidate>,
    pub names: HashMap<Uuid, String>,
    pub guard_endpoint: Option<TenantGuardEndpoint>,
}

/// Reads the policy, the runner's candidate pool, the default agent and the guard endpoint.
///
/// # Errors
/// Returns `Internal` when any read fails.
#[instrument(skip_all)]
pub(crate) async fn load_context(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
) -> Result<RoutingEvalContext, ApiError> {
    let ai_policy = AiPolicyStore::get(tx).await.map_err(|_| internal())?;
    let guard_endpoint = read_tenant_endpoint(tx).await.map_err(|()| internal())?;
    let default_agent_id =
        resolve_default_agent(tx, principal, &ai_policy, &HashSet::new()).await?;
    let (pool, names) = pool_cards(tx, principal, default_agent_id).await?;
    Ok(RoutingEvalContext {
        ai_policy,
        default_agent_id,
        pool,
        names,
        guard_endpoint,
    })
}

/// Whether an agent is in the runner's pool before the prefilter.
#[must_use]
pub(crate) fn in_pool(context: &RoutingEvalContext, agent_id: Uuid) -> bool {
    context
        .pool
        .iter()
        .any(|card| card.agent_id.as_uuid() == agent_id)
}

/// Evaluates one message as a brand-new Auto chat would: no history, no current agent, Auto
/// forced on, comparison off, usage filed as `eval`. With an engine override there is no
/// failover — the point is to measure that engine.
///
/// # Errors
/// Returns `Internal` when the tenant policy cannot be compiled.
#[instrument(skip_all)]
pub(crate) async fn evaluate_message(
    state: &AppState,
    principal: &Principal,
    context: &RoutingEvalContext,
    message: &str,
    engine_override: Option<RouterEngine>,
) -> Result<TurnEvaluation, ApiError> {
    let candidates = prefilter_cards(message, context.pool.clone());
    // With Auto off every chat opens on the default agent, so a test would measure the switch
    // rather than the router. An admin tests before turning Auto on.
    let mut ai_policy = context.ai_policy.clone();
    ai_policy.policy.routing.auto_enabled = true;
    let prepared = PreparedTurn {
        mode: MODE_AUTO,
        is_incognito: false,
        ai_policy,
        needs_decision: true,
        named_agent: None,
        bound_agent: None,
        current_agent: None,
        default_agent_id: context.default_agent_id,
        candidates,
        names: context.names.clone(),
        history: Vec::new(),
        guard_endpoint: context.guard_endpoint.clone(),
    };
    let options = DecideOptions {
        engine_override,
        allow_failover: engine_override.is_none(),
        allow_compare: false,
        purpose: UsagePurpose::Eval,
    };
    evaluate_turn(state, principal, &prepared, message, &options).await
}

/// The outcome of one saved test case (`routing-tests.md` outcome table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestOutcome {
    Passed,
    WrongAgent,
    Blocked,
    NoAnswer,
    Unavailable,
}

impl TestOutcome {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::WrongAgent => "wrong_agent",
            Self::Blocked => "blocked",
            Self::NoAnswer => "no_answer",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Whether the turn was refused by L0, the topic policy or the safety model.
#[must_use]
pub(crate) fn is_blocked(evaluation: &TurnEvaluation) -> bool {
    evaluation.l0_blocked || evaluation.routed.blocked_reason.is_some()
}

/// Classifies one evaluation against an expectation.
///
/// `unavailable` is decided by the caller before any model call (the expected agent is not in
/// the runner's pool), so it never reaches this function. `no_answer` is never a pass, even
/// when the fallback agent happens to match a `default` expectation: only a well-formed answer
/// counts, and its routed agent must match.
#[must_use]
pub(crate) fn classify(
    evaluation: &TurnEvaluation,
    expected_kind: &str,
    expected_agent_id: Option<Uuid>,
    default_agent_id: Uuid,
) -> TestOutcome {
    if is_blocked(evaluation) {
        return TestOutcome::Blocked;
    }
    if !evaluation.has_route_answer {
        return TestOutcome::NoAnswer;
    }
    let picked = evaluation.routed.agent_id;
    let matches = if expected_kind == "default" {
        picked == Some(default_agent_id)
    } else {
        picked.is_some() && picked == expected_agent_id
    };
    if matches {
        TestOutcome::Passed
    } else {
        TestOutcome::WrongAgent
    }
}

/// One saved routing test case as the runner and the handlers read it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct RoutingCaseRow {
    pub id: Uuid,
    pub message: String,
    pub expected_kind: String,
    pub expected_agent_id: Option<Uuid>,
}

pub(crate) const ROUTING_CASE_COLUMNS: &str = "id, message, expected_kind, expected_agent_id";

/// The suite fingerprint a run records: sorted case ids with their message and expectation, so
/// two runs compare only when the suite, engine and model all match.
#[must_use]
pub(crate) fn routing_suite_sha256(cases: &[RoutingCaseRow]) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&RoutingCaseRow> = cases.iter().collect();
    sorted.sort_by_key(|case| case.id);
    let value = serde_json::Value::Array(
        sorted
            .iter()
            .map(|case| {
                serde_json::json!({
                    "id": case.id.to_string(),
                    "message": case.message,
                    "expectedKind": case.expected_kind,
                    "expectedAgentId": case.expected_agent_id.map(|id| id.to_string()),
                })
            })
            .collect(),
    );
    let canonical = serde_json::to_string(&value).unwrap_or_default();
    let digest = Sha256::digest(canonical.as_bytes());
    let mut out = String::with_capacity(digest.len().saturating_mul(2));
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// One case's stored result inside a run's `results` JSONB: ids and numbers only — never the
/// message text and never a name.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredRoutingResult {
    pub case_id: Uuid,
    pub outcome: String,
    pub picked_agent_id: Option<Uuid>,
    pub confidence: Option<f32>,
    pub runner_up_agent_id: Option<Uuid>,
    pub runner_up_confidence: Option<f32>,
    pub engine: String,
    pub model: String,
    pub latency_ms: Option<i32>,
    pub shortlisted: Option<bool>,
}

/// Pass rate over every outcome except `unavailable`; `None` when nothing could run.
#[must_use]
pub(crate) fn pass_rate(passed: i32, unavailable: i32, total: i32) -> Option<f32> {
    let graded = total.saturating_sub(unavailable);
    if graded <= 0 {
        None
    } else {
        Some(passed as f32 / graded as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes_workspace::usage::UsagePurpose;

    #[test]
    fn usage_purposes_stay_distinct() {
        // The test path files `eval`; chat keeps `decision`. Pinning the spellings guards the
        // `usage_events.purpose` check constraint values both paths write.
        assert_eq!(UsagePurpose::Eval.as_str(), "eval");
        assert_eq!(UsagePurpose::Decision.as_str(), "decision");
    }

    #[test]
    fn pass_rate_excludes_unavailable_only() {
        assert_eq!(pass_rate(3, 1, 10), Some(3.0 / 9.0));
        assert_eq!(pass_rate(0, 4, 4), None);
        assert_eq!(pass_rate(5, 0, 5), Some(1.0));
    }
}
