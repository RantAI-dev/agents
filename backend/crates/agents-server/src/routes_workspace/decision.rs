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

use std::collections::HashMap;
use std::time::Instant;

use agents_auth::sessions::Principal;
use agents_core::ai_policy::GuardMode;
use agents_core::decision::{
    Candidate, Decision, DecisionInput, PolicyCategory, PolicyVerdict, Role, RouteContext,
    RouteOutcome, RouteStep, build_messages, parse_decision, policy_verdict, resolve_route,
    response_schema,
};
use agents_db::TenantTx;
use agents_db::ai_policy::{AiPolicyStore, TenantAiPolicy};
use agents_kernel::{AgentId, ApiError, ErrorCode};
use agents_llm::TokenUsage;
use agents_llm::client::{JsonCallLimits, JsonResponseFormat};
use agents_runtime::routing::{AgentCard, RouteDecision as LexicalRoute, RoutingConfig, route};
use agents_runtime::stream::StreamEventKind;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use tracing::instrument;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::chat_context::load_agent;
use super::chat_guard::{compiled_policy, scan_input};
use super::chat_replies::{build_llm_request, resolve_model_for_turn};
use super::common::{ApiResult, ChatRow, PinAgentRequest, PostMessageRequest, chat_dto, internal};
use super::usage::{SideUsage, UsagePurpose, record_side_usage};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::visible_resource_ids;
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
/// Two agents were within the tie margin; the primary answers alone in this slice (§3.5).
pub(crate) const STEP_TIE: &str = "tie";

/// A pool larger than this is narrowed by the lexical prefilter before the decision call (§3.3).
const POOL_PREFILTER_OVER: usize = 12;
/// How many candidates the prefiltered pool keeps.
const POOL_PREFILTER_KEEP: usize = 8;
/// Turns the decision call sees. The same bound `agents-core` enforces.
const DECISION_HISTORY_TURNS: usize = 4;

/// Everything [`prepare`] read, before any model call.
struct PreparedTurn {
    mode: &'static str,
    is_incognito: bool,
    ai_policy: TenantAiPolicy,
    /// Auto sessions always ask; fixed sessions only when there is a topic layer to apply.
    needs_decision: bool,
    /// An agent the caller named for this turn only.
    named_agent: Option<Uuid>,
    bound_agent: Option<Uuid>,
    /// The agent that answered the previous turn, for stickiness.
    current_agent: Option<Uuid>,
    default_agent_id: Uuid,
    candidates: Vec<Candidate>,
    names: HashMap<Uuid, String>,
    history: Vec<(Role, String)>,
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
    pub latency_ms: Option<i32>,
    /// Primary key of the `decision_events` row this turn writes.
    pub decision_id: Option<Uuid>,
    /// One decision log row per turn that called the model.
    pub has_decision: bool,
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
}

/// One decision call and what accounting needs to file it.
struct DecisionAnswer {
    decision: Option<Decision>,
    usage: Option<TokenUsage>,
    model: String,
    provider_family: &'static str,
    latency_ms: i32,
    decision_id: Uuid,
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
    if content.trim().is_empty() {
        // An attachments-only turn has no text to route on: asking would spend a call to learn
        // nothing, so the session's current agent answers.
        return Ok(skipped_turn(&prepared));
    }
    // The L0 policy is compiled here as well as in the chat path because this call reads the user's
    // text too: a personal identifier must not reach the router any more than it reaches the answer.
    let compiled = compiled_policy(state, principal.tenant_id, &prepared.ai_policy)
        .map_err(|()| internal())?;
    let input = scan_input(&compiled, content);
    if input.blocked {
        // The chat stream refuses this turn before any model call; routing it would cost a call
        // whose answer could never be used.
        return Ok(skipped_turn(&prepared));
    }

    let answer = if prepared.needs_decision {
        let call = decide(state, &prepared, input.masked.as_str()).await;
        record_decision_usage(state, principal, &prepared, &call).await;
        Some(call)
    } else {
        None
    };
    Ok(assemble(&prepared, answer.as_ref()))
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
    let (mut mode, bound_agent, is_incognito): (String, Option<Uuid>, bool) = sqlx::query_as(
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

    // Only the first message of an empty chat can choose Auto; an existing session keeps its mode.
    if body.routing.as_deref() == Some(MODE_AUTO)
        && body.agent_id.is_none()
        && mode == MODE_FIXED
        && promote_to_auto(&mut tx, principal, session_id).await?
    {
        mode = MODE_AUTO.to_owned();
    }
    let mode = if mode == MODE_AUTO {
        MODE_AUTO
    } else {
        MODE_FIXED
    };

    let current_agent = last_routed_agent(&mut tx, session_id).await?;
    let ai_policy = AiPolicyStore::get(&mut tx).await.map_err(|_| internal())?;
    let default_agent_id = resolve_default_agent(&mut tx, principal, &ai_policy).await?;
    let needs_decision = match mode {
        MODE_AUTO => true,
        _ => {
            let topics = &ai_policy.policy.topics;
            topics.mode != GuardMode::Off
                && (!topics.deny_topics.is_empty() || topics.injection_check)
        }
    };

    let (candidates, mut names) = if mode == MODE_AUTO {
        candidate_pool(&mut tx, principal, default_agent_id, body.content.trim()).await?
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
    })
}

/// Flips an empty fixed chat to Auto, returning whether the row changed.
///
/// The `NOT EXISTS` makes it a one-shot: a chat that already has a message keeps the mode it had.
async fn promote_to_auto(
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

/// `routing.defaultAgentId`, or the seeded Just Chat agent (§6).
async fn resolve_default_agent(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    ai_policy: &TenantAiPolicy,
) -> Result<Uuid, ApiError> {
    if let Some(agent_id) = ai_policy.policy.routing.default_agent_id {
        return Ok(agent_id.as_uuid());
    }
    let tenant_id = principal.tenant_id.as_uuid();
    ensure_default_agents(tx, tenant_id, principal.user_id.as_uuid()).await?;
    Ok(just_chat_agent_id(tenant_id))
}

/// The agents the caller may run, narrowed to the published ones the router may pick (§3.3).
async fn candidate_pool(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    default_agent_id: Uuid,
    query: &str,
) -> Result<(Vec<Candidate>, HashMap<Uuid, String>), ApiError> {
    let mut visible = visible_resource_ids(tx, principal.user_id, "agents", "agent", &[]).await?;
    // The fallback must be answerable even when nobody granted it explicitly, and even when its
    // owner switched `routable` off: it is where the router abstains to.
    if !visible.contains(&default_agent_id) {
        visible.push(default_agent_id);
    }
    type CardRow = (
        Uuid,
        String,
        String,
        Vec<String>,
        Vec<Uuid>,
        Vec<Uuid>,
        Vec<Uuid>,
    );
    let rows: Vec<CardRow> = sqlx::query_as(
        "SELECT a.id, v.name, v.description, v.route_examples, v.kb_ids, v.tool_ids, v.pipeline_ids \
         FROM agents a \
         JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
         WHERE a.id = ANY($1) AND a.deleted_at IS NULL AND a.status = 'published' \
           AND (a.routable OR a.id = $2) \
         ORDER BY a.id",
    )
    .bind(&visible)
    .bind(default_agent_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if rows.is_empty() {
        return Ok((Vec::new(), HashMap::new()));
    }

    let agent_ids: Vec<Uuid> = rows.iter().map(|row| row.0).collect();
    let legacy_tool_ids: Vec<Uuid> = rows.iter().flat_map(|row| row.5.iter().copied()).collect();
    let legacy = tool_classifications(tx, &legacy_tool_ids).await?;
    let profile_tools = profile_tool_classifications(tx, &agent_ids).await?;
    let mut names = HashMap::with_capacity(rows.len());
    let mut cards = Vec::with_capacity(rows.len());
    for (agent_id, name, description, examples, kb_ids, tool_ids, pipeline_ids) in rows {
        names.insert(agent_id, name.clone());
        let mut tool_names: Vec<String> = tool_ids
            .iter()
            .filter_map(|id| legacy.get(id).map(|(name, _)| name.clone()))
            .collect();
        let mut writes = tool_ids
            .iter()
            .filter_map(|id| legacy.get(id).map(|(_, class)| class.as_str()))
            .any(can_write_class);
        for (tool_name, class) in profile_tools
            .get(&agent_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            tool_names.push(tool_name.clone());
            writes |= can_write_class(class);
        }
        // A pipeline is a workflow tool: it can act on the world, so two of them must never tie.
        writes |= !pipeline_ids.is_empty();
        cards.push(Candidate {
            agent_id: AgentId::from_uuid(agent_id),
            name,
            description,
            examples,
            capabilities: capabilities_line(kb_ids.len(), &tool_names, pipeline_ids.len(), writes),
            can_write: writes,
            is_default: agent_id == default_agent_id,
        });
    }
    Ok((prefilter(query, cards), names))
}

/// The single card a fixed session offers the call: the agent that will answer anyway.
async fn single_card(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
    default_agent_id: Uuid,
) -> Result<Vec<Candidate>, ApiError> {
    type CardRow = (Uuid, String, String, Vec<String>);
    let row: Option<CardRow> = sqlx::query_as(
        "SELECT a.id, v.name, v.description, v.route_examples \
         FROM agents a \
         JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
         WHERE a.id = $1 AND a.deleted_at IS NULL",
    )
    .bind(agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row
        .map(|(id, name, description, examples)| Candidate {
            agent_id: AgentId::from_uuid(id),
            name,
            description,
            examples,
            capabilities: String::new(),
            can_write: false,
            is_default: id == default_agent_id,
        })
        .into_iter()
        .collect())
}

/// `(tool name, capability class)` for the MCP tools a version binds directly.
async fn tool_classifications(
    tx: &mut TenantTx<'_>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, (String, String)>, ApiError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, tool_name, capability_classification FROM mcp_tools \
         WHERE id = ANY($1) AND approval_policy <> 'disabled'",
    )
    .bind(ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .map(|(id, name, class)| (id, (name, class)))
        .collect())
}

/// `(tool name, capability class)` for the tools reachable through an agent's MCP profiles.
async fn profile_tool_classifications(
    tx: &mut TenantTx<'_>,
    agent_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<(String, String)>>, ApiError> {
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT p.agent_id, t.tool_name, t.capability_classification \
         FROM agent_mcp_profiles p \
         JOIN mcp_tools t ON t.tenant_id = p.tenant_id AND t.server_id = p.server_id \
         WHERE p.agent_id = ANY($1) AND p.is_enabled AND p.hitl_policy <> 'disabled' \
           AND t.approval_policy <> 'disabled'",
    )
    .bind(agent_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut by_agent: HashMap<Uuid, Vec<(String, String)>> = HashMap::new();
    for (agent_id, name, class) in rows {
        by_agent.entry(agent_id).or_default().push((name, class));
    }
    Ok(by_agent)
}

/// `write` and `destructive` act on the world. `unknown` is treated as `write`: a tool whose
/// classification nobody has established must not be assumed harmless (§3.5).
fn can_write_class(class: &str) -> bool {
    matches!(class, "write" | "destructive" | "unknown")
}

/// One line describing what an agent can use, so the router can tell "answers from documents" from
/// "sends mail".
fn capabilities_line(
    kb_count: usize,
    tool_names: &[String],
    pipeline_count: usize,
    writes: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    match kb_count {
        0 => {}
        1 => parts.push("1 knowledge base".to_owned()),
        n => parts.push(format!("{n} knowledge bases")),
    }
    if pipeline_count > 0 {
        parts.push(format!("{pipeline_count} workflows"));
    }
    let mut shown: Vec<&str> = tool_names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.trim().is_empty())
        .collect();
    shown.sort_unstable();
    shown.dedup();
    shown.truncate(3);
    if !shown.is_empty() {
        parts.push(format!("tools: {}", shown.join(", ")));
    }
    if parts.is_empty() {
        return "no knowledge bases or tools".to_owned();
    }
    if writes {
        parts.push("can act".to_owned());
    }
    parts.join(" · ")
}

/// Narrow a large pool to the agents that share the most words with the turn (§3.3).
///
/// Reuses the runtime's lexical router, which is already the eval harness's matcher: the prefilter
/// only has to be cheap and roughly right, because the decision call makes the real choice. The
/// default agents always survive it, since they are where an abstention lands.
fn prefilter(query: &str, cards: Vec<Candidate>) -> Vec<Candidate> {
    if cards.len() <= POOL_PREFILTER_OVER {
        return cards;
    }
    let mut kept: Vec<Candidate> = cards
        .iter()
        .filter(|card| card.is_default)
        .cloned()
        .collect();
    let mut rest: Vec<Candidate> = cards.into_iter().filter(|card| !card.is_default).collect();
    while kept.len() < POOL_PREFILTER_KEEP && !rest.is_empty() {
        let lexical: Vec<AgentCard> = rest.iter().map(lexical_card).collect();
        let Some(first) = lexical.first().map(|card| card.agent_id) else {
            break;
        };
        let chosen = match route(
            query,
            &lexical,
            RoutingConfig {
                // Zero keeps every score a match, so the function returns the best candidate even
                // when the turn shares no word with it; a prefilter must always make progress.
                similarity_threshold: 0.0,
                default_agent_id: first,
            },
        ) {
            LexicalRoute::Matched { agent_id, .. } | LexicalRoute::Default { agent_id } => agent_id,
        };
        let Some(position) = rest.iter().position(|card| card.agent_id == chosen) else {
            break;
        };
        kept.push(rest.remove(position));
    }
    kept
}

fn lexical_card(card: &Candidate) -> AgentCard {
    AgentCard {
        agent_id: card.agent_id,
        name: card.name.clone(),
        description: format!("{} {}", card.description, card.capabilities),
        tags: card.examples.clone(),
    }
}

async fn agent_name(tx: &mut TenantTx<'_>, id: Uuid) -> Result<Option<String>, ApiError> {
    sqlx::query_scalar("SELECT name FROM agents WHERE id = $1 AND deleted_at IS NULL")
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
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT role, content #>> '{}'::text[] FROM chat_messages \
         WHERE session_id = $1 AND status = 'active' ORDER BY seq DESC LIMIT $2",
    )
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

/// One bounded decision call. A failure is not an error: the turn falls back (§5).
#[instrument(skip_all)]
async fn decide(state: &AppState, prepared: &PreparedTurn, user_text: &str) -> DecisionAnswer {
    let model = decision_model(state);
    let started = Instant::now();
    let (system, prompt) = build_messages(&DecisionInput {
        candidates: &prepared.candidates,
        current_agent: prepared.current_agent.map(AgentId::from_uuid),
        history: &prepared.history,
        user_text,
        policy: &prepared.ai_policy.policy,
    });
    let Some((client, request, provider_family)) =
        build_llm_request(state, &prompt, &model, &system, &[], &[], &[], None)
    else {
        return DecisionAnswer {
            decision: None,
            usage: None,
            model,
            provider_family: "local",
            latency_ms: elapsed_ms(started),
            decision_id: Uuid::now_v7(),
        };
    };
    let request = request.with_response_format(JsonResponseFormat::schema(
        "decision",
        response_schema(&prepared.candidates),
    ));
    let completion = client
        .complete_json(&request, JsonCallLimits::default())
        .await;
    let latency_ms = elapsed_ms(started);
    let decision = completion.as_ref().ok().and_then(|done| {
        parse_decision(
            &done.value,
            &prepared.candidates,
            &prepared.ai_policy.policy.topics,
        )
    });
    DecisionAnswer {
        decision,
        usage: completion.ok().map(|done| done.usage),
        model,
        provider_family,
        latency_ms,
        decision_id: Uuid::now_v7(),
    }
}

/// Records the call's cost after it finished, in its own transaction.
///
/// Accounting never fails the turn: the answer the caller already paid for matters more than a
/// missing usage row, which is logged instead.
async fn record_decision_usage(
    state: &AppState,
    principal: &Principal,
    prepared: &PreparedTurn,
    call: &DecisionAnswer,
) {
    let Some(usage) = call.usage else {
        return;
    };
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        tracing::warn!("decision usage transaction unavailable");
        return;
    };
    let recorded = record_side_usage(
        &mut tx,
        SideUsage {
            agent_id: None,
            is_incognito: prepared.is_incognito,
            provider_family: call.provider_family,
            catalog_model: &call.model,
            purpose: UsagePurpose::Decision,
        },
        usage,
    )
    .await;
    if let Err(error) = recorded {
        tracing::warn!(error = ?error, "decision usage record failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        tracing::warn!(error = ?error, "decision usage commit failed");
    }
}

fn elapsed_ms(started: Instant) -> i32 {
    i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX)
}

/// The model one decision call uses: `RANTAI_LLM_DECISION_MODEL`, else the `nano` alias (§5).
fn decision_model(state: &AppState) -> String {
    std::env::var("RANTAI_LLM_DECISION_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| resolve_model_for_turn(state, Some("nano"), false))
}

/// Turns the prepared turn plus the optional call into the answer for this run.
fn assemble(prepared: &PreparedTurn, answer: Option<&DecisionAnswer>) -> RoutedTurn {
    let verdict = policy_verdict(
        answer.and_then(|call| call.decision.as_ref()),
        &prepared.ai_policy.policy.topics,
    );
    let policy_action = policy_action(&verdict);
    let categories = verdict_categories(&verdict);
    let blocked_reason = match &verdict {
        PolicyVerdict::Block { categories } => Some(block_reason(categories)),
        _ => None,
    };
    let route = choose_route(prepared, answer.and_then(|call| call.decision.as_ref()));
    let primary = route.as_ref().map(|chosen| chosen.primary.as_uuid());
    let alternate = route
        .as_ref()
        .and_then(|chosen| chosen.alternate)
        .map(AgentId::as_uuid);
    let name = primary.and_then(|id| prepared.names.get(&id).cloned());
    RoutedTurn {
        agent_id: primary,
        agent_name: name,
        // A fixed chat with no agent at all (a generic Just Chat thread) still names no agent: the
        // row stays as it was before routing existed.
        step: route.as_ref().map_or(STEP_NAMED, |chosen| chosen.step),
        alternate_agent_id: alternate,
        is_auto: prepared.mode == MODE_AUTO,
        blocked_reason,
        policy_action,
        categories,
        answering_agents: route
            .iter()
            .flat_map(|chosen| chosen.answering.iter().map(|id| id.as_uuid()))
            .collect(),
        confidence: answer
            .map(|_| f64_to_f32(route.as_ref().map_or(0.0, |chosen| chosen.confidence))),
        policy_version: prepared.ai_policy.version,
        decision_model: answer.map_or_else(String::new, |call| call.model.clone()),
        latency_ms: answer.map(|call| call.latency_ms),
        decision_id: answer.map(|call| call.decision_id),
        has_decision: answer.is_some(),
    }
}

/// The turn never got as far as choosing: the L0 layer refuses it.
fn skipped_turn(prepared: &PreparedTurn) -> RoutedTurn {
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
        latency_ms: None,
        decision_id: None,
        has_decision: false,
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
    // A named agent is final and the router is skipped (§3.1 step 1).
    if let Some(named) = prepared.named_agent.or(prepared.bound_agent) {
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
        RouteStep::Tie { .. } => STEP_TIE,
    };
    let alternate = match outcome.step {
        RouteStep::Tie { second, .. } => Some(second),
        _ => None,
    };
    Chosen {
        primary: outcome.primary,
        step,
        alternate,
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
        let owned: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM chat_sessions \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if owned.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        // Same bar as starting a chat on the agent: it must be published and visible to the caller.
        load_agent(&mut tx, principal.user_id, body.agent_id).await?;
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

    fn card(name: &str, default: bool) -> Candidate {
        Candidate {
            agent_id: AgentId::new(),
            name: name.to_owned(),
            description: "answers from documents".to_owned(),
            examples: vec!["What does our policy say?".to_owned()],
            capabilities: "1 knowledge base".to_owned(),
            can_write: false,
            is_default: default,
        }
    }

    #[test]
    fn a_small_pool_is_left_alone() {
        let cards: Vec<Candidate> = (0..POOL_PREFILTER_OVER).map(|_| card("a", false)).collect();
        assert_eq!(prefilter("anything", cards.clone()).len(), cards.len());
    }

    #[test]
    fn a_large_pool_keeps_eight_and_always_the_default() {
        let mut cards: Vec<Candidate> = (0..20).map(|_| card("specialist", false)).collect();
        let default = card("Just Chat", true);
        let default_id = default.agent_id;
        cards.push(default);
        let kept = prefilter("leave policy", cards);
        assert_eq!(kept.len(), POOL_PREFILTER_KEEP);
        assert!(kept.iter().any(|card| card.agent_id == default_id));
    }

    #[test]
    fn an_unknown_capability_class_counts_as_writing() {
        assert!(can_write_class("unknown"));
        assert!(can_write_class("write"));
        assert!(can_write_class("destructive"));
        assert!(!can_write_class("read_only"));
    }

    #[test]
    fn the_capability_line_says_what_the_agent_can_use() {
        assert_eq!(
            capabilities_line(2, &["send_email".to_owned()], 0, true),
            "2 knowledge bases · tools: send_email · can act"
        );
        assert_eq!(
            capabilities_line(0, &[], 0, false),
            "no knowledge bases or tools"
        );
        assert_eq!(
            capabilities_line(1, &[], 1, true),
            "1 knowledge base · 1 workflows · can act"
        );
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

    #[test]
    fn the_route_frame_is_absent_when_no_agent_was_chosen() {
        let prepared = PreparedTurn {
            mode: MODE_AUTO,
            is_incognito: false,
            ai_policy: TenantAiPolicy::default_document(),
            needs_decision: false,
            named_agent: None,
            bound_agent: None,
            current_agent: None,
            default_agent_id: Uuid::now_v7(),
            candidates: Vec::new(),
            names: HashMap::new(),
            history: Vec::new(),
        };
        assert!(skipped_turn(&prepared).frame().is_none());
    }
}
