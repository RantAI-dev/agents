//! What the model's policy judgement is allowed to do (§4, §5).
//!
//! The call reports a verdict and the categories that led to it; this module turns that into an
//! action bounded by the tenant's [`GuardMode`], so a tenant in monitor mode learns what would have
//! been blocked without a single turn being refused, and a tenant with the topic layer off is not
//! affected by what the model thinks at all.
//!
//! An unknown verdict — no call, a timeout, a parse failure — stays unknown. It is not silently an
//! allow: the caller decides it with the safety-model policy, where `on_unavailable = block` is the
//! default (§5, §10 decision 5).

use crate::ai_policy::{GuardMode, TopicPolicy};

use super::{Decision, ModelVerdict, PolicyCategory};

/// The outcome for one turn's topic policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyVerdict {
    /// The turn may run.
    Allow,
    /// It would have been blocked; record it and let it through.
    Monitor { categories: Vec<PolicyCategory> },
    /// Refuse the turn.
    Block { categories: Vec<PolicyCategory> },
    /// The decision call did not answer, so nothing here can be said about the turn.
    Unknown,
}

/// Turns a decision into what the turn's policy says, bounded by the tenant's mode.
///
/// Categories are re-checked against the tenant policy, not trusted from parsing alone: a deny-topic
/// id the tenant no longer has, or an injection finding the tenant turned off, cannot block.
#[must_use]
pub fn policy_verdict(decision: Option<&Decision>, topics: &TopicPolicy) -> PolicyVerdict {
    if topics.mode == GuardMode::Off {
        return PolicyVerdict::Allow;
    }
    let Some(decision) = decision else {
        return PolicyVerdict::Unknown;
    };
    let Some(model) = decision.policy.as_ref() else {
        return PolicyVerdict::Unknown;
    };
    if model.verdict == ModelVerdict::Allow {
        return PolicyVerdict::Allow;
    }
    let categories: Vec<PolicyCategory> = model
        .categories
        .iter()
        .filter(|category| enforceable(category, topics))
        .cloned()
        .collect();
    if categories.is_empty() {
        // The model said block but named nothing this tenant has. There is nothing to enforce and
        // nothing to show an admin, so the turn proceeds; the safety model still sees it (§5).
        return PolicyVerdict::Allow;
    }
    match topics.mode {
        GuardMode::Off => PolicyVerdict::Allow,
        GuardMode::Monitor => PolicyVerdict::Monitor { categories },
        GuardMode::Enforce => PolicyVerdict::Block { categories },
    }
}

fn enforceable(category: &PolicyCategory, topics: &TopicPolicy) -> bool {
    match category {
        PolicyCategory::Injection => topics.injection_check,
        PolicyCategory::OffScope => true,
        PolicyCategory::DenyTopic(id) => topics.deny_topics.iter().any(|topic| &topic.id == id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_policy::{DenyTopic, GuardMode};
    use crate::decision::test_support::policy_decision;
    use crate::decision::{ModelPolicy, PolicyCategory, RouteRanking};

    fn topics(mode: GuardMode, injection_check: bool) -> TopicPolicy {
        TopicPolicy {
            mode,
            deny_topics: vec![DenyTopic {
                id: "competitor_pricing".to_owned(),
                description: "Questions about competitors' prices.".to_owned(),
                examples: vec![],
            }],
            injection_check,
        }
    }

    fn block(categories: Vec<PolicyCategory>) -> Decision {
        policy_decision(ModelVerdict::Block, categories)
    }

    #[test]
    fn the_layer_being_off_allows_everything() {
        let decision = block(vec![PolicyCategory::OffScope]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Off, true)),
            PolicyVerdict::Allow
        );
    }

    #[test]
    fn an_allow_from_the_model_is_an_allow() {
        let decision = policy_decision(ModelVerdict::Allow, vec![]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Allow
        );
    }

    #[test]
    fn no_decision_is_unknown_not_allow() {
        assert_eq!(
            policy_verdict(None, &topics(GuardMode::Monitor, true)),
            PolicyVerdict::Unknown
        );
    }

    #[test]
    fn a_decision_without_a_policy_object_is_unknown() {
        let decision = Decision {
            standalone_query: "hi".to_owned(),
            route: RouteRanking {
                choices: vec![],
                abstain: None,
                switch: false,
            },
            policy: None,
        };
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Unknown
        );
    }

    #[test]
    fn a_block_is_enforced_in_enforce_mode() {
        let decision = block(vec![PolicyCategory::DenyTopic(
            "competitor_pricing".to_owned(),
        )]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Block {
                categories: vec![PolicyCategory::DenyTopic("competitor_pricing".to_owned())]
            }
        );
    }

    #[test]
    fn the_same_block_is_only_monitored_in_monitor_mode() {
        let decision = block(vec![PolicyCategory::OffScope]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Monitor, true)),
            PolicyVerdict::Monitor {
                categories: vec![PolicyCategory::OffScope]
            }
        );
    }

    #[test]
    fn an_injection_finding_is_ignored_when_the_tenant_turned_the_check_off() {
        let decision = block(vec![PolicyCategory::Injection]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, false)),
            PolicyVerdict::Allow
        );
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Block {
                categories: vec![PolicyCategory::Injection]
            }
        );
    }

    #[test]
    fn a_deny_topic_the_tenant_no_longer_has_cannot_block() {
        let decision = block(vec![PolicyCategory::DenyTopic("deleted_topic".to_owned())]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Allow
        );
    }

    #[test]
    fn a_block_with_no_usable_category_falls_through() {
        let decision = block(vec![]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Allow
        );
    }

    #[test]
    fn only_the_enforceable_categories_are_reported() {
        let decision = block(vec![
            PolicyCategory::Injection,
            PolicyCategory::OffScope,
            PolicyCategory::DenyTopic("deleted_topic".to_owned()),
            PolicyCategory::DenyTopic("competitor_pricing".to_owned()),
        ]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, false)),
            PolicyVerdict::Block {
                categories: vec![
                    PolicyCategory::OffScope,
                    PolicyCategory::DenyTopic("competitor_pricing".to_owned()),
                ]
            }
        );
    }

    #[test]
    fn monitor_reports_and_enforce_blocks_the_same_categories() {
        let decision = block(vec![PolicyCategory::OffScope]);
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Monitor, true)),
            PolicyVerdict::Monitor {
                categories: vec![PolicyCategory::OffScope]
            }
        );
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Block {
                categories: vec![PolicyCategory::OffScope]
            }
        );
    }

    #[test]
    fn the_confidence_does_not_change_the_action() {
        // Confidence is recorded for the decision log; a low-confidence block is still a block, and
        // the threshold that would soften it belongs to L2, not to this layer (§4).
        let decision = Decision {
            standalone_query: String::new(),
            route: RouteRanking {
                choices: vec![],
                abstain: None,
                switch: false,
            },
            policy: Some(ModelPolicy {
                verdict: ModelVerdict::Block,
                categories: vec![PolicyCategory::OffScope],
                confidence: 0.01,
            }),
        };
        assert_eq!(
            policy_verdict(Some(&decision), &topics(GuardMode::Enforce, true)),
            PolicyVerdict::Block {
                categories: vec![PolicyCategory::OffScope]
            }
        );
    }
}
