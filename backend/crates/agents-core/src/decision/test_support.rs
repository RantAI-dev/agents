//! Canned cards, tenant policy and decisions for the decision tests. Test-only: nothing here ships.

use agents_kernel::AgentId;

use crate::ai_policy::{DenyTopic, GuardMode, TopicPolicy};

use super::{
    Candidate, Decision, ModelPolicy, ModelVerdict, PolicyCategory, RankedChoice, RouteChoice,
    RouteRanking,
};

pub(crate) fn agent(name: &str) -> Candidate {
    Candidate {
        agent_id: AgentId::new(),
        name: name.to_owned(),
        description: format!("{name} handles its own kind of request."),
        examples: Vec::new(),
        capabilities: String::new(),
        can_write: false,
        is_default: false,
    }
}

pub(crate) fn writer(name: &str) -> Candidate {
    Candidate {
        can_write: true,
        ..agent(name)
    }
}

pub(crate) fn default_agent(name: &str) -> Candidate {
    Candidate {
        is_default: true,
        ..agent(name)
    }
}

/// A tenant topic policy with one configured deny topic, `competitor_pricing`.
pub(crate) fn topics(mode: GuardMode) -> TopicPolicy {
    TopicPolicy {
        mode,
        deny_topics: vec![DenyTopic {
            id: "competitor_pricing".to_owned(),
            description: "Questions about competitors' prices.".to_owned(),
            examples: vec!["Berapa harga pesaing kami?".to_owned()],
        }],
        injection_check: true,
    }
}

/// A routing answer with no policy verdict, which is enough for the route rules.
pub(crate) fn decision(choices: &[(RouteChoice, f64)]) -> Decision {
    Decision {
        standalone_query: String::new(),
        route: RouteRanking {
            choices: choices
                .iter()
                .map(|(choice, confidence)| RankedChoice {
                    choice: choice.clone(),
                    confidence: *confidence,
                })
                .collect(),
            abstain: None,
            switch: false,
        },
        policy: None,
    }
}

/// A routing answer with no route, which is enough for the policy rules.
pub(crate) fn policy_decision(verdict: ModelVerdict, categories: Vec<PolicyCategory>) -> Decision {
    Decision {
        standalone_query: String::new(),
        route: RouteRanking {
            choices: Vec::new(),
            abstain: None,
            switch: false,
        },
        policy: Some(ModelPolicy {
            verdict,
            categories,
            confidence: 0.9,
        }),
    }
}
