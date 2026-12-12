//! The pure half of the decision engine: the prompt one call reads, and the code that turns its
//! answer into a route and a policy verdict (`docs/design/decision-engine.md` §3, §5, §6).
//!
//! One call per turn answers both questions, because the tenant's topic policy is nearly free once
//! the call is already running (§4). Nothing here does I/O: the caller renders the prompt with
//! [`build_messages`], sends it with the schema from [`response_schema`], and hands the raw JSON
//! back to [`parse_decision`].
//!
//! There are two backends and both end in the same [`Decision`] (§5.1): the language model above,
//! and a decision model that answers typed questions instead of writing JSON.
//! [`build_decisions_request`] renders that second call and [`parse_decisions_response`] reads it,
//! so stickiness, the confidence floor, ties and the policy verdict are one code path whichever
//! backend answered.
//!
//! The model's answer is data, never authority:
//!
//! - [`parse_decision`] keeps only agents the caller listed as candidates, so a turn that talks the
//!   model into naming another agent cannot escape the pool (§3.3, §8). [`parse_decisions_response`]
//!   gets the same property from the other direction: the request carries labelled options, not
//!   ids, and [`DecisionOptions`] is the only map from an answer back to an agent.
//! - [`resolve_route`] applies the confidence floor, stickiness and the tie rules, and every route
//!   *choice* it takes is an agent from the candidate list or the tenant default, never anything
//!   else. The only other agent it can return is the one the session already had, which is kept,
//!   not granted.
//! - [`policy_verdict`] bounds the model's judgement by the tenant's guard mode; a model "allow"
//!   never unlocks anything, and a block is acted on only as far as the mode allows.
//! - A missing, refused or malformed answer is never "no switch" and never "safe". Both parsers
//!   return `None` or an empty ranking, and the caller takes the §3.1 fallback with an `unknown`
//!   policy verdict.
//!
//! **A named agent skips routing, not the call.** An @mention, a pick in the agent picker or a chat
//! started from an agent's page is final (§3.1 step 1). The caller then skips [`resolve_route`] and
//! still calls [`policy_verdict`] with the same decision, because L1 is fused into this call and a
//! block has to land even when the user named the agent.
//!
//! `Decision::route.switch` is the model's own "this needs another agent" flag. It is parsed and
//! reported, but it does not gate the route: §3.1 turns the decision into a single confidence
//! threshold, and two checks that can disagree would make a confident switch wait on a flag the
//! same model may have set to false.

mod candidate;
mod decisions_api;
mod parse;
mod policy;
mod prompt;
mod route;
mod schema;

pub use candidate::{Candidate, DecisionInput, Role};
pub use decisions_api::{
    AGENT_QUESTION, DecisionOptions, DecisionsRequest, INJECTION_QUESTION, MAX_AGENT_OPTIONS,
    MAX_CHOICE_OPTIONS, POLICY_PROBABILITY_THRESHOLD, TOPIC_NONE, TOPIC_QUESTION,
    build_decisions_request, complete_abstention, parse_decisions_response,
};
pub use parse::{
    Decision, ModelPolicy, ModelVerdict, PolicyCategory, RankedChoice, RouteChoice, RouteRanking,
    parse_decision,
};
pub use policy::{PolicyVerdict, policy_verdict};
pub use prompt::{
    USER_MESSAGE_CLOSE, USER_MESSAGE_OPEN, build_messages, questions_revs, system_prompt_rev,
};
pub use route::{RouteContext, RouteOutcome, RouteStep, resolve_route};
pub use schema::{AGENT_DEFAULT, response_schema};

/// The most route choices kept from one answer (§5: at most two).
pub const MAX_ROUTE_CHOICES: usize = 2;

/// A rewritten turn longer than this is cut; the schema asks the model for 300.
pub const MAX_STANDALONE_QUERY_CHARS: usize = 300;

/// Turns of history the call sees. More than four turns costs tokens without improving the route,
/// and a long tail is where an old injected instruction hides.
pub const MAX_HISTORY_TURNS: usize = 4;

/// Characters kept per history turn. A turn is context, not the question.
pub const MAX_HISTORY_CHARS: usize = 500;

/// Below this confidence the model has not found a specialist (§3.1 step 5), and the turn stays
/// where it is.
pub const CONFIDENCE_FLOOR: f64 = 0.5;

/// Cuts `text` to `max` characters, counting characters rather than bytes so a multi-byte
/// Indonesian or emoji turn is never split mid-character.
pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod test_support;
