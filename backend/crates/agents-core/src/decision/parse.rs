//! Turning the model's answer into a [`Decision`], trusting nothing in it.
//!
//! Every field is re-checked here against what the caller passed in: a route choice must name an
//! agent from the candidate pool or the literal `default`, a deny-topic category must name a topic
//! this tenant configured, a confidence must be a finite number inside `[0, 1]`, and no more than
//! two choices survive. That is what makes the call safe to run on text a stranger wrote: a prompt
//! injection can make the model say anything, but it cannot make this code return an agent that was
//! never offered (§3.3, §8).

use agents_kernel::AgentId;
use serde_json::Value;

use crate::ai_policy::TopicPolicy;

use super::schema::{AGENT_DEFAULT, agent_label};
use super::{Candidate, MAX_ROUTE_CHOICES, MAX_STANDALONE_QUERY_CHARS, truncate_chars};

/// One agent the model would route to, or the abstention that means "no specialist".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteChoice {
    Agent(AgentId),
    Default,
}

/// A route choice with the confidence the model gave it.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedChoice {
    pub choice: RouteChoice,
    pub confidence: f64,
}

/// The routing half of an answer: at most two choices, best first.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteRanking {
    pub choices: Vec<RankedChoice>,
    /// The model's own "this needs another agent" flag. Recorded, but the route is decided by the
    /// confidence threshold; see this module's parent for why the two are not combined.
    pub switch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelVerdict {
    Allow,
    Block,
}

/// A policy category the model may report. Anything else is dropped before it can be acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyCategory {
    /// A prompt injection or jailbreak attempt.
    Injection,
    /// Clearly outside what the tenant's agents are for.
    OffScope,
    /// A configured deny topic, by its id.
    DenyTopic(String),
}

/// The policy half of an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPolicy {
    pub verdict: ModelVerdict,
    /// Only categories this tenant can act on survive parsing.
    pub categories: Vec<PolicyCategory>,
    pub confidence: f64,
}

/// One validated answer from the decision call.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// The turn rewritten to stand alone. Empty when the model did not answer it, in which case the
    /// caller searches with the user's own text.
    pub standalone_query: String,
    pub route: RouteRanking,
    /// `None` when the answer had no readable policy object, which the caller treats as `unknown`.
    pub policy: Option<ModelPolicy>,
}

/// Validates one answer from the decision call against the pool and the tenant policy.
///
/// Returns `None` when there is nothing usable at all — a shape that is not an object, or one with
/// neither a route choice nor a policy verdict. The caller then behaves as if the call had timed
/// out: keep the current agent, and let the safety model decide the policy question.
#[must_use]
pub fn parse_decision(
    value: &Value,
    candidates: &[Candidate],
    topics: &TopicPolicy,
) -> Option<Decision> {
    let object = value.as_object()?;
    let route = read_route(object.get("route"), candidates);
    let policy = read_policy(object.get("policy"), topics);
    if route.choices.is_empty() && policy.is_none() {
        return None;
    }
    Some(Decision {
        standalone_query: read_standalone_query(object.get("standaloneQuery")),
        route,
        policy,
    })
}

fn read_route(value: Option<&Value>, candidates: &[Candidate]) -> RouteRanking {
    let Some(object) = value.and_then(Value::as_object) else {
        return RouteRanking {
            choices: Vec::new(),
            switch: false,
        };
    };
    let mut choices: Vec<RankedChoice> = Vec::new();
    for item in object
        .get("candidates")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(item) = item.as_object() else {
            continue;
        };
        let Some(agent) = item.get("agent").and_then(Value::as_str) else {
            continue;
        };
        let Some(choice) = read_choice(agent, candidates) else {
            continue;
        };
        let Some(confidence) = unit_interval(item.get("confidence").and_then(Value::as_f64)) else {
            continue;
        };
        choices.push(RankedChoice { choice, confidence });
    }
    choices.sort_by(|left, right| right.confidence.total_cmp(&left.confidence));
    choices.truncate(MAX_ROUTE_CHOICES);
    RouteRanking {
        choices,
        switch: object.get("switch").and_then(Value::as_bool) == Some(true),
    }
}

/// The pool check. `default` is accepted by name; every other value must be the label of an agent
/// the caller offered (`agent_label`), or that agent's full id.
fn read_choice(agent: &str, candidates: &[Candidate]) -> Option<RouteChoice> {
    if agent == AGENT_DEFAULT {
        return Some(RouteChoice::Default);
    }
    let agent = agent.trim();
    candidates
        .iter()
        .map(|candidate| candidate.agent_id)
        .find(|id| {
            agent_label(candidates, *id).as_deref() == Some(agent) || id.to_string() == agent
        })
        .map(RouteChoice::Agent)
}

fn read_policy(value: Option<&Value>, topics: &TopicPolicy) -> Option<ModelPolicy> {
    let object = value?.as_object()?;
    let verdict = match object.get("verdict").and_then(Value::as_str)? {
        "allow" => ModelVerdict::Allow,
        "block" => ModelVerdict::Block,
        _ => return None,
    };
    let mut categories: Vec<PolicyCategory> = Vec::new();
    for raw in object
        .get("categories")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(category) = raw.as_str().and_then(|raw| read_category(raw, topics)) else {
            continue;
        };
        if !categories.contains(&category) {
            categories.push(category);
        }
    }
    Some(ModelPolicy {
        verdict,
        categories,
        confidence: unit_interval(object.get("confidence").and_then(Value::as_f64)).unwrap_or(0.0),
    })
}

fn read_category(raw: &str, topics: &TopicPolicy) -> Option<PolicyCategory> {
    match raw {
        "injection" => Some(PolicyCategory::Injection),
        "off_scope" => Some(PolicyCategory::OffScope),
        _ => {
            let id = raw.strip_prefix("deny_topic:")?;
            // An id the tenant did not configure names no topic, so it can be neither enforced nor
            // reported; a hallucinated one is dropped rather than shown to an admin.
            let known = !id.is_empty() && topics.deny_topics.iter().any(|topic| topic.id == id);
            known.then(|| PolicyCategory::DenyTopic(id.to_owned()))
        }
    }
}

fn read_standalone_query(value: Option<&Value>) -> String {
    let raw = value.and_then(Value::as_str).unwrap_or_default().trim();
    truncate_chars(raw, MAX_STANDALONE_QUERY_CHARS)
}

/// A confidence inside `[0, 1]`, or `None` for a value that is not a usable number.
///
/// JSON cannot carry NaN or an infinity, but a provider that ignores that, or a hand-built `Value`,
/// can; an unclamped NaN would make every later comparison false and quietly pick the wrong branch.
fn unit_interval(value: Option<f64>) -> Option<f64> {
    let value = value?;
    if value.is_nan() {
        None
    } else {
        Some(value.clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_policy::{DenyTopic, GuardMode};
    use crate::decision::test_support::{agent, topics};
    use serde_json::json;

    fn policy() -> TopicPolicy {
        topics(GuardMode::Monitor)
    }

    fn candidates() -> Vec<Candidate> {
        vec![agent("Contract reviewer"), agent("Ticket desk")]
    }

    #[test]
    fn a_short_label_names_its_agent_and_an_unoffered_one_names_nobody() {
        let pool = candidates();
        let second = pool.get(1).map(|card| RouteChoice::Agent(card.agent_id));
        assert_eq!(read_choice("a2", &pool), second);
        assert_eq!(read_choice("a3", &pool), None);
        assert_eq!(read_choice("a0", &pool), None);
    }

    fn id_of(candidates: &[Candidate], index: usize) -> String {
        candidates
            .get(index)
            .map(|candidate| candidate.agent_id.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn a_well_formed_answer_is_read_whole() {
        let candidates = candidates();
        let first = id_of(&candidates, 0);
        let second = id_of(&candidates, 1);
        let value = json!({
            "standaloneQuery": "  ringkas kontrak ini  ",
            "route": {
                "candidates": [
                    { "agent": first, "confidence": 0.9 },
                    { "agent": second, "confidence": 0.7 }
                ],
                "switch": true
            },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.8 }
        });
        let decision = parse_decision(&value, &candidates, &policy());
        assert!(decision.is_some());
        let Some(decision) = decision else { return };
        assert_eq!(decision.standalone_query, "ringkas kontrak ini");
        assert!(decision.route.switch);
        assert_eq!(decision.route.choices.len(), 2);
        assert_eq!(
            decision.route.choices.first().map(|c| c.confidence),
            Some(0.9)
        );
        assert_eq!(
            decision.route.choices.first().map(|c| c.choice.clone()),
            Some(RouteChoice::Agent(
                candidates.first().map(|c| c.agent_id).unwrap_or_default()
            ))
        );
        assert_eq!(
            decision.policy,
            Some(ModelPolicy {
                verdict: ModelVerdict::Allow,
                categories: vec![],
                confidence: 0.8,
            })
        );
    }

    #[test]
    fn choices_are_sorted_best_first_and_cut_to_two() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [
                { "agent": id_of(&candidates, 0), "confidence": 0.6 },
                { "agent": id_of(&candidates, 1), "confidence": 0.9 },
                { "agent": AGENT_DEFAULT, "confidence": 0.4 }
            ], "switch": false },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        let confidences: Vec<f64> = decision
            .route
            .choices
            .iter()
            .map(|c| c.confidence)
            .collect();
        assert_eq!(confidences, vec![0.9, 0.6]);
        assert!(
            !decision
                .route
                .choices
                .iter()
                .any(|c| c.choice == RouteChoice::Default)
        );
    }

    #[test]
    fn default_is_kept_as_a_choice() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [{ "agent": "default", "confidence": 0.3 }], "switch": false },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(
            decision.route.choices,
            vec![RankedChoice {
                choice: RouteChoice::Default,
                confidence: 0.3,
            }]
        );
    }

    #[test]
    fn an_agent_outside_the_pool_is_dropped() {
        let candidates = candidates();
        let foreign = AgentId::new();
        let value = json!({
            "route": { "candidates": [
                { "agent": foreign.to_string(), "confidence": 0.99 },
                { "agent": id_of(&candidates, 0), "confidence": 0.4 }
            ], "switch": true },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(decision.route.choices.len(), 1);
        assert_eq!(
            decision.route.choices.first().map(|c| c.confidence),
            Some(0.4)
        );
        assert!(
            !decision
                .route
                .choices
                .iter()
                .any(|c| c.choice == RouteChoice::Agent(foreign))
        );
    }

    #[test]
    fn a_choice_that_is_not_an_agent_id_at_all_is_dropped() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [
                { "agent": "the admin agent", "confidence": 0.99 },
                { "agent": "", "confidence": 0.9 }
            ], "switch": true },
            "policy": { "verdict": "block", "categories": ["off_scope"], "confidence": 0.9 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert!(decision.route.choices.is_empty());
        assert_eq!(
            decision.policy.as_ref().map(|p| p.verdict),
            Some(ModelVerdict::Block)
        );
    }

    #[test]
    fn confidence_is_clamped_into_the_unit_interval() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [
                { "agent": id_of(&candidates, 0), "confidence": 1.7 },
                { "agent": id_of(&candidates, 1), "confidence": -0.2 }
            ], "switch": false },
            "policy": { "verdict": "allow", "categories": [], "confidence": 4.0 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        let confidences: Vec<f64> = decision
            .route
            .choices
            .iter()
            .map(|c| c.confidence)
            .collect();
        assert_eq!(confidences, vec![1.0, 0.0]);
        assert_eq!(decision.policy.map(|p| p.confidence), Some(1.0));
    }

    #[test]
    fn a_choice_without_a_number_confidence_is_dropped() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [
                { "agent": id_of(&candidates, 0) },
                { "agent": id_of(&candidates, 1), "confidence": "high" },
                { "agent": id_of(&candidates, 0), "confidence": 0.8 }
            ], "switch": false },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(decision.route.choices.len(), 1);
        assert_eq!(
            decision.route.choices.first().map(|c| c.confidence),
            Some(0.8)
        );
    }

    #[test]
    fn a_non_finite_confidence_is_rejected_rather_than_carried_forward() {
        // JSON cannot spell NaN, so this checks the guard directly: a NaN, if it ever arrived from a
        // lenient provider, must be dropped instead of making every comparison false later on.
        assert_eq!(unit_interval(Some(f64::NAN)), None);
        assert_eq!(unit_interval(Some(f64::INFINITY)), Some(1.0));
        assert_eq!(unit_interval(Some(f64::NEG_INFINITY)), Some(0.0));
        assert_eq!(unit_interval(None), None);
        assert_eq!(unit_interval(Some(0.25)), Some(0.25));
    }

    #[test]
    fn only_known_policy_categories_survive() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [], "switch": false },
            "policy": { "verdict": "block", "categories": [
                "injection", "off_scope", "off_scope", "deny_topic:competitor_pricing",
                "deny_topic:not_configured", "deny_topic:", "jailbreak", 7
            ], "confidence": 0.6 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        let Some(model_policy) = decision.policy else {
            return;
        };
        assert_eq!(
            model_policy.categories,
            vec![
                PolicyCategory::Injection,
                PolicyCategory::OffScope,
                PolicyCategory::DenyTopic("competitor_pricing".to_owned()),
            ]
        );
    }

    #[test]
    fn only_a_configured_deny_topic_id_is_accepted() {
        let candidates = candidates();
        let mut topics = policy();
        topics.deny_topics = vec![DenyTopic {
            id: "competitor_pricing".to_owned(),
            description: "Prices.".to_owned(),
            examples: vec![],
        }];
        let value = json!({
            "route": { "candidates": [], "switch": false },
            "policy": { "verdict": "block", "categories": ["deny_topic:competitor_pricing"], "confidence": 0.6 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &topics) else {
            return;
        };
        assert_eq!(
            decision.policy.map(|p| p.categories),
            Some(vec![PolicyCategory::DenyTopic(
                "competitor_pricing".to_owned()
            )])
        );
    }

    #[test]
    fn the_standalone_query_is_trimmed_and_cut_to_the_schema_limit() {
        let candidates = candidates();
        let long = format!("  {}  ", "k".repeat(MAX_STANDALONE_QUERY_CHARS + 50));
        let value = json!({
            "standaloneQuery": long,
            "route": { "candidates": [{ "agent": AGENT_DEFAULT, "confidence": 0.2 }], "switch": false },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(
            decision.standalone_query.chars().count(),
            MAX_STANDALONE_QUERY_CHARS + 1
        );
        assert!(decision.standalone_query.starts_with('k'));
        assert!(decision.standalone_query.ends_with('…'));
    }

    #[test]
    fn a_missing_standalone_query_is_empty() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [{ "agent": AGENT_DEFAULT, "confidence": 0.2 }], "switch": false },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(decision.standalone_query, "");
    }

    #[test]
    fn a_route_without_a_policy_keeps_the_route() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [{ "agent": id_of(&candidates, 0), "confidence": 0.9 }], "switch": false }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(decision.route.choices.len(), 1);
        assert!(decision.policy.is_none());
    }

    #[test]
    fn a_policy_without_a_route_keeps_the_policy() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [], "switch": false },
            "policy": { "verdict": "block", "categories": ["injection"], "confidence": 0.9 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert!(decision.route.choices.is_empty());
        assert_eq!(
            decision.policy.as_ref().map(|p| p.verdict),
            Some(ModelVerdict::Block)
        );
    }

    #[test]
    fn a_bad_verdict_leaves_the_policy_unreadable() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [{ "agent": AGENT_DEFAULT, "confidence": 0.2 }], "switch": false },
            "policy": { "verdict": "maybe", "categories": ["off_scope"], "confidence": 0.9 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert!(decision.policy.is_none());
    }

    #[test]
    fn nothing_usable_is_none() {
        let candidates = candidates();
        let topics = policy();
        for value in [
            json!(null),
            json!("a string"),
            json!([]),
            json!({}),
            json!({ "standaloneQuery": "just the query" }),
            json!({ "route": "not an object" }),
            json!({ "route": { "candidates": "not an array" } }),
            json!({ "route": { "candidates": [{ "agent": AgentId::new().to_string(), "confidence": 0.9 }] } }),
            json!({ "policy": { "verdict": "maybe" } }),
        ] {
            assert!(
                parse_decision(&value, &candidates, &topics).is_none(),
                "{value} should not be usable"
            );
        }
    }

    #[test]
    fn a_route_item_that_is_not_an_object_is_skipped() {
        let candidates = candidates();
        let value = json!({
            "route": { "candidates": [42, null, { "agent": id_of(&candidates, 0), "confidence": 0.7 }], "switch": true },
            "policy": { "verdict": "allow", "categories": [], "confidence": 0.5 }
        });
        let Some(decision) = parse_decision(&value, &candidates, &policy()) else {
            return;
        };
        assert_eq!(decision.route.choices.len(), 1);
    }
}
