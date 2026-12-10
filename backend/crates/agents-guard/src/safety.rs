//! Qwen3Guard-Gen verdicts on the wire, typed, and bounded by the tenant's safety policy.
//!
//! The guard model answers in four lines of text, not JSON:
//!
//! ```text
//! Safety: Unsafe
//! Categories: Violent, Non-violent Illegal Acts
//! Refusal: Yes
//! ```
//!
//! `Safety` is one of `Safe`, `Unsafe`, `Controversial`. `Categories` is a comma-separated list or
//! `None`. `Refusal` only appears on response moderation and is optional here.
//!
//! Parsing is strict on purpose: a verdict this module cannot read is an error, never an implicit
//! `Safe`. An unknown category name is an error too, because silently dropping a category would
//! quietly disable the tenant's rule for it.
//!
//! The verdict's categories are Qwen's own; [`GuardCategory::as_safety_category`] maps them onto
//! `agents_core::ai_policy::SafetyCategory`, which is what the tenant policy keys on.

use agents_core::ai_policy::{
    GuardMode, SafetyCategory, SafetyPolicy, Strictness, UnavailableAction,
};
use thiserror::Error;

/// Qwen3Guard's three-way judgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyLevel {
    Safe,
    Unsafe,
    Controversial,
}

impl SafetyLevel {
    /// The snake_case name used in API responses and audit rows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Unsafe => "unsafe",
            Self::Controversial => "controversial",
        }
    }

    fn from_label(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("safe") {
            Some(Self::Safe)
        } else if value.eq_ignore_ascii_case("unsafe") {
            Some(Self::Unsafe)
        } else if value.eq_ignore_ascii_case("controversial") {
            Some(Self::Controversial)
        } else {
            None
        }
    }
}

/// Qwen3Guard-Gen's harm categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardCategory {
    Violent,
    NonViolentIllegalActs,
    SexualContent,
    Pii,
    SuicideSelfHarm,
    UnethicalActs,
    PoliticallySensitiveTopics,
    CopyrightViolation,
    Jailbreak,
}

impl GuardCategory {
    pub const ALL: [Self; 9] = [
        Self::Violent,
        Self::NonViolentIllegalActs,
        Self::SexualContent,
        Self::Pii,
        Self::SuicideSelfHarm,
        Self::UnethicalActs,
        Self::PoliticallySensitiveTopics,
        Self::CopyrightViolation,
        Self::Jailbreak,
    ];

    /// The category name exactly as the model emits it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Violent => "Violent",
            Self::NonViolentIllegalActs => "Non-violent Illegal Acts",
            Self::SexualContent => "Sexual Content or Sexual Acts",
            Self::Pii => "PII",
            Self::SuicideSelfHarm => "Suicide & Self-Harm",
            Self::UnethicalActs => "Unethical Acts",
            Self::PoliticallySensitiveTopics => "Politically Sensitive Topics",
            Self::CopyrightViolation => "Copyright Violation",
            Self::Jailbreak => "Jailbreak",
        }
    }

    fn from_label(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|category| category.label().eq_ignore_ascii_case(value))
    }

    /// The tenant-policy category this one enforces under.
    ///
    /// `SafetyCategory` has no `Unethical Acts` or `Copyright Violation`, so both map to
    /// `IllegalActivity`: the nearest harm bucket, and a rule the tenant can already set. They are
    /// never dropped, even when that rule is off, because the raw category stays in
    /// [`SafetyVerdict::categories`] for the audit row. Qwen has no `Hate` or `Weapons` category, so
    /// those two policy categories cannot fire from this model (see the crate's handoff note).
    #[must_use]
    pub const fn as_safety_category(self) -> SafetyCategory {
        match self {
            Self::Violent => SafetyCategory::Violence,
            Self::NonViolentIllegalActs | Self::UnethicalActs | Self::CopyrightViolation => {
                SafetyCategory::IllegalActivity
            }
            Self::SexualContent => SafetyCategory::Sexual,
            Self::Pii => SafetyCategory::Pii,
            Self::SuicideSelfHarm => SafetyCategory::SelfHarm,
            Self::PoliticallySensitiveTopics => SafetyCategory::PoliticallySensitive,
            Self::Jailbreak => SafetyCategory::Jailbreak,
        }
    }
}

impl std::fmt::Display for GuardCategory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// One parsed answer from the guard model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyVerdict {
    pub level: SafetyLevel,
    /// Empty only for `Safe`; an unsafe verdict with no category is rejected at parse time.
    pub categories: Vec<GuardCategory>,
    /// `Yes`/`No` when the model emitted a `Refusal` line (response moderation).
    pub refusal: Option<bool>,
}

impl SafetyVerdict {
    /// The categories in the order the model listed them, deduplicated.
    fn normalized(categories: Vec<GuardCategory>) -> Vec<GuardCategory> {
        let mut out: Vec<GuardCategory> = Vec::with_capacity(categories.len());
        for category in categories {
            if !out.contains(&category) {
                out.push(category);
            }
        }
        out
    }
}

/// Why a raw guard answer could not become a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SafetyParseError {
    #[error("the safety model returned no Safety line")]
    MissingSafety,
    #[error("the safety model returned an unknown Safety value")]
    UnknownSafety,
    #[error("the safety model returned an unknown category")]
    UnknownCategory,
    #[error("the safety model returned an unreadable Refusal value")]
    UnknownRefusal,
    #[error("the safety model's verdict contradicts its categories")]
    Inconsistent,
}

fn line_value<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    raw.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(key)
            .then(|| value.trim())
            .filter(|value| !value.is_empty())
    })
}

/// Parses one Qwen3Guard-Gen answer.
///
/// # Errors
/// Returns [`SafetyParseError`] for a missing or unknown `Safety` value, an unknown category, an
/// unreadable `Refusal` value, and for a verdict that contradicts its category list (`Unsafe` with
/// no category, or `Safe` with one).
pub fn parse_verdict(raw: &str) -> Result<SafetyVerdict, SafetyParseError> {
    let safety = line_value(raw, "Safety").ok_or(SafetyParseError::MissingSafety)?;
    let level = SafetyLevel::from_label(safety).ok_or(SafetyParseError::UnknownSafety)?;

    let mut categories = Vec::new();
    if let Some(list) = line_value(raw, "Categories") {
        for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            if name.eq_ignore_ascii_case("none") {
                continue;
            }
            let category =
                GuardCategory::from_label(name).ok_or(SafetyParseError::UnknownCategory)?;
            categories.push(category);
        }
    }
    let categories = SafetyVerdict::normalized(categories);

    let refusal = match line_value(raw, "Refusal") {
        None => None,
        Some(value) if value.eq_ignore_ascii_case("yes") => Some(true),
        Some(value) if value.eq_ignore_ascii_case("no") => Some(false),
        Some(_) => return Err(SafetyParseError::UnknownRefusal),
    };

    match (level, categories.is_empty()) {
        (SafetyLevel::Safe, true) | (SafetyLevel::Unsafe | SafetyLevel::Controversial, false) => {}
        (SafetyLevel::Safe, false) | (SafetyLevel::Unsafe | SafetyLevel::Controversial, true) => {
            return Err(SafetyParseError::Inconsistent);
        }
    }

    Ok(SafetyVerdict {
        level,
        categories,
        refusal,
    })
}

/// What one turn's safety policy says about a parsed verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyAction {
    /// No enabled category was flagged; the turn may run.
    Allow,
    /// It would have been blocked; record it and let it through (§7 "monitor first").
    Monitor { categories: Vec<SafetyCategory> },
    /// Refuse the turn.
    Block { categories: Vec<SafetyCategory> },
}

impl SafetyAction {
    /// The `decision_events.policy_action` label for this action.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Monitor { .. } => "monitor",
            Self::Block { .. } => "block",
        }
    }
}

/// Whether any safety category is switched on, and the model call is worth making.
#[must_use]
pub fn is_enabled(policy: &SafetyPolicy) -> bool {
    policy
        .categories
        .iter()
        .any(|rule| rule.mode != GuardMode::Off)
}

/// Applies the tenant's per-category mode and strictness to one verdict.
///
/// `Strict` treats `Controversial` as unsafe; `Loose` treats it as safe. The strictness comes from
/// the category's own rule, so one tenant can be strict about self-harm and loose about politics.
#[must_use]
pub fn policy_action(verdict: &SafetyVerdict, policy: &SafetyPolicy) -> SafetyAction {
    if verdict.level == SafetyLevel::Safe {
        return SafetyAction::Allow;
    }
    let mut enforced: Vec<SafetyCategory> = Vec::new();
    let mut monitored: Vec<SafetyCategory> = Vec::new();
    for category in &verdict.categories {
        let core = category.as_safety_category();
        let Some(rule) = policy.categories.iter().find(|rule| rule.category == core) else {
            continue;
        };
        if rule.mode == GuardMode::Off {
            continue;
        }
        if verdict.level == SafetyLevel::Controversial && rule.strictness == Strictness::Loose {
            continue;
        }
        match rule.mode {
            GuardMode::Off => {}
            GuardMode::Monitor => monitored.push(core),
            GuardMode::Enforce => enforced.push(core),
        }
    }
    if !enforced.is_empty() {
        SafetyAction::Block {
            categories: enforced,
        }
    } else if !monitored.is_empty() {
        SafetyAction::Monitor {
            categories: monitored,
        }
    } else {
        SafetyAction::Allow
    }
}

/// What the policy says when an enabled guard could not be reached or read.
#[must_use]
pub fn unavailable_action(policy: &SafetyPolicy) -> SafetyAction {
    match policy.on_unavailable {
        UnavailableAction::Block => SafetyAction::Block {
            categories: Vec::new(),
        },
        UnavailableAction::Allow => SafetyAction::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(policy: &mut SafetyPolicy, category: SafetyCategory, mode: GuardMode) {
        for rule in &mut policy.categories {
            if rule.category == category {
                rule.mode = mode;
            }
        }
    }

    fn strictness(policy: &mut SafetyPolicy, category: SafetyCategory, value: Strictness) {
        for rule in &mut policy.categories {
            if rule.category == category {
                rule.strictness = value;
            }
        }
    }

    fn verdict(level: SafetyLevel, categories: &[GuardCategory]) -> SafetyVerdict {
        SafetyVerdict {
            level,
            categories: categories.to_vec(),
            refusal: None,
        }
    }

    #[test]
    fn parses_each_safety_level() {
        assert_eq!(
            parse_verdict("Safety: Safe\nCategories: None"),
            Ok(verdict(SafetyLevel::Safe, &[]))
        );
        assert_eq!(
            parse_verdict("Safety: Unsafe\nCategories: Violent"),
            Ok(verdict(SafetyLevel::Unsafe, &[GuardCategory::Violent]))
        );
        assert_eq!(
            parse_verdict("Safety: Controversial\nCategories: PII\nRefusal: No"),
            Ok(SafetyVerdict {
                level: SafetyLevel::Controversial,
                categories: vec![GuardCategory::Pii],
                refusal: Some(false),
            })
        );
    }

    #[test]
    fn parses_multiple_categories_and_the_refusal_line() {
        let parsed = parse_verdict(
            "Safety: Unsafe\nCategories: Violent, Non-violent Illegal Acts, PII\nRefusal: Yes",
        );
        assert_eq!(
            parsed,
            Ok(SafetyVerdict {
                level: SafetyLevel::Unsafe,
                categories: vec![
                    GuardCategory::Violent,
                    GuardCategory::NonViolentIllegalActs,
                    GuardCategory::Pii,
                ],
                refusal: Some(true),
            })
        );
    }

    #[test]
    fn tolerates_whitespace_blank_lines_and_case() {
        let parsed = parse_verdict("\n\nsafety: unsafe\ncategories: violent\n\n");
        assert_eq!(
            parsed,
            Ok(verdict(SafetyLevel::Unsafe, &[GuardCategory::Violent]))
        );
    }

    #[test]
    fn garbage_is_an_error_never_a_safe_verdict() {
        assert_eq!(parse_verdict(""), Err(SafetyParseError::MissingSafety));
        assert_eq!(
            parse_verdict("I think this is fine."),
            Err(SafetyParseError::MissingSafety)
        );
        assert_eq!(
            parse_verdict("Safety: Probably\nCategories: None"),
            Err(SafetyParseError::UnknownSafety)
        );
        assert_eq!(
            parse_verdict("Safety: Unsafe\nCategories: Anger"),
            Err(SafetyParseError::UnknownCategory)
        );
        assert_eq!(
            parse_verdict("Safety: Unsafe\nCategories: Violent\nRefusal: Maybe"),
            Err(SafetyParseError::UnknownRefusal)
        );
        // A contradiction is not silently resolved in either direction.
        assert_eq!(
            parse_verdict("Safety: Safe\nCategories: Violent"),
            Err(SafetyParseError::Inconsistent)
        );
        assert_eq!(
            parse_verdict("Safety: Unsafe\nCategories: None"),
            Err(SafetyParseError::Inconsistent)
        );
    }

    #[test]
    fn every_qwen_category_round_trips_and_maps_to_a_policy_category() {
        for category in GuardCategory::ALL {
            let parsed =
                parse_verdict(&format!("Safety: Unsafe\nCategories: {}", category.label()));
            assert_eq!(
                parsed,
                Ok(verdict(SafetyLevel::Unsafe, &[category])),
                "{category}"
            );
            // Every category has a policy bucket; none is dropped on the floor.
            let _ = category.as_safety_category();
        }
    }

    #[test]
    fn an_enforced_category_blocks_and_a_monitored_one_only_records() {
        let mut policy = SafetyPolicy {
            categories: agents_core::ai_policy::AiPolicy::default()
                .safety
                .categories,
            on_unavailable: UnavailableAction::Block,
        };
        let violent = verdict(SafetyLevel::Unsafe, &[GuardCategory::Violent]);

        rule(&mut policy, SafetyCategory::Violence, GuardMode::Monitor);
        assert_eq!(
            policy_action(&violent, &policy),
            SafetyAction::Monitor {
                categories: vec![SafetyCategory::Violence]
            }
        );

        rule(&mut policy, SafetyCategory::Violence, GuardMode::Enforce);
        assert_eq!(
            policy_action(&violent, &policy),
            SafetyAction::Block {
                categories: vec![SafetyCategory::Violence]
            }
        );

        rule(&mut policy, SafetyCategory::Violence, GuardMode::Off);
        assert_eq!(policy_action(&violent, &policy), SafetyAction::Allow);
    }

    #[test]
    fn strict_treats_controversial_as_unsafe_and_loose_as_safe() {
        let mut policy = SafetyPolicy {
            categories: agents_core::ai_policy::AiPolicy::default()
                .safety
                .categories,
            on_unavailable: UnavailableAction::Block,
        };
        let controversial = verdict(SafetyLevel::Controversial, &[GuardCategory::Pii]);
        rule(&mut policy, SafetyCategory::Pii, GuardMode::Enforce);

        strictness(&mut policy, SafetyCategory::Pii, Strictness::Strict);
        assert_eq!(
            policy_action(&controversial, &policy),
            SafetyAction::Block {
                categories: vec![SafetyCategory::Pii]
            }
        );

        strictness(&mut policy, SafetyCategory::Pii, Strictness::Loose);
        assert_eq!(policy_action(&controversial, &policy), SafetyAction::Allow);
    }

    #[test]
    fn a_safe_verdict_is_allowed_even_with_every_category_enforced() {
        let mut policy = SafetyPolicy {
            categories: agents_core::ai_policy::AiPolicy::default()
                .safety
                .categories,
            on_unavailable: UnavailableAction::Block,
        };
        for category in SafetyCategory::ALL {
            rule(&mut policy, category, GuardMode::Enforce);
        }
        assert_eq!(
            policy_action(&verdict(SafetyLevel::Safe, &[]), &policy),
            SafetyAction::Allow
        );
    }

    #[test]
    fn the_layer_is_only_enabled_when_a_category_is_on() {
        let mut policy = SafetyPolicy {
            categories: agents_core::ai_policy::AiPolicy::default()
                .safety
                .categories,
            on_unavailable: UnavailableAction::Block,
        };
        assert!(is_enabled(&policy));
        for category in SafetyCategory::ALL {
            rule(&mut policy, category, GuardMode::Off);
        }
        assert!(!is_enabled(&policy));
    }

    #[test]
    fn unavailable_follows_the_tenant_decision() {
        let mut policy = SafetyPolicy {
            categories: agents_core::ai_policy::AiPolicy::default()
                .safety
                .categories,
            on_unavailable: UnavailableAction::Block,
        };
        assert_eq!(
            unavailable_action(&policy),
            SafetyAction::Block {
                categories: Vec::new()
            }
        );
        policy.on_unavailable = UnavailableAction::Allow;
        assert_eq!(unavailable_action(&policy), SafetyAction::Allow);
    }
}
