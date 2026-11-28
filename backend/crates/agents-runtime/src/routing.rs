//! Deterministic Auto-Agent routing over agent cards.
//!
//! Cosine similarity over term-frequency vectors is the primary signal; a
//! lexical Jaccard overlap is the fallback when cosine is zero. Ties resolve by
//! `AgentId` so the same workspace always routes the same way.

use std::collections::BTreeMap;

use agents_kernel::AgentId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentCard {
    pub agent_id: AgentId,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoutingConfig {
    /// Minimum score required to prefer a specialist over the default assistant.
    pub similarity_threshold: f64,
    pub default_agent_id: AgentId,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteDecision {
    Matched { agent_id: AgentId, score: f64 },
    Default { agent_id: AgentId },
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn term_frequencies(tokens: &[String]) -> BTreeMap<String, f64> {
    let mut counts: BTreeMap<String, f64> = BTreeMap::new();
    for token in tokens {
        let entry = counts.entry(token.clone()).or_insert(0.0);
        *entry += 1.0;
    }
    counts
}

fn cosine_similarity(left: &BTreeMap<String, f64>, right: &BTreeMap<String, f64>) -> f64 {
    let mut dot = 0.0;
    let mut left_norm = 0.0;
    let mut right_norm = 0.0;
    for (term, weight) in left {
        left_norm += weight * weight;
        if let Some(other) = right.get(term) {
            dot += weight * other;
        }
    }
    for weight in right.values() {
        right_norm += weight * weight;
    }
    let denominator = left_norm.sqrt() * right_norm.sqrt();
    if denominator == 0.0 {
        0.0
    } else {
        dot / denominator
    }
}

fn lexical_overlap(query: &[String], card: &[String]) -> f64 {
    let query_terms: BTreeMap<&str, ()> = query.iter().map(|token| (token.as_str(), ())).collect();
    let card_terms: BTreeMap<&str, ()> = card.iter().map(|token| (token.as_str(), ())).collect();
    if query_terms.is_empty() || card_terms.is_empty() {
        return 0.0;
    }
    let shared = query_terms
        .keys()
        .filter(|term| card_terms.contains_key(*term))
        .count();
    let union = query_terms.len() + card_terms.len() - shared;
    if union == 0 {
        0.0
    } else {
        shared as f64 / union as f64
    }
}

fn card_tokens(card: &AgentCard) -> Vec<String> {
    let mut tokens = tokenize(&card.name);
    tokens.extend(tokenize(&card.description));
    for tag in &card.tags {
        tokens.extend(tokenize(tag));
    }
    tokens
}

/// Routes a user query to the best specialist, or to the default assistant.
#[must_use]
pub fn route(query: &str, cards: &[AgentCard], config: RoutingConfig) -> RouteDecision {
    let query_tokens = tokenize(query);
    let query_vector = term_frequencies(&query_tokens);
    let mut best: Option<(f64, AgentId)> = None;

    for card in cards {
        let card_tokens = card_tokens(card);
        let cosine = cosine_similarity(&query_vector, &term_frequencies(&card_tokens));
        let score = if cosine == 0.0 {
            lexical_overlap(&query_tokens, &card_tokens)
        } else {
            cosine
        };
        let replace = match best {
            Some((best_score, best_id)) => {
                score > best_score || (score == best_score && card.agent_id < best_id)
            }
            None => true,
        };
        if replace {
            best = Some((score, card.agent_id));
        }
    }

    match best {
        Some((score, agent_id)) if score >= config.similarity_threshold => {
            RouteDecision::Matched { agent_id, score }
        }
        _ => RouteDecision::Default {
            agent_id: config.default_agent_id,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(agent_id: AgentId, name: &str, description: &str) -> AgentCard {
        AgentCard {
            agent_id,
            name: name.to_owned(),
            description: description.to_owned(),
            tags: vec!["billing".to_owned()],
        }
    }

    fn matched_id(decision: RouteDecision) -> Option<AgentId> {
        match decision {
            RouteDecision::Matched { agent_id, .. } => Some(agent_id),
            RouteDecision::Default { .. } => None,
        }
    }

    #[test]
    fn picks_the_specialist_and_falls_back_deterministically() {
        let default_id = AgentId::new();
        let billing_id = AgentId::new();
        let cards = vec![
            card(
                billing_id,
                "BillingAgent",
                "handles invoices refunds payments",
            ),
            card(
                AgentId::new(),
                "SupportAgent",
                "handles customer support tickets",
            ),
        ];
        let config = RoutingConfig {
            similarity_threshold: 0.2,
            default_agent_id: default_id,
        };
        assert_eq!(
            matched_id(route("refunds invoices", &cards, config)),
            Some(billing_id)
        );
        assert_eq!(
            route("zzz qqq unrelated", &cards, config),
            RouteDecision::Default {
                agent_id: default_id
            }
        );
    }

    #[test]
    fn equal_scores_choose_the_lowest_agent_id() {
        let default_id = AgentId::new();
        let first = AgentId::new();
        let second = AgentId::new();
        let lower = if first < second { first } else { second };
        let cards = vec![
            card(first, "Twin", "identical"),
            card(second, "Twin", "identical"),
        ];
        let config = RoutingConfig {
            similarity_threshold: 0.1,
            default_agent_id: default_id,
        };
        assert_eq!(matched_id(route("identical", &cards, config)), Some(lower));
    }
}
