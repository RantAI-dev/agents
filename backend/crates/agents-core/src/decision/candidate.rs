//! What the decision call is given: the candidate cards, the conversation so far and the tenant
//! policy. Plain data with no behaviour, so the caller can build it from a database read and drop
//! it again before the call returns.

use agents_kernel::AgentId;

use crate::ai_policy::AiPolicy;

/// Who said a line of the conversation. Only the last few turns travel with the call, so this names
/// the speaker rather than replaying a full transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One agent the user may run, as the router sees it (§3.2). It comes from the published
/// `route_card`, so a change to how an agent is matched goes through publish like any other change.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub agent_id: AgentId,
    pub name: String,
    pub description: String,
    /// Three to eight example prompts in Bahasa Indonesia and English. The strongest signal on the
    /// card, so an empty list is a weak card rather than an error.
    pub examples: Vec<String>,
    /// One line: the knowledge bases and tools this agent can use.
    pub capabilities: String,
    /// Has a tool that changes data outside RantAI (sends mail, opens a ticket). It is the tie
    /// rule's input (§3.5): two agents that can both act must never run together, so this means
    /// "can act", not "can call a tool".
    pub can_write: bool,
    /// The tenant's default assistant. It is described as the fallback and wins only when no
    /// specialist fits (§6).
    pub is_default: bool,
}

/// Everything one decision call is built from.
#[derive(Debug, Clone, Copy)]
pub struct DecisionInput<'a> {
    pub candidates: &'a [Candidate],
    /// The session's agent for this turn, when it has one. An Auto session keeps it as the default
    /// until another agent is clearly better (§3.1 step 2).
    pub current_agent: Option<AgentId>,
    /// The turns before this one, oldest first. Only the last [`super::MAX_HISTORY_TURNS`] are sent.
    pub history: &'a [(Role, String)],
    pub user_text: &'a str,
    pub policy: &'a AiPolicy,
}

/// The card for an id, when the caller listed it. A route may only name an id from this list, so
/// `None` here is the pool-escape case the caller must refuse rather than the nearest match.
pub(crate) fn card(candidates: &[Candidate], agent_id: AgentId) -> Option<&Candidate> {
    candidates.iter().find(|c| c.agent_id == agent_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_found_by_id_and_a_foreign_id_is_not() {
        let candidates = [super::super::test_support::agent("Contract reviewer")];
        let known = candidates.first().map(|c| c.agent_id).unwrap_or_default();
        assert!(card(&candidates, known).is_some());
        assert!(card(&candidates, AgentId::new()).is_none());
    }

    #[test]
    fn roles_render_as_the_words_the_prompt_uses() {
        assert_eq!(Role::User.label(), "user");
        assert_eq!(Role::Assistant.label(), "assistant");
    }
}
