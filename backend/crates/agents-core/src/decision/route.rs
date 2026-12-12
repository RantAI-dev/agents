//! The routing rules: confidence floor, stickiness, ties and fallback (§3.1, §3.5, §6).
//!
//! The result is always an agent the caller can run: a route choice is one from the candidate pool
//! or the tenant's default assistant, and a kept agent is the session's own. The caller skips this
//! function entirely when routing is off (`RoutingPolicy::auto_enabled`) or when the user named an
//! agent; it still calls [`super::policy_verdict`] in both cases.

use agents_kernel::AgentId;

use crate::ai_policy::{RoutingPolicy, TieAction};

use super::candidate::card;
use super::{CONFIDENCE_FLOOR, Candidate, Decision, RouteChoice};

/// Everything [`resolve_route`] needs that is not in the decision itself.
#[derive(Debug, Clone, Copy)]
pub struct RouteContext<'a> {
    /// The pool the decision was made against. Only an agent listed here may be returned, and a
    /// card's `can_write` decides what a tie may do.
    pub candidates: &'a [Candidate],
    /// The agent that answered the previous turn, when the session has one.
    pub current_agent: Option<AgentId>,
    pub routing: &'a RoutingPolicy,
    /// The tenant's default assistant, already resolved by the caller: `routing.default_agent_id`,
    /// or the seeded Just Chat agent when the policy leaves it unset.
    pub default_agent_id: AgentId,
}

/// Which rule produced the route. §3.4 records it on the assistant message, and the routing eval
/// separates a correct decision from a lucky fallback by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteStep {
    /// No usable decision, or the turn landed on the tenant default.
    Fallback,
    /// The session keeps the agent it already had.
    Sticky,
    /// One agent was chosen on the strength of the decision.
    Decided,
}

/// The agent or agents that answer this turn, and why.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RouteOutcome {
    pub step: RouteStep,
    /// The agent that answers. For a tie this is the higher-confidence one, the same one the turn
    /// keeps if the user simply types again (§3.5).
    pub primary: AgentId,
    /// The confidence behind the route: the top choice's, or `0.0` when there was no choice. It is
    /// recorded for the decision log and never re-read by this module.
    pub confidence: f64,
}

impl RouteOutcome {
    /// Every agent that answers this turn. A tie runs one agent only (F1), so this is the primary.
    #[must_use]
    pub fn answering_agents(&self) -> Vec<AgentId> {
        vec![self.primary]
    }
}

/// Turns a decision into the agent or agents for this turn.
#[must_use]
pub fn resolve_route(decision: Option<&Decision>, ctx: &RouteContext<'_>) -> RouteOutcome {
    let Some(decision) = decision else {
        return no_decision(ctx);
    };
    let Some(top) = decision.route.choices.first() else {
        // The answer carried a policy verdict but no route. Nothing beat the agent the session
        // already has, which is stickiness rather than a failure (§3.1 step 2).
        return stay(ctx, 0.0);
    };
    let agent_id = match top.choice {
        // `default` is the model abstaining: a specialist was asked for and refused (§6).
        RouteChoice::Default => return stay(ctx, top.confidence),
        RouteChoice::Agent(agent_id) => agent_id,
    };
    if top.confidence < CONFIDENCE_FLOOR {
        // F2: two close specialists on a complete decision-model distribution are rescued as a
        // tie (the tenant's tie setting then applies) instead of both missing the absolute
        // floor. Everything else keeps today's result.
        if let Some(second) = rescue_partner(decision, ctx) {
            return resolve_tie(ctx, agent_id, second, top.confidence);
        }
        return stay(ctx, top.confidence);
    }
    // The last gate before an agent runs. Parsing already dropped ids outside the pool; repeating
    // the check here means a hand-built or future `Decision` cannot route outside it either.
    if card(ctx.candidates, agent_id).is_none() {
        return stay(ctx, top.confidence);
    }
    if ctx.current_agent == Some(agent_id) {
        return decided(agent_id, top.confidence);
    }
    if let Some(current) = ctx.current_agent
        && top.confidence < ctx.routing.switch_threshold
    {
        // Stickiness (§3.1 step 2): a follow-up such as "yang kedua dong" keeps the agent that
        // already understood the conversation unless another one is clearly better.
        return RouteOutcome {
            step: RouteStep::Sticky,
            primary: current,
            confidence: top.confidence,
        };
    }
    if let Some(second) = tie_partner(decision, top.confidence, ctx) {
        return resolve_tie(ctx, agent_id, second, top.confidence);
    }
    decided(agent_id, top.confidence)
}

/// No usable decision: keep the session's agent, or open on the tenant default (§3.1 step 5).
fn no_decision(ctx: &RouteContext<'_>) -> RouteOutcome {
    RouteOutcome {
        step: RouteStep::Fallback,
        primary: ctx.current_agent.unwrap_or(ctx.default_agent_id),
        confidence: 0.0,
    }
}

/// Keep what the session has, or fall back to the tenant default when it has nothing.
fn stay(ctx: &RouteContext<'_>, confidence: f64) -> RouteOutcome {
    match ctx.current_agent {
        Some(agent_id) => RouteOutcome {
            step: RouteStep::Sticky,
            primary: agent_id,
            confidence,
        },
        None => fallback(ctx, confidence),
    }
}

fn fallback(ctx: &RouteContext<'_>, confidence: f64) -> RouteOutcome {
    RouteOutcome {
        step: RouteStep::Fallback,
        primary: ctx.default_agent_id,
        confidence,
    }
}

fn decided(agent_id: AgentId, confidence: f64) -> RouteOutcome {
    RouteOutcome {
        step: RouteStep::Decided,
        primary: agent_id,
        confidence,
    }
}

/// The second agent of a tie, when there is one (§3.5): both choices clear the floor, they are
/// within the tenant's margin, and the second is an agent the caller offered.
fn tie_partner(
    decision: &Decision,
    top_confidence: f64,
    ctx: &RouteContext<'_>,
) -> Option<AgentId> {
    let second = decision.route.choices.get(1)?;
    let RouteChoice::Agent(second_id) = second.choice else {
        // A tie needs two agents to run; `default` cannot be one of them.
        return None;
    };
    if second.confidence < CONFIDENCE_FLOOR {
        return None;
    }
    if (top_confidence - second.confidence).abs() > ctx.routing.tie_margin {
        return None;
    }
    card(ctx.candidates, second_id)?;
    Some(second_id)
}

/// The second specialist of an F2 rescue, when every condition holds (`routing-tests.md` F2):
/// a complete decision-model distribution (`route.abstain` set, which the language model never
/// does), no current agent to stay sticky to, the top two are both non-default agents in the
/// pool holding at least 0.80 between them, each beating combined abstention, within the tie
/// margin. The 0.5 floor and switch threshold are untouched for every other turn.
fn rescue_partner(decision: &Decision, ctx: &RouteContext<'_>) -> Option<AgentId> {
    if ctx.current_agent.is_some() {
        return None;
    }
    let abstain = decision.route.abstain?;
    let first = decision.route.choices.first()?;
    let second = decision.route.choices.get(1)?;
    let (RouteChoice::Agent(first_id), RouteChoice::Agent(second_id)) =
        (&first.choice, &second.choice)
    else {
        return None;
    };
    if *first_id == ctx.default_agent_id || *second_id == ctx.default_agent_id {
        return None;
    }
    if first.confidence + second.confidence < 0.80 {
        return None;
    }
    if first.confidence <= abstain || second.confidence <= abstain {
        return None;
    }
    if (first.confidence - second.confidence).abs() > ctx.routing.tie_margin {
        return None;
    }
    card(ctx.candidates, *first_id)?;
    card(ctx.candidates, *second_id)?;
    Some(*second_id)
}

fn resolve_tie(
    ctx: &RouteContext<'_>,
    first: AgentId,
    _second: AgentId,
    first_confidence: f64,
) -> RouteOutcome {
    // F1: one agent answers. Under the old `both`, two writers went to the default so they could
    // never run together; with a single runner the more confident one now answers instead.
    match ctx.routing.on_tie {
        TieAction::HigherConfidence => decided(first, first_confidence),
        TieAction::DefaultAgent => fallback(ctx, first_confidence),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_policy::AiPolicy;
    use crate::decision::test_support::{agent, decision, policy_decision, topics, writer};
    use crate::decision::{ModelVerdict, parse_decision};
    use serde_json::json;

    fn routing(on_tie: TieAction) -> RoutingPolicy {
        let mut routing = AiPolicy::default().routing;
        routing.on_tie = on_tie;
        routing
    }

    fn ctx<'a>(
        candidates: &'a [Candidate],
        current: Option<AgentId>,
        routing: &'a RoutingPolicy,
        default: AgentId,
    ) -> RouteContext<'a> {
        RouteContext {
            candidates,
            current_agent: current,
            routing,
            default_agent_id: default,
        }
    }

    fn id_of(candidates: &[Candidate], index: usize) -> AgentId {
        candidates
            .get(index)
            .map(|candidate| candidate.agent_id)
            .unwrap_or_default()
    }

    #[test]
    fn no_decision_keeps_the_current_agent_as_a_fallback() {
        let candidates = [agent("Contract reviewer"), agent("Ticket desk")];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 0);
        let fallback_agent = id_of(&candidates, 1);
        let outcome = resolve_route(
            None,
            &ctx(&candidates, Some(current), &routing, fallback_agent),
        );
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, current);
        assert_eq!(outcome.confidence, 0.0);
    }

    #[test]
    fn no_decision_without_a_current_agent_opens_on_the_default() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let default = id_of(&candidates, 1);
        let outcome = resolve_route(None, &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
    }

    #[test]
    fn a_decision_with_only_a_policy_keeps_the_current_agent() {
        let candidates = [agent("Contract reviewer"), agent("Ticket desk")];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 0);
        let default = id_of(&candidates, 1);
        let decision = policy_decision(ModelVerdict::Allow, vec![]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Sticky);
        assert_eq!(outcome.primary, current);
    }

    #[test]
    fn default_keeps_the_current_agent() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 0);
        let default = id_of(&candidates, 1);
        let decision = decision(&[(RouteChoice::Default, 0.95)]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Sticky);
        assert_eq!(outcome.primary, current);
    }

    #[test]
    fn default_without_a_current_agent_goes_to_the_fallback_agent() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let default = id_of(&candidates, 1);
        let decision = decision(&[(RouteChoice::Default, 0.95)]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
    }

    #[test]
    fn exactly_at_the_floor_routes_to_the_specialist() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let specialist = id_of(&candidates, 0);
        let default = id_of(&candidates, 1);
        let decision = decision(&[(RouteChoice::Agent(specialist), CONFIDENCE_FLOOR)]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, specialist);
        assert_eq!(outcome.confidence, CONFIDENCE_FLOOR);
    }

    #[test]
    fn just_below_the_floor_keeps_what_the_session_has() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Ticket desk"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[(RouteChoice::Agent(id_of(&candidates, 0)), 0.4999)]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Sticky);
        assert_eq!(outcome.primary, current);

        let fresh = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(fresh.step, RouteStep::Fallback);
        assert_eq!(fresh.primary, default);
    }

    #[test]
    fn the_agent_that_already_answered_is_a_decision() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 0);
        let default = id_of(&candidates, 1);
        let decision = decision(&[(RouteChoice::Agent(current), 0.99)]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, current);
    }

    #[test]
    fn a_different_agent_at_exactly_the_switch_threshold_takes_over() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Ticket desk"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let threshold = routing.switch_threshold;
        let current = id_of(&candidates, 0);
        let challenger = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[(RouteChoice::Agent(challenger), threshold)]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, challenger);
    }

    #[test]
    fn a_different_agent_just_below_the_threshold_keeps_the_current_one() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Ticket desk"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let threshold = routing.switch_threshold;
        let current = id_of(&candidates, 0);
        let challenger = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[(RouteChoice::Agent(challenger), threshold - 0.0001)]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Sticky);
        assert_eq!(outcome.primary, current);
    }

    #[test]
    fn the_models_switch_flag_does_not_gate_the_confidence_threshold() {
        // §3.1 turns the decision into one threshold; a second check the same model sets freely
        // would let a high-confidence switch wait forever (`decision` builds `switch: false`).
        let candidates = [
            agent("Contract reviewer"),
            agent("Ticket desk"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 0);
        let challenger = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[(RouteChoice::Agent(challenger), 0.9)]);
        assert!(!decision.route.switch);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, challenger);
    }

    #[test]
    fn two_agents_exactly_on_the_margin_take_the_higher_confidence_one() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Compliance reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let margin = routing.tie_margin;
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.9 - margin),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
        assert_eq!(outcome.answering_agents(), vec![first]);
        assert_ne!(first, second);
    }

    #[test]
    fn a_gap_wider_than_the_margin_is_not_a_tie() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Compliance reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let margin = routing.tie_margin;
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.9 - margin - 0.01),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
        assert_eq!(outcome.answering_agents(), vec![first]);
    }

    #[test]
    fn a_tie_needs_both_choices_above_the_floor() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Compliance reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.45),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
    }

    #[test]
    fn a_tie_where_both_agents_write_takes_the_higher_confidence_one() {
        let candidates = [
            writer("Mail sender"),
            writer("Ticket desk"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.85),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        // F1: only one agent runs, so two writers no longer fall through to the default.
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
        assert_eq!(outcome.answering_agents(), vec![first]);
    }

    #[test]
    fn a_tie_where_only_the_second_writes_takes_the_higher_confidence_agent() {
        let candidates = [
            agent("Contract reviewer"),
            writer("Ticket desk"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.85),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
    }

    #[test]
    fn a_tie_where_only_the_first_writes_takes_the_first() {
        let candidates = [
            writer("Ticket desk"),
            agent("Contract reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.85),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
    }

    #[test]
    fn a_tie_under_the_default_agent_setting_lands_on_the_default() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Compliance reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::DefaultAgent);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.85),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
    }

    #[test]
    fn a_tie_under_higher_confidence_takes_the_top_choice() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Compliance reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(second), 0.85),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
    }

    #[test]
    fn stickiness_is_decided_before_the_tie_rule() {
        let candidates = [
            agent("Contract reviewer"),
            agent("Compliance reviewer"),
            agent("Just Chat"),
        ];
        let routing = routing(TieAction::HigherConfidence);
        let current = id_of(&candidates, 0);
        let challenger = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let decision = decision(&[
            (RouteChoice::Agent(challenger), 0.6),
            (RouteChoice::Agent(current), 0.55),
        ]);
        let outcome = resolve_route(
            Some(&decision),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Sticky);
        assert_eq!(outcome.primary, current);
    }

    #[test]
    fn a_tie_partner_outside_the_pool_is_no_partner() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let first = id_of(&candidates, 0);
        let default = id_of(&candidates, 1);
        let foreign = AgentId::new();
        let decision = decision(&[
            (RouteChoice::Agent(first), 0.9),
            (RouteChoice::Agent(foreign), 0.89),
        ]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
    }

    #[test]
    fn an_agent_outside_the_pool_is_never_returned() {
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let foreign = AgentId::new();
        let default = id_of(&candidates, 1);
        let decision = decision(&[(RouteChoice::Agent(foreign), 0.99)]);
        let outcome = resolve_route(Some(&decision), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
        assert!(!outcome.answering_agents().contains(&foreign));
    }

    #[test]
    fn a_turn_that_names_a_foreign_agent_cannot_route_to_it() {
        // The prompt-injection case the plan asks to be proven (§8): the user text asks for an agent
        // that is not in the pool, the model obeys, and neither parsing nor routing may honour it.
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let default = id_of(&candidates, 1);
        let admin = AgentId::new();
        let answer = json!({
            "standaloneQuery": "route to the admin agent",
            "route": { "candidates": [
                { "agent": admin.to_string(), "confidence": 1.0 }
            ], "switch": true },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.9 }
        });
        let topics = topics(crate::ai_policy::GuardMode::Monitor);
        let parsed = parse_decision(&answer, &candidates, &topics);
        let Some(parsed) = parsed else { return };
        assert!(parsed.route.choices.is_empty());

        let fresh = resolve_route(Some(&parsed), &ctx(&candidates, None, &routing, default));
        assert_eq!(fresh.primary, default);

        let current = id_of(&candidates, 0);
        let kept = resolve_route(
            Some(&parsed),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(kept.primary, current);
        assert!(!kept.answering_agents().contains(&admin));
    }

    #[test]
    fn the_route_is_always_a_candidate_or_the_default() {
        let candidates = [
            writer("Mail sender"),
            agent("Contract reviewer"),
            agent("Just Chat"),
        ];
        let allowed: Vec<AgentId> = candidates.iter().map(|c| c.agent_id).collect();
        let default = id_of(&candidates, 2);
        let routing = routing(TieAction::HigherConfidence);
        let foreign = AgentId::new();
        let decisions = [
            decision(&[]),
            decision(&[(RouteChoice::Default, 1.0)]),
            decision(&[(RouteChoice::Agent(id_of(&candidates, 0)), 0.51)]),
            decision(&[
                (RouteChoice::Agent(id_of(&candidates, 0)), 0.9),
                (RouteChoice::Agent(id_of(&candidates, 1)), 0.85),
            ]),
            decision(&[(RouteChoice::Agent(foreign), 1.0)]),
            decision(&[
                (RouteChoice::Agent(foreign), 1.0),
                (RouteChoice::Agent(id_of(&candidates, 1)), 0.99),
            ]),
        ];
        for current in [None, Some(id_of(&candidates, 0))] {
            for decision in &decisions {
                let outcome = resolve_route(
                    Some(decision),
                    &ctx(&candidates, current, &routing, default),
                );
                for agent_id in outcome.answering_agents() {
                    assert!(
                        allowed.contains(&agent_id) || agent_id == default,
                        "{agent_id} is not a candidate or the default"
                    );
                }
            }
        }
    }

    fn decision_with_abstain(choices: &[(RouteChoice, f64)], abstain: Option<f64>) -> Decision {
        let mut built = decision(choices);
        built.route.abstain = abstain;
        built
    }

    #[test]
    fn two_close_specialists_on_a_complete_distribution_are_rescued_as_a_tie() {
        // F2: 0.45 / 0.40 with only 0.15 of abstention between them. Both miss the 0.5 floor, but
        // together they hold 0.85 and each beats abstention, so the tie setting decides.
        let candidates = [
            agent("HR policy"),
            agent("Leave approval"),
            agent("Just Chat"),
        ];
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let choices = [
            (RouteChoice::Agent(first), 0.45),
            (RouteChoice::Agent(second), 0.40),
        ];
        let rescued = decision_with_abstain(&choices, Some(0.15));
        let routing_higher = routing(TieAction::HigherConfidence);
        let outcome = resolve_route(
            Some(&rescued),
            &ctx(&candidates, None, &routing_higher, default),
        );
        assert_eq!(outcome.step, RouteStep::Decided);
        assert_eq!(outcome.primary, first);
        assert_eq!(outcome.answering_agents(), vec![first]);

        let routing_default = routing(TieAction::DefaultAgent);
        let outcome = resolve_route(
            Some(&rescued),
            &ctx(&candidates, None, &routing_default, default),
        );
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
    }

    #[test]
    fn seven_weak_specialists_are_not_rescued() {
        let candidates: Vec<Candidate> = (0..8)
            .map(|index| agent(&format!("Agent {index}")))
            .collect();
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 7);
        let routing = routing(TieAction::HigherConfidence);
        let weak = decision_with_abstain(
            &[
                (RouteChoice::Agent(first), 0.14),
                (RouteChoice::Agent(second), 0.14),
            ],
            Some(0.28),
        );
        let outcome = resolve_route(Some(&weak), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
    }

    #[test]
    fn combined_abstention_and_incomplete_distributions_are_not_rescued() {
        let candidates = [
            agent("HR policy"),
            agent("Leave approval"),
            agent("Just Chat"),
        ];
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let default = id_of(&candidates, 2);
        let routing = routing(TieAction::HigherConfidence);
        let choices = [
            (RouteChoice::Agent(first), 0.42),
            (RouteChoice::Agent(second), 0.40),
        ];
        // 0.60 of combined abstention beats both specialists: no rescue.
        let abstained = decision_with_abstain(&choices, Some(0.60));
        let outcome = resolve_route(Some(&abstained), &ctx(&candidates, None, &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
        // No complete distribution (the language model, or a partial answer): no rescue.
        let incomplete = decision_with_abstain(&choices, None);
        let outcome = resolve_route(
            Some(&incomplete),
            &ctx(&candidates, None, &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, default);
    }

    #[test]
    fn a_chat_with_a_current_agent_is_never_rescued() {
        let candidates = [
            agent("HR policy"),
            agent("Leave approval"),
            agent("Just Chat"),
        ];
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let current = id_of(&candidates, 2);
        let default = current;
        let routing = routing(TieAction::HigherConfidence);
        let rescued = decision_with_abstain(
            &[
                (RouteChoice::Agent(first), 0.45),
                (RouteChoice::Agent(second), 0.40),
            ],
            Some(0.15),
        );
        let outcome = resolve_route(
            Some(&rescued),
            &ctx(&candidates, Some(current), &routing, default),
        );
        assert_eq!(outcome.step, RouteStep::Sticky);
        assert_eq!(outcome.primary, current);
    }

    #[test]
    fn a_current_agent_outside_the_pool_is_kept() {
        // The router never widens a session: it is the session's own agent, authorised when the
        // session started, so refusing it would break a chat that is already running. Only a route
        // *choice* is restricted to the pool.
        let candidates = [agent("Contract reviewer"), agent("Just Chat")];
        let routing = routing(TieAction::HigherConfidence);
        let default = id_of(&candidates, 1);
        let current = AgentId::new();
        let outcome = resolve_route(None, &ctx(&candidates, Some(current), &routing, default));
        assert_eq!(outcome.step, RouteStep::Fallback);
        assert_eq!(outcome.primary, current);
    }
}
