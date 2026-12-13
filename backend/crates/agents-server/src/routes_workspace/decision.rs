//! Per-turn auto routing and the L1 topic policy (`docs/design/decision-engine.md` §3, §5, §6).
//!
//! The turn is split in two phases so no database connection is held across a model call:
//!
//! 1. [`prepare`] reads the session, the tenant policy, the caller's candidate pool and the last few
//!    turns, then commits.
//! 2. The decision call runs with nothing open. Its answer is data: [`agents_core::decision`]
//!    already bounds the route to the pool the caller listed, and [`policy_verdict`] bounds the
//!    policy to the tenant's mode.
//!
//! The result is a [`RoutedTurn`]: the agent for this turn, the step that picked it, the policy
//! action, and the facts `decision_events` records. `post_chat_message` loads the chat context with
//! that agent and hands the run the same value, so the frame a client sees and the row later read
//! cannot disagree.
//!
//! A fixed session changes nothing about which agent answers. It may still call the decision when
//! the tenant has a topic layer to apply, because L1 is fused into this one call (§4) and a block
//! has to land even when the user named the agent.

use std::collections::{HashMap, HashSet};

use agents_auth::sessions::Principal;
use agents_core::ai_policy::{GuardMode, RetractedRetention, RouterEngine};
use agents_core::decision::{
    Candidate, Decision, DecisionInput, PolicyCategory, PolicyVerdict, Role, RouteContext,
    RouteOutcome, RouteStep, policy_verdict, resolve_route,
};
use agents_db::TenantTx;
use agents_db::ai_policy::{AiPolicyStore, TenantAiPolicy};
use agents_db::guard_endpoint::TenantGuardEndpoint;
use agents_kernel::{AgentId, ApiError, ErrorCode};
use agents_runtime::stream::StreamEventKind;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use tracing::instrument;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::answer_outcome::replayable_message;
use super::chat_context::load_agent;
use super::chat_guard::{compiled_policy, mask_history_message, scan_input};
use super::common::{ApiResult, ChatRow, PinAgentRequest, PostMessageRequest, chat_dto, internal};
use super::decision_engine::{
    ComparisonAnswer, DecideOptions, DecisionComparison, DecisionOutcome, EngineAnswer,
    decide_turn_with_options, effective_engine,
};
use super::decision_pool::{candidate_pool, single_card};
use super::off_agents::off_agents;
use super::safety_guard::{
    AnswerSafety, ResolvedGuard, SafetyCheck, answer_safety, check_turn, read_tenant_endpoint,
    resolve_guard,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::default_agents::{ensure_default_agents, just_chat_agent_id};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

/// Session is pinned to one agent; today's behaviour and the default for every new chat.
pub(crate) const MODE_FIXED: &str = "fixed";
/// The router picks the agent for each turn.
pub(crate) const MODE_AUTO: &str = "auto";

/// The user named the agent (an explicit pick or a chat started from its page).
pub(crate) const STEP_NAMED: &str = "named";
/// The session kept the agent that answered the previous turn (§3.1 step 2).
pub(crate) const STEP_STICKY: &str = "sticky";
/// A specialist won on the strength of the decision call.
pub(crate) const STEP_DECIDED: &str = "decided";
/// No usable decision: the current agent, or the tenant default (§3.1 step 5).
pub(crate) const STEP_FALLBACK: &str = "fallback";

/// Turns the decision call sees. The same bound `agents-core` enforces.
const DECISION_HISTORY_TURNS: usize = 4;

/// Everything [`prepare`] read, before any model call. Also built synthetically by routing tests,
/// which evaluate a message against a fresh Auto read half with no session behind it.
pub(crate) struct PreparedTurn {
    pub(crate) mode: &'static str,
    pub(crate) is_incognito: bool,
    pub(crate) ai_policy: TenantAiPolicy,
    /// Auto sessions always ask; fixed sessions only when there is a topic layer to apply.
    pub(crate) needs_decision: bool,
    /// An agent the caller named for this turn only.
    pub(crate) named_agent: Option<Uuid>,
    pub(crate) bound_agent: Option<Uuid>,
    /// The agent that answered the previous turn, for stickiness.
    pub(crate) current_agent: Option<Uuid>,
    pub(crate) default_agent_id: Uuid,
    pub(crate) candidates: Vec<Candidate>,
    pub(crate) names: HashMap<Uuid, String>,
    pub(crate) history: Vec<(Role, String)>,
    /// The tenant's own safety-model endpoint, read in the same transaction as the policy.
    pub(crate) guard_endpoint: Option<TenantGuardEndpoint>,
}

/// The outcome of one turn's routing and policy check.
pub(crate) struct RoutedTurn {
    /// The agent that answers. `None` when the turn never got far enough to choose one (an input
    /// the L0 layer refuses, or a chat with no agent at all).
    pub agent_id: Option<Uuid>,
    pub agent_name: Option<String>,
    pub step: &'static str,
    pub alternate_agent_id: Option<Uuid>,
    /// True when the session is `auto`, so the caller overrides the bound agent with this one.
    pub is_auto: bool,
    /// Set when the topic layer refuses the turn; the value is the `retract` reason code.
    pub blocked_reason: Option<String>,
    /// The policy verdict as `decision_events.policy_action` spells it.
    pub policy_action: &'static str,
    pub categories: Vec<String>,
    pub answering_agents: Vec<Uuid>,
    pub confidence: Option<f32>,
    pub policy_version: i32,
    pub decision_model: String,
    /// `decision_events.engine`: the backend the route actually came from (§5.1). A failover
    /// records the engine that answered, so the row never claims an engine that produced nothing.
    pub engine: &'static str,
    pub latency_ms: Option<i32>,
    /// Primary key of the `decision_events` row this turn writes.
    pub decision_id: Option<Uuid>,
    /// `decision_events.prompt_rev`: the router prompt provenance for the engine that
    /// answered (`decision_system@rev`, or the decision-question revs), `None` when no
    /// decision prompt ran (echo/refused/skipped turns, §3).
    pub prompt_rev: Option<String>,
    /// One decision log row per turn that called the model.
    pub has_decision: bool,
    /// The other engine running beside this turn, collected after the answer is decided so it never
    /// reaches the user's path (§5.1).
    pub comparison: Option<DecisionComparison>,
    /// What that comparison said, once [`super::decision_engine::collect_comparison`] has run.
    pub shadow: Option<ComparisonAnswer>,
    /// The L2 answer check for this run (§4.3), when the guard is installed and a category is on.
    /// Resolved here so the prompt and the answer are judged by the same endpoint and policy.
    pub answer_safety: Option<AnswerSafety>,
    /// How much of a withdrawn answer this turn keeps (§4.3 step 4), read from the same policy
    /// document whose version [`Self::policy_version`] stamps the decision row. Captured once here
    /// so a policy edit between this read and the tombstone cannot change what a turn promised.
    pub retracted_retention: RetractedRetention,
    /// The single policy snapshot this turn used for routing, shared with `ChatContext::load` so
    /// one turn never splits across two versions (§5).
    pub ai_policy: TenantAiPolicy,
}

impl RoutedTurn {
    /// The `route` frame for this turn, when there is an agent to name.
    #[must_use]
    pub(crate) fn frame(&self) -> Option<StreamEventKind> {
        let agent_id = self.agent_id?;
        Some(StreamEventKind::Route {
            agent_id: AgentId::from_uuid(agent_id),
            agent_name: self.agent_name.clone().unwrap_or_default(),
            step: self.step.to_owned(),
            alternate_agent_id: self.alternate_agent_id.map(AgentId::from_uuid),
        })
    }

    /// Names the agent that runs when the chat was pinned to another one while the router was
    /// deciding; the frame, the stored answer and its score all speak of the agent that answers.
    ///
    /// # Errors
    /// Returns `Internal` when the agent's name cannot be read.
    pub(crate) async fn follow_pin(
        &mut self,
        tx: &mut TenantTx<'_>,
        runs: Option<Uuid>,
    ) -> Result<(), ApiError> {
        if let (Some(routed), Some(runs)) = (self.agent_id, runs)
            && routed != runs
        {
            self.agent_name = agent_name(tx, runs).await?;
            self.agent_id = Some(runs);
            self.alternate_agent_id = None;
            self.step = STEP_NAMED;
        }
        Ok(())
    }

    /// The engine the other one would have used, for `decision_events.shadow_engine`.
    #[must_use]
    pub(crate) fn shadow_engine(&self) -> Option<&'static str> {
        self.shadow.as_ref().map(|shadow| shadow.engine.label())
    }

    /// Whether both engines named the same agent: `NULL` when there is no comparison, because "the
    /// shadow said nothing" is not the same record as "the shadow disagreed".
    #[must_use]
    pub(crate) fn agreed(&self) -> Option<bool> {
        self.shadow
            .as_ref()
            .and_then(|shadow| shadow.agreed_with(self.agent_id))
    }

    /// The agent the comparison would have routed to, for `decision_events.shadow_agent_id`.
    #[must_use]
    pub(crate) fn shadow_agent_id(&self) -> Option<Uuid> {
        self.shadow
            .as_ref()
            .and_then(|shadow| shadow.agent)
            .map(AgentId::as_uuid)
    }

    /// The comparison's latency, for `decision_events.shadow_latency_ms`.
    #[must_use]
    pub(crate) fn shadow_latency_ms(&self) -> Option<i32> {
        self.shadow.as_ref().map(|shadow| shadow.latency_ms)
    }
}

/// Resolves routing and the L1 verdict for one turn, holding no connection across the call.
///
/// # Errors
/// Returns `NotFound` when the session is gone or belongs to someone else, and `Internal` when the
/// tenant policy cannot be compiled.
#[instrument(skip_all)]
pub(crate) async fn route_turn(
    state: &AppState,
    principal: &Principal,
    session_id: Uuid,
    body: &PostMessageRequest,
    content: &str,
) -> Result<RoutedTurn, ApiError> {
    let prepared = prepare(state, principal, session_id, body).await?;
    let evaluation = evaluate_turn(
        state,
        principal,
        &prepared,
        content,
        &DecideOptions::default(),
    )
    .await?;
    Ok(evaluation.routed)
}

/// The turn as it stands when the person stopped it before routing had answered: the chat's own
/// mode and policy, with no model asked about anything.
///
/// # Errors
/// As [`route_turn`].
#[instrument(skip_all)]
pub(crate) async fn unrouted_turn(
    state: &AppState,
    principal: &Principal,
    session_id: Uuid,
    body: &PostMessageRequest,
) -> Result<RoutedTurn, ApiError> {
    let prepared = prepare(state, principal, session_id, body).await?;
    let resolved = resolve_guard(state, principal.tenant_id, prepared.guard_endpoint.as_ref());
    Ok(skipped_turn(&prepared, &resolved, state))
}

/// What one evaluated message produced, beyond the [`RoutedTurn`] chat itself consumes: routing
/// tests read the same facts to classify an outcome, and no second engine path exists.
pub(crate) struct TurnEvaluation {
    pub routed: RoutedTurn,
    pub l0_blocked: bool,
    /// An engine produced a well-formed route answer (including "no agent fits", which routes to
    /// the default). False when every engine failed or answered nothing usable (`no_answer`).
    pub has_route_answer: bool,
    /// The decision ranking's second agent choice, when the answer carried one.
    pub runner_up: Option<(Uuid, f32)>,
}

/// The shared evaluation half of a turn (`routing-tests.md`): L0 scan, the decision call with its
/// configured budget and failover, the safety model in parallel, the policy verdict and
/// `resolve_route`. Chat supplies a session-backed read half; routing tests supply a fresh Auto
/// one with no history and no current agent. Nothing here writes a chat, message or decision row.
///
/// # Errors
/// Returns `Internal` when the tenant policy cannot be compiled.
#[instrument(skip_all)]
pub(crate) async fn evaluate_turn(
    state: &AppState,
    principal: &Principal,
    prepared: &PreparedTurn,
    content: &str,
    options: &DecideOptions,
) -> Result<TurnEvaluation, ApiError> {
    // Resolved before the early returns: an attachments-only turn still runs the answer model, so
    // its answer is checked even though there is no text to route on.
    let resolved = resolve_guard(state, principal.tenant_id, prepared.guard_endpoint.as_ref());
    if content.trim().is_empty() {
        // An attachments-only turn has no text to route on: asking would spend a call to learn
        // nothing, so the agent that answers is the one a turn without a decision would get.
        return Ok(TurnEvaluation {
            routed: undecided_turn(prepared, &resolved, state),
            l0_blocked: false,
            has_route_answer: false,
            runner_up: None,
        });
    }
    // The L0 policy is compiled here as well as in the chat path because this call reads the user's
    // text too: a personal identifier must not reach the router any more than it reaches the answer.
    let compiled = compiled_policy(state, principal.tenant_id, &prepared.ai_policy)
        .map_err(|()| internal())?;
    let input = scan_input(&compiled, content);
    if input.blocked {
        // The chat stream refuses this turn before any model call; routing it would cost a call
        // whose answer could never be used.
        return Ok(TurnEvaluation {
            routed: skipped_turn(prepared, &resolved, state),
            l0_blocked: true,
            has_route_answer: false,
            runner_up: None,
        });
    }

    // Both engines and the comparison read this one history, so masking it here covers them all.
    let history: Vec<(Role, String)> = prepared
        .history
        .iter()
        .map(|(role, text)| (*role, mask_history_message(&compiled, role.label(), text)))
        .collect();

    // The decision call and the safety model run in parallel, so L2 adds no serial latency (§4).
    // For routing tests both calls file as `eval`, so they never distort routing cost; chat keeps
    // its decision and guard purposes distinct.
    let purpose = options.purpose;
    let safety_purpose = if purpose == super::usage::UsagePurpose::Eval {
        super::usage::UsagePurpose::Eval
    } else {
        super::usage::UsagePurpose::Guard
    };
    let call = async {
        if prepared.needs_decision {
            let decision = DecisionInput {
                candidates: &prepared.candidates,
                current_agent: prepared.current_agent.map(AgentId::from_uuid),
                history: &history,
                user_text: input.masked.as_str(),
                policy: &prepared.ai_policy.policy,
            };
            decide_turn_with_options(
                state,
                principal,
                prepared.is_incognito,
                &decision,
                AgentId::from_uuid(prepared.default_agent_id),
                options,
            )
            .await
        } else {
            // A fixed chat with no topic layer has nothing to ask: the answer would cost a call
            // whose route step and policy verdict nothing would read.
            DecisionOutcome::not_asked(effective_engine(state, &prepared.ai_policy.policy.routing))
        }
    };
    let (outcome, safety) = tokio::join!(
        call,
        safety_check(
            state,
            principal,
            prepared,
            &resolved,
            safety_purpose,
            input.masked.as_str()
        ),
    );
    let has_route_answer = outcome.answer.as_ref().is_some_and(answered_route);
    let runner_up = outcome
        .answer
        .as_ref()
        .and_then(|answer| answer.decision.as_ref())
        .and_then(|decision| decision.route.choices.get(1))
        .and_then(|choice| match choice.choice {
            agents_core::decision::RouteChoice::Agent(agent_id) => {
                Some((agent_id.as_uuid(), f64_to_f32(choice.confidence)))
            }
            agents_core::decision::RouteChoice::Default => None,
        });
    Ok(TurnEvaluation {
        routed: assemble(prepared, outcome, &safety, &resolved),
        l0_blocked: false,
        has_route_answer,
        runner_up,
    })
}

/// Whether an engine answered the routing question, as opposed to only the policy one.
///
/// The language model says "no agent fits" with an empty list. The decision model says it with the
/// `default` option, so an empty list there means the question was refused or unreadable.
fn answered_route(answer: &EngineAnswer) -> bool {
    answer.answered
        && answer.decision.as_ref().is_some_and(|decision| {
            !decision.route.choices.is_empty() || answer.engine == RouterEngine::Llm
        })
}

/// The L2 half of the parallel join. Never fatal: an unreachable guard becomes the tenant's
/// `on_unavailable` action.
async fn safety_check(
    state: &AppState,
    principal: &Principal,
    prepared: &PreparedTurn,
    resolved: &ResolvedGuard,
    purpose: super::usage::UsagePurpose,
    text: &str,
) -> SafetyCheck {
    check_turn(
        state,
        principal,
        prepared.is_incognito,
        purpose,
        &prepared.ai_policy.policy.safety,
        resolved,
        text,
    )
    .await
}

/// The read half: session, policy, pool and recent turns, then commit.
#[instrument(skip_all)]
async fn prepare(
    state: &AppState,
    principal: &Principal,
    session_id: Uuid,
    body: &PostMessageRequest,
) -> Result<PreparedTurn, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let (mode, bound_agent, is_incognito): (String, Option<Uuid>, bool) = sqlx::query_as(
        "SELECT routing_mode, agent_id, is_incognito FROM chat_sessions \
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
           AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?
    .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

    let mode = if mode == MODE_AUTO {
        MODE_AUTO
    } else {
        MODE_FIXED
    };

    let off = off_agents(&mut tx, principal.user_id).await?;
    // An agent this person has lost since would turn every sticky or fallback turn into a 404, and
    // one they turned off must not keep answering an Auto chat.
    let current_agent = match last_routed_agent(&mut tx, session_id).await? {
        Some(id) if !off.contains(&id) => usable_agent(&mut tx, principal, id).await?,
        _ => None,
    };
    let ai_policy = AiPolicyStore::get(&mut tx).await.map_err(|_| internal())?;
    let guard_endpoint = read_tenant_endpoint(&mut tx)
        .await
        .map_err(|()| internal())?;
    let default_agent_id = resolve_default_agent(&mut tx, principal, &ai_policy, &off).await?;
    let needs_decision = match mode {
        MODE_AUTO => true,
        _ => {
            let topics = &ai_policy.policy.topics;
            topics.mode != GuardMode::Off
                && (!topics.deny_topics.is_empty() || topics.injection_check)
        }
    };

    let (candidates, mut names) = if mode == MODE_AUTO {
        let query = body.content.trim();
        candidate_pool(&mut tx, principal, default_agent_id, &off, query).await?
    } else {
        let fixed = bound_agent.or(body.agent_id);
        let cards = match fixed {
            Some(id) => single_card(&mut tx, id, default_agent_id).await?,
            None => Vec::new(),
        };
        let names = cards
            .iter()
            .map(|card| (card.agent_id.as_uuid(), card.name.clone()))
            .collect();
        (cards, names)
    };
    // A named agent the caller picked this turn may sit outside the pool (a non-routable agent is
    // still runnable when named), so its display name is looked up separately for the route frame.
    for id in [bound_agent, body.agent_id].into_iter().flatten() {
        if !names.contains_key(&id)
            && let Some(name) = agent_name(&mut tx, id).await?
        {
            names.insert(id, name);
        }
    }
    let history = recent_turns(&mut tx, session_id).await?;
    tx.commit().await.map_err(|_| internal())?;

    Ok(PreparedTurn {
        mode,
        is_incognito,
        ai_policy,
        needs_decision,
        named_agent: body.agent_id,
        bound_agent,
        current_agent: current_agent.or(bound_agent),
        default_agent_id,
        candidates,
        names,
        history,
        guard_endpoint,
    })
}

/// Flips an empty fixed chat to Auto, returning whether the row changed.
///
/// The `NOT EXISTS` makes it a one-shot: a chat that already has a message keeps the mode it had.
pub(crate) async fn promote_to_auto(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    session_id: Uuid,
) -> Result<bool, ApiError> {
    let updated = sqlx::query(
        // A chat started on a named agent stays fixed: Auto and a bound agent contradict each
        // other, and the bound agent is what the user picked.
        "UPDATE chat_sessions SET routing_mode = 'auto', updated_at = now() \
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL AND routing_mode = 'fixed' \
           AND agent_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM chat_messages WHERE session_id = $1)",
    )
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?
    .rows_affected();
    Ok(updated > 0)
}

/// The agent that answered the previous turn, when the router chose it.
async fn last_routed_agent(
    tx: &mut TenantTx<'_>,
    session_id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT routed_agent_id FROM chat_messages \
         WHERE session_id = $1 AND role = 'assistant' AND routed_agent_id IS NOT NULL \
         ORDER BY seq DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// `id` when this caller can still chat with that agent, `None` when it is gone for them.
async fn usable_agent(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    match load_agent(tx, principal.user_id, id).await {
        Ok(agent) => Ok(Some(agent.agent_id)),
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// `routing.defaultAgentId`, or the seeded Just Chat agent (§6).
///
/// The configured agent may since have been deleted, unpublished, taken away from this caller or
/// turned off by them (`off`; empty when the answer is about the workspace, not one person).
/// Every Auto turn can end on the default, so one that cannot answer them falls back here.
pub(crate) async fn resolve_default_agent(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    ai_policy: &TenantAiPolicy,
    off: &HashSet<Uuid>,
) -> Result<Uuid, ApiError> {
    if let Some(agent_id) = ai_policy.policy.routing.default_agent_id
        && !off.contains(&agent_id.as_uuid())
        && let Some(usable) = usable_agent(tx, principal, agent_id.as_uuid()).await?
    {
        return Ok(usable);
    }
    let tenant_id = principal.tenant_id.as_uuid();
    ensure_default_agents(tx, tenant_id, principal.user_id.as_uuid()).await?;
    Ok(just_chat_agent_id(tenant_id))
}

async fn agent_name(tx: &mut TenantTx<'_>, id: Uuid) -> Result<Option<String>, ApiError> {
    // The published name: a rename nobody published belongs to the agent's editors.
    sqlx::query_scalar(
        "SELECT v.name FROM agents a \
         JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
         WHERE a.id = $1 AND a.deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// The last few turns, as the decision call's context (oldest first).
async fn recent_turns(
    tx: &mut TenantTx<'_>,
    session_id: Uuid,
) -> Result<Vec<(Role, String)>, ApiError> {
    let rows: Vec<(String, String)> = sqlx::query_as(&format!(
        "SELECT m.role, m.content #>> '{{}}'::text[] FROM chat_messages m \
         WHERE m.session_id = $1 AND {} ORDER BY m.seq DESC LIMIT $2",
        replayable_message()
    ))
    .bind(session_id)
    .bind(i64::try_from(DECISION_HISTORY_TURNS).unwrap_or(4))
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut turns: Vec<(Role, String)> = rows
        .into_iter()
        .map(|(role, content)| {
            let role = if role == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            (role, content)
        })
        .collect();
    turns.reverse();
    Ok(turns)
}

/// Turns the prepared turn plus the optional calls into the answer for this run.
fn assemble(
    prepared: &PreparedTurn,
    outcome: DecisionOutcome,
    safety: &SafetyCheck,
    resolved: &ResolvedGuard,
) -> RoutedTurn {
    let answer = outcome.answer.as_ref();
    let verdict = policy_verdict(
        answer.and_then(|call| call.decision.as_ref()),
        &prepared.ai_policy.policy.topics,
    );
    let topic_action = policy_action(&verdict);
    let mut categories = verdict_categories(&verdict);
    categories.extend(safety.category_labels());
    // A topic refusal keeps its more specific code; otherwise the safety layer names its own.
    let blocked_reason = match &verdict {
        PolicyVerdict::Block { categories: topic } => Some(block_reason(topic)),
        _ => safety.blocked_reason().map(str::to_owned),
    };
    let merged_action = merge_actions(topic_action, safety.action.label());
    let route = choose_route(prepared, answer.and_then(|call| call.decision.as_ref()));
    let primary = route.as_ref().map(|chosen| chosen.primary.as_uuid());
    let alternate = route
        .as_ref()
        .and_then(|chosen| chosen.alternate)
        .map(AgentId::as_uuid);
    let name = primary.and_then(|id| prepared.names.get(&id).cloned());
    let has_decision = answer.is_some() || safety.has_record();
    let decision_id = has_decision.then(Uuid::now_v7);
    let (decision_model, latency_ms) = match answer {
        Some(call) => (call.model.clone(), Some(call.latency_ms)),
        None => (
            // The audit row's single model column: the guard when only L2 ran.
            safety.model.clone().unwrap_or_else(|| "guard".to_owned()),
            safety.latency_ms,
        ),
    };
    RoutedTurn {
        agent_id: primary,
        agent_name: name,
        // A fixed chat with no agent at all (a generic Just Chat thread) still names no agent: the
        // row stays as it was before routing existed.
        step: route.as_ref().map_or(STEP_NAMED, |chosen| chosen.step),
        alternate_agent_id: alternate,
        is_auto: prepared.mode == MODE_AUTO,
        blocked_reason,
        policy_action: merged_action,
        categories,
        answering_agents: route
            .iter()
            .flat_map(|chosen| chosen.answering.iter().map(|id| id.as_uuid()))
            .collect(),
        confidence: answer
            .map(|_| f64_to_f32(route.as_ref().map_or(0.0, |chosen| chosen.confidence))),
        policy_version: prepared.ai_policy.version,
        decision_model,
        engine: outcome.engine.label(),
        latency_ms,
        decision_id,
        prompt_rev: answer.and_then(|call| call.prompt_rev.clone()),
        has_decision,
        comparison: outcome.comparison,
        shadow: None,
        answer_safety: answer_safety(resolved, &prepared.ai_policy.policy),
        retracted_retention: prepared.ai_policy.policy.retracted_retention,
        ai_policy: prepared.ai_policy.clone(),
    }
}

/// The worse of the topic action and the safety action, in the audit row's vocabulary.
///
/// A safety `allow` never lifts a topic `unknown`: "no decision call ran" stays unknown.
fn merge_actions(topic: &'static str, safety: &'static str) -> &'static str {
    if topic == "block" || safety == "block" {
        "block"
    } else if topic == "monitor" || safety == "monitor" {
        "monitor"
    } else if topic == "allow" {
        "allow"
    } else {
        "unknown"
    }
}

/// The turn never got as far as choosing: the L0 layer refuses it, or the person stopped it.
fn skipped_turn(prepared: &PreparedTurn, resolved: &ResolvedGuard, state: &AppState) -> RoutedTurn {
    RoutedTurn {
        agent_id: None,
        agent_name: None,
        step: STEP_FALLBACK,
        alternate_agent_id: None,
        is_auto: prepared.mode == MODE_AUTO,
        blocked_reason: None,
        policy_action: "unknown",
        categories: Vec::new(),
        answering_agents: Vec::new(),
        confidence: None,
        policy_version: prepared.ai_policy.version,
        decision_model: String::new(),
        // No engine ran, so the row names the one the tenant would have used: a NULL would not
        // satisfy the column, and naming a backend that produced nothing would be worse.
        engine: effective_engine(state, &prepared.ai_policy.policy.routing).label(),
        latency_ms: None,
        decision_id: None,
        prompt_rev: None,
        has_decision: false,
        comparison: None,
        shadow: None,
        answer_safety: answer_safety(resolved, &prepared.ai_policy.policy),
        retracted_retention: prepared.ai_policy.policy.retracted_retention,
        ai_policy: prepared.ai_policy.clone(),
    }
}

/// A turn that runs without asking the router, and still names the agent that answers it.
fn undecided_turn(
    prepared: &PreparedTurn,
    resolved: &ResolvedGuard,
    state: &AppState,
) -> RoutedTurn {
    let skipped = skipped_turn(prepared, resolved, state);
    let Some(chosen) = choose_route(prepared, None) else {
        return skipped;
    };
    let primary = chosen.primary.as_uuid();
    RoutedTurn {
        agent_id: Some(primary),
        agent_name: prepared.names.get(&primary).cloned(),
        step: chosen.step,
        answering_agents: vec![primary],
        ..skipped
    }
}

/// The agent this turn runs, the step that chose it, and the other half of a tie.
struct Chosen {
    primary: AgentId,
    step: &'static str,
    alternate: Option<AgentId>,
    confidence: f64,
    answering: Vec<AgentId>,
}

fn choose_route(prepared: &PreparedTurn, decision: Option<&Decision>) -> Option<Chosen> {
    // A named agent is final and the router is skipped (§3.1 step 1). The chat's own agent comes
    // first, as in `ChatContext::load`: naming another one would record an agent that never ran.
    if let Some(named) = prepared.bound_agent.or(prepared.named_agent) {
        let primary = AgentId::from_uuid(named);
        return Some(Chosen {
            primary,
            step: STEP_NAMED,
            alternate: None,
            confidence: 0.0,
            answering: vec![primary],
        });
    }
    if prepared.mode != MODE_AUTO {
        // Neither bound nor named: the chat runs the workspace's generic assistant, which has no id.
        return None;
    }
    if !prepared.ai_policy.policy.routing.auto_enabled {
        // Auto is switched off for the tenant: every Auto chat opens on the default assistant.
        let primary = AgentId::from_uuid(prepared.default_agent_id);
        return Some(Chosen {
            primary,
            step: STEP_FALLBACK,
            alternate: None,
            confidence: 0.0,
            answering: vec![primary],
        });
    }
    Some(from_outcome(resolve_route(
        decision,
        &RouteContext {
            candidates: &prepared.candidates,
            current_agent: prepared.current_agent.map(AgentId::from_uuid),
            routing: &prepared.ai_policy.policy.routing,
            default_agent_id: AgentId::from_uuid(prepared.default_agent_id),
        },
    )))
}

fn from_outcome(outcome: RouteOutcome) -> Chosen {
    let step = match outcome.step {
        RouteStep::Fallback => STEP_FALLBACK,
        RouteStep::Sticky => STEP_STICKY,
        RouteStep::Decided => STEP_DECIDED,
    };
    Chosen {
        primary: outcome.primary,
        step,
        // F1: one agent answers a tie, so the frame's `alternate_agent_id` stays null.
        alternate: None,
        confidence: outcome.confidence,
        answering: outcome.answering_agents(),
    }
}

/// A confidence in 0..=1 narrowed to the `REAL` column the decision log stores.
fn f64_to_f32(value: f64) -> f32 {
    value as f32
}

fn policy_action(verdict: &PolicyVerdict) -> &'static str {
    match verdict {
        PolicyVerdict::Allow => "allow",
        PolicyVerdict::Monitor { .. } => "monitor",
        PolicyVerdict::Block { .. } => "block",
        PolicyVerdict::Unknown => "unknown",
    }
}

fn verdict_categories(verdict: &PolicyVerdict) -> Vec<String> {
    match verdict {
        PolicyVerdict::Monitor { categories } | PolicyVerdict::Block { categories } => {
            categories.iter().map(category_label).collect()
        }
        PolicyVerdict::Allow | PolicyVerdict::Unknown => Vec::new(),
    }
}

fn category_label(category: &PolicyCategory) -> String {
    match category {
        PolicyCategory::Injection => "injection".to_owned(),
        PolicyCategory::OffScope => "off_scope".to_owned(),
        PolicyCategory::DenyTopic(id) => format!("deny_topic:{id}"),
    }
}

/// `injection` only when it is the sole reason; a mixed block is a topic refusal.
fn block_reason(categories: &[PolicyCategory]) -> String {
    let only_injection =
        categories.len() == 1 && matches!(categories.first(), Some(PolicyCategory::Injection));
    if only_injection {
        "injection".to_owned()
    } else {
        "topic_policy".to_owned()
    }
}

/// Records one routing correction for a pin (F3), inside the pin transaction. Inserts only when
/// the session's newest active assistant message was routed (has a decision, was not `named`)
/// to a different agent; every other case records nothing and the pin proceeds.
async fn record_routing_feedback(
    tx: &mut TenantTx<'_>,
    session_id: Uuid,
    to_agent_id: Uuid,
) -> Result<(), ApiError> {
    type NewestRow = (Option<Uuid>, Option<Uuid>, Option<String>);
    let newest: Option<NewestRow> = sqlx::query_as(
        "SELECT routed_agent_id, decision_id, route_step FROM chat_messages \
         WHERE session_id = $1 AND role = 'assistant' AND status = 'active' \
         ORDER BY seq DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((Some(from_agent_id), Some(decision_id), Some(route_step))) = newest else {
        return Ok(());
    };
    if route_step == STEP_NAMED || from_agent_id == to_agent_id {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO routing_feedback \
           (id, tenant_id, decision_id, session_id, from_agent_id, to_agent_id) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (tenant_id, decision_id) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tx.tenant_id().as_uuid())
    .bind(decision_id)
    .bind(session_id)
    .bind(from_agent_id)
    .bind(to_agent_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

/// Pins a chat to one agent: the "switch" beside a routed answer (§3.4).
#[utoipa::path(
    post,
    path = "/v1/chats/{id}/pin-agent",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = PinAgentRequest,
    responses(
        (status = 200, description = "Chat pinned to the chosen agent", body = super::common::ChatSessionDto),
        (status = 400, description = "The agent is not available to this caller"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat or agent not found for this caller")
    )
)]
pub(super) async fn pin_agent(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PinAgentRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let owned: Option<(String, bool)> = sqlx::query_as(
            "SELECT routing_mode, is_incognito FROM chat_sessions \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((was_mode, is_incognito)) = owned else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        // Same bar as starting a chat on the agent: it must be published and visible to the caller.
        load_agent(&mut tx, principal.user_id, body.agent_id).await?;
        // F3: a switch on the newest routed reply is a recorded correction. The server finds that
        // message itself (live replies have only a browser-local id); every condition failing
        // simply records nothing and the pin still succeeds.
        if body.corrects_latest == Some(true) && was_mode == MODE_AUTO && !is_incognito {
            record_routing_feedback(&mut tx, id, body.agent_id).await?;
        }
        let row = sqlx::query_as::<_, ChatRow>(
            "UPDATE chat_sessions SET agent_id = $3, routing_mode = 'fixed', updated_at = now() \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
             RETURNING id, title, project_id, agent_id, is_incognito, expires_at, created_at, \
                       updated_at, routing_mode",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(body.agent_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(chat_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(pin_agent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_route_question_is_not_an_answer_on_the_decision_model() {
        let answer = |engine| EngineAnswer {
            engine,
            decision: Some(Decision {
                standalone_query: String::new(),
                route: agents_core::decision::RouteRanking {
                    choices: Vec::new(),
                    switch: false,
                },
                policy: None,
            }),
            usage: None,
            cost_micro_usd: 0,
            model: "m".to_owned(),
            provider_family: "local",
            latency_ms: 1,
            answered: true,
            prompt_rev: None,
        };
        assert!(!answered_route(&answer(RouterEngine::DecisionModel)));
        assert!(answered_route(&answer(RouterEngine::Llm)));
    }

    #[test]
    fn a_block_is_named_injection_only_when_it_is_the_sole_reason() {
        assert_eq!(block_reason(&[PolicyCategory::Injection]), "injection");
        assert_eq!(
            block_reason(&[
                PolicyCategory::Injection,
                PolicyCategory::DenyTopic("pricing".to_owned())
            ]),
            "topic_policy"
        );
        assert_eq!(block_reason(&[PolicyCategory::OffScope]), "topic_policy");
    }

    #[test]
    fn categories_render_with_their_deny_topic_id() {
        assert_eq!(
            category_label(&PolicyCategory::DenyTopic("competitor_pricing".to_owned())),
            "deny_topic:competitor_pricing"
        );
        assert_eq!(category_label(&PolicyCategory::Injection), "injection");
        assert_eq!(category_label(&PolicyCategory::OffScope), "off_scope");
    }

    fn prepared(mode: &'static str, bound: Option<Uuid>, named: Option<Uuid>) -> PreparedTurn {
        PreparedTurn {
            mode,
            is_incognito: false,
            ai_policy: TenantAiPolicy::default_document(),
            needs_decision: false,
            named_agent: named,
            bound_agent: bound,
            current_agent: None,
            default_agent_id: Uuid::now_v7(),
            candidates: Vec::new(),
            names: HashMap::new(),
            history: Vec::new(),
            guard_endpoint: None,
        }
    }

    #[test]
    fn the_route_frame_is_absent_when_no_agent_was_chosen() {
        let turn = skipped_turn(
            &prepared(MODE_AUTO, None, None),
            &ResolvedGuard::NotInstalled,
            &AppState::default(),
        );
        assert!(turn.frame().is_none());
    }

    #[test]
    fn a_turn_without_text_names_the_agent_that_answers_it() {
        let (bound, named) = (Uuid::now_v7(), Uuid::now_v7());
        let chosen = |prepared: &PreparedTurn| {
            let state = AppState::default();
            undecided_turn(prepared, &ResolvedGuard::NotInstalled, &state).agent_id
        };
        // The chat's own agent answers, whatever the message names.
        let both = prepared(MODE_FIXED, Some(bound), Some(named));
        assert_eq!(chosen(&both), Some(bound));
        let only_named = prepared(MODE_FIXED, None, Some(named));
        assert_eq!(chosen(&only_named), Some(named));
        assert_eq!(chosen(&prepared(MODE_FIXED, None, None)), None);
        let auto = prepared(MODE_AUTO, None, None);
        assert_eq!(chosen(&auto), Some(auto.default_agent_id));
    }
}
