//! The tenant AI policy document: routing, PII rules, topic rules, safety-model categories and
//! retention of retracted answers (`docs/design/decision-engine.md` §7). Pure types, defaults and
//! validation; storage, the regex engine and the classifiers live elsewhere.

use agents_kernel::{AgentId, FieldError};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const MAX_CUSTOM_RECOGNIZERS: usize = 50;
pub const MAX_PATTERNS_PER_RECOGNIZER: usize = 10;
pub const MAX_PATTERN_LEN: usize = 500;
pub const MAX_TERMS: usize = 200;
pub const MAX_TERM_LEN: usize = 120;
pub const MAX_DENY_TOPICS: usize = 30;
pub const MAX_TOPIC_TEXT_LEN: usize = 500;
pub const MAX_TOPIC_EXAMPLES: usize = 8;
pub const MAX_ORG_INSTRUCTIONS_CHARS: usize = 3000;
pub const MAX_PROMPT_OVERRIDE_CHARS: usize = 6000;

/// What a rule does when it matches, per direction (user prompt in, agent answer out).
/// On output, `block` retracts the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PiiAction {
    Allow,
    Mask,
    Block,
}

/// Enforcement mode. `Monitor` logs what would have happened without acting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardMode {
    Off,
    Monitor,
    Enforce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinEntity {
    Nik,
    Npwp,
    Bpjs,
    Phone,
    BankAccount,
    PaymentCard,
    Email,
    Iban,
    IpAddress,
    Secret,
}

impl BuiltinEntity {
    pub const ALL: [Self; 10] = [
        Self::Nik,
        Self::Npwp,
        Self::Bpjs,
        Self::Phone,
        Self::BankAccount,
        Self::PaymentCard,
        Self::Email,
        Self::Iban,
        Self::IpAddress,
        Self::Secret,
    ];
}

/// Checksum or structure check a custom pattern match must also pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Validator {
    None,
    Luhn,
    Nik,
    Npwp,
    Iban,
    Mod11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TieAction {
    DefaultAgent,
    /// The top choice answers. `both` (side-by-side) was never built; it stays readable as an alias
    /// of this variant so stored policies and older clients keep loading, and is never written back.
    #[serde(alias = "both")]
    HigherConfidence,
}

/// Which backend answers the routing and topic question (§5.1). Both produce the same decision, so
/// the rest of the engine does not know which one ran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RouterEngine {
    /// The prompt to the tenant's `nano` chat model (§5). Available everywhere, including on-prem.
    #[default]
    Llm,
    /// TypeSafe Jev: typed questions in, probabilities out (§5.1). Hosted API only.
    DecisionModel,
}

impl RouterEngine {
    /// The label `decision_events.engine` stores.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Llm => "llm",
            Self::DecisionModel => "decision_model",
        }
    }

    /// The other backend: what `routing.compare` runs beside the tenant's own (§5.1).
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Llm => Self::DecisionModel,
            Self::DecisionModel => Self::Llm,
        }
    }

    /// What "automatic" means: the only place `None` is resolved, so the turn, the admin GET and the
    /// comparison can never disagree about it. An explicit pick passes through unchanged here; the
    /// server's effective-engine step adds the one downgrade for a pick this deployment cannot run.
    #[must_use]
    pub const fn resolve(configured: Option<Self>, decision_model_available: bool) -> Self {
        match configured {
            Some(engine) => engine,
            None if decision_model_available => Self::DecisionModel,
            None => Self::Llm,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
/// One harm category the safety model reports. The set mirrors the Qwen3Guard taxonomy, the
/// default model (`decision-engine.md` §4.2), so every rule an admin can set is one the model can
/// actually fire.
pub enum SafetyCategory {
    Violence,
    /// Qwen3Guard's "Non-violent Illegal Acts". Weapons trafficking falls here or under violence.
    IllegalActivity,
    Sexual,
    Pii,
    SelfHarm,
    /// Qwen3Guard's "Unethical Acts", which is where it puts hate, harassment and discrimination.
    /// `hate` is the name this category had before the taxonomy was aligned.
    #[serde(alias = "hate")]
    UnethicalActs,
    PoliticallySensitive,
    Copyright,
    /// Prompt only: the model never reports it on an answer.
    Jailbreak,
}

impl SafetyCategory {
    pub const ALL: [Self; 9] = [
        Self::Violence,
        Self::IllegalActivity,
        Self::Sexual,
        Self::Pii,
        Self::SelfHarm,
        Self::UnethicalActs,
        Self::PoliticallySensitive,
        Self::Copyright,
        Self::Jailbreak,
    ];
}

/// Category names a stored policy may still hold from an older taxonomy, dropped when read.
/// `weapons` had no counterpart in the model, so it could never fire.
const RETIRED_SAFETY_CATEGORIES: [&str; 1] = ["weapons"];

/// Reads `safety.categories` from a stored or submitted policy: retired names are dropped and any
/// category the list lacks (because the taxonomy grew since it was saved) is added in the default
/// monitor / strict state, so a policy saved before a taxonomy change still loads. Unknown names
/// that were never valid are still an error.
fn deserialize_safety_rules<'de, D>(deserializer: D) -> Result<Vec<SafetyRule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Vec<serde_json::Value> = Deserialize::deserialize(deserializer)?;
    let mut rules = Vec::with_capacity(SafetyCategory::ALL.len());
    for value in raw {
        let retired = value
            .get("category")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|name| RETIRED_SAFETY_CATEGORIES.contains(&name));
        if retired {
            continue;
        }
        rules.push(SafetyRule::deserialize(value).map_err(serde::de::Error::custom)?);
    }
    for category in SafetyCategory::ALL {
        if !rules.iter().any(|r| r.category == category) {
            rules.push(SafetyRule {
                category,
                mode: GuardMode::Monitor,
                strictness: Strictness::Strict,
            });
        }
    }
    Ok(rules)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Strictness {
    Strict,
    Loose,
}

/// What happens when a guard that is enabled cannot be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableAction {
    Block,
    Allow,
}

/// How much of a retracted answer is kept for audit. The text never re-enters model history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetractedRetention {
    None,
    Hash,
    Encrypted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoutingPolicy {
    pub auto_enabled: bool,
    /// Confidence another agent needs to take over from the session's current agent.
    pub switch_threshold: f64,
    /// `None` means the seeded Just Chat agent.
    pub default_agent_id: Option<AgentId>,
    pub on_tie: TieAction,
    /// Top-two confidence gap at or below which the turn counts as a tie.
    pub tie_margin: f64,
    /// Which backend answers the decision call (§5.1). `None` is automatic: the decision model when
    /// this deployment has a key for one, the language model otherwise. That is the shipped default,
    /// so every tenant starts on the decision model the moment the operator sets a key, and an
    /// on-prem deployment without one keeps working unchanged.
    #[serde(default)]
    pub engine: Option<RouterEngine>,
    /// Run the other backend beside the tenant's own and record what it would have said (§5.1).
    /// Off by default: it doubles the cost of every routed turn.
    #[serde(default)]
    pub compare: bool,
    /// The decision model this tenant picked, as the provider's own id (`~typesafe/jev-latest`,
    /// `google/gemini-decision-1`, …). `None` means the platform default from
    /// `RANTAI_DECISION_MODEL`. Only read when the effective engine is
    /// [`RouterEngine::DecisionModel`]; defaulted so a stored policy predating the choice still
    /// loads, where it behaved as `None`.
    #[serde(default)]
    pub decision_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuiltinRule {
    pub entity: BuiltinEntity,
    pub enabled: bool,
    pub input: PiiAction,
    pub output: PiiAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatternSpec {
    pub regex: String,
    /// Base score of a match before context words, 0–1.
    pub score: f64,
}

/// An admin-defined recognizer, field-compatible with Presidio's ad-hoc pattern recognizers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomRecognizer {
    pub name: String,
    /// Upper-case label shown in masks, e.g. `EMPLOYEE_ID` → `[EMPLOYEE_ID]`.
    pub entity: String,
    pub enabled: bool,
    pub patterns: Vec<PatternSpec>,
    /// Words near a match that raise its score.
    pub context: Vec<String>,
    pub validator: Validator,
    /// Exact terms that always match (codenames, client names).
    pub deny_list: Vec<String>,
    pub input: PiiAction,
    pub output: PiiAction,
    pub min_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PiiPolicy {
    pub builtins: Vec<BuiltinRule>,
    pub custom: Vec<CustomRecognizer>,
    /// Exact strings never treated as PII (internal formats that look like an identifier).
    pub allow_list: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DenyTopic {
    /// Stable short id, reported as `deny_topic:<id>`.
    pub id: String,
    pub description: String,
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicPolicy {
    pub mode: GuardMode,
    pub deny_topics: Vec<DenyTopic>,
    pub injection_check: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SafetyRule {
    pub category: SafetyCategory,
    pub mode: GuardMode,
    pub strictness: Strictness,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SafetyPolicy {
    #[serde(deserialize_with = "deserialize_safety_rules")]
    pub categories: Vec<SafetyRule>,
    pub on_unavailable: UnavailableAction,
}

/// Organization instructions every agent in the tenant follows (`organization-instructions.md` §2).
/// Empty text means none set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct OrgInstructions {
    pub text: String,
}

/// Per-organization overrides of overridable house defaults (`default-behaviour.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DefaultOverrides {
    #[serde(default)]
    pub art_direction: Option<PromptOverride>,
}

/// One overridable default replaced by organization text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptOverride {
    /// Normalised like [`OrgInstructions`]: CRLF/CR become LF, then trimmed; 1..=6000 chars.
    pub text: String,
    /// Registry provenance when last confirmed, e.g. `art_direction@2`; server-set.
    pub based_on: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiPolicy {
    pub routing: RoutingPolicy,
    pub pii: PiiPolicy,
    pub topics: TopicPolicy,
    pub safety: SafetyPolicy,
    pub retracted_retention: RetractedRetention,
    #[serde(default)]
    pub instructions: OrgInstructions,
    #[serde(default)]
    pub defaults: DefaultOverrides,
}

impl Default for AiPolicy {
    /// The defaults in `decision-engine.md` §7: routing on, PII masked both ways with secrets
    /// blocked, every safety category in monitor, an unreachable guard blocks, retracted answers
    /// kept encrypted.
    fn default() -> Self {
        let builtins = BuiltinEntity::ALL
            .iter()
            .map(|&entity| {
                let action = if entity == BuiltinEntity::Secret {
                    PiiAction::Block
                } else {
                    PiiAction::Mask
                };
                BuiltinRule {
                    entity,
                    enabled: true,
                    input: action,
                    output: PiiAction::Mask,
                }
            })
            .collect();
        Self {
            routing: RoutingPolicy {
                auto_enabled: true,
                switch_threshold: 0.75,
                default_agent_id: None,
                on_tie: TieAction::HigherConfidence,
                tie_margin: 0.10,
                engine: None,
                compare: false,
                decision_model: None,
            },
            pii: PiiPolicy {
                builtins,
                custom: Vec::new(),
                allow_list: Vec::new(),
            },
            topics: TopicPolicy {
                mode: GuardMode::Monitor,
                deny_topics: Vec::new(),
                injection_check: true,
            },
            safety: SafetyPolicy {
                categories: SafetyCategory::ALL
                    .iter()
                    .map(|&category| SafetyRule {
                        category,
                        mode: GuardMode::Monitor,
                        strictness: Strictness::Strict,
                    })
                    .collect(),
                on_unavailable: UnavailableAction::Block,
            },
            retracted_retention: RetractedRetention::Encrypted,
            instructions: OrgInstructions::default(),
            defaults: DefaultOverrides::default(),
        }
    }
}

/// CRLF and lone CR become LF, then the text is trimmed.
#[must_use]
pub fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_owned()
}

fn unit_interval(field: &str, value: f64, errors: &mut Vec<FieldError>) {
    if !(0.0..=1.0).contains(&value) || value.is_nan() {
        errors.push(FieldError::new(
            field,
            "out_of_range",
            "Must be between 0 and 1.",
        ));
    }
}

fn bounded_text(field: &str, value: &str, max: usize, errors: &mut Vec<FieldError>) {
    if value.trim().is_empty() {
        errors.push(FieldError::new(field, "required", "Must not be empty."));
    } else if value.chars().count() > max {
        errors.push(FieldError::new(
            field,
            "too_long",
            format!("At most {max} characters."),
        ));
    }
}

fn terms(field: &str, list: &[String], errors: &mut Vec<FieldError>) {
    if list.len() > MAX_TERMS {
        errors.push(FieldError::new(
            field,
            "too_many",
            format!("At most {MAX_TERMS} entries."),
        ));
    }
    for (i, term) in list.iter().enumerate() {
        bounded_text(&format!("{field}/{i}"), term, MAX_TERM_LEN, errors);
    }
}

fn entity_label_ok(label: &str) -> bool {
    let mut chars = label.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase())
        && label.len() <= 40
        && label.len() >= 2
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn validate_custom(i: usize, r: &CustomRecognizer, errors: &mut Vec<FieldError>) {
    let base = format!("/pii/custom/{i}");
    bounded_text(&format!("{base}/name"), &r.name, 80, errors);
    if !entity_label_ok(&r.entity) {
        errors.push(FieldError::new(
            format!("{base}/entity"),
            "invalid_format",
            "Use 2–40 upper-case letters, digits or underscores, starting with a letter.",
        ));
    }
    if r.patterns.is_empty() && r.deny_list.is_empty() {
        errors.push(FieldError::new(
            format!("{base}/patterns"),
            "required",
            "Add a pattern or a deny-list term.",
        ));
    }
    if r.patterns.len() > MAX_PATTERNS_PER_RECOGNIZER {
        errors.push(FieldError::new(
            format!("{base}/patterns"),
            "too_many",
            format!("At most {MAX_PATTERNS_PER_RECOGNIZER} patterns."),
        ));
    }
    for (j, p) in r.patterns.iter().enumerate() {
        bounded_text(
            &format!("{base}/patterns/{j}/regex"),
            &p.regex,
            MAX_PATTERN_LEN,
            errors,
        );
        unit_interval(&format!("{base}/patterns/{j}/score"), p.score, errors);
    }
    terms(&format!("{base}/context"), &r.context, errors);
    terms(&format!("{base}/denyList"), &r.deny_list, errors);
    unit_interval(&format!("{base}/minScore"), r.min_score, errors);
}

impl AiPolicy {
    /// Normalises the organization instructions before validation: CRLF and lone CR become LF,
    /// then the text is trimmed (so whitespace-only becomes empty).
    pub fn normalize(&mut self) {
        self.instructions.text = normalize_text(&self.instructions.text);
        if let Some(override_) = self.defaults.art_direction.as_mut() {
            override_.text = normalize_text(&override_.text);
        }
    }

    /// Structural validation. Regex syntax is checked by the guard engine, which owns the
    /// compiler; this only bounds sizes so a policy can't be used to exhaust memory.
    pub fn validate(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        unit_interval(
            "/routing/switchThreshold",
            self.routing.switch_threshold,
            &mut errors,
        );
        unit_interval("/routing/tieMargin", self.routing.tie_margin, &mut errors);

        for entity in BuiltinEntity::ALL {
            let count = self
                .pii
                .builtins
                .iter()
                .filter(|r| r.entity == entity)
                .count();
            if count != 1 {
                errors.push(FieldError::new(
                    "/pii/builtins",
                    "invalid_set",
                    "List every built-in entity exactly once.",
                ));
                break;
            }
        }
        if self.pii.custom.len() > MAX_CUSTOM_RECOGNIZERS {
            errors.push(FieldError::new(
                "/pii/custom",
                "too_many",
                format!("At most {MAX_CUSTOM_RECOGNIZERS} custom recognizers."),
            ));
        }
        for (i, r) in self.pii.custom.iter().enumerate() {
            validate_custom(i, r, &mut errors);
        }
        let mut entities: Vec<&str> = self.pii.custom.iter().map(|r| r.entity.as_str()).collect();
        entities.sort_unstable();
        if entities.windows(2).any(|w| w.first() == w.get(1)) {
            errors.push(FieldError::new(
                "/pii/custom",
                "duplicate",
                "Entity labels must be unique.",
            ));
        }
        terms("/pii/allowList", &self.pii.allow_list, &mut errors);

        if self.topics.deny_topics.len() > MAX_DENY_TOPICS {
            errors.push(FieldError::new(
                "/topics/denyTopics",
                "too_many",
                format!("At most {MAX_DENY_TOPICS} topics."),
            ));
        }
        for (i, t) in self.topics.deny_topics.iter().enumerate() {
            let base = format!("/topics/denyTopics/{i}");
            let id_ok = !t.id.is_empty()
                && t.id.len() <= 40
                && t.id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !id_ok {
                errors.push(FieldError::new(
                    format!("{base}/id"),
                    "invalid_format",
                    "Use 1–40 lower-case letters, digits or underscores.",
                ));
            }
            bounded_text(
                &format!("{base}/description"),
                &t.description,
                MAX_TOPIC_TEXT_LEN,
                &mut errors,
            );
            if t.examples.len() > MAX_TOPIC_EXAMPLES {
                errors.push(FieldError::new(
                    format!("{base}/examples"),
                    "too_many",
                    format!("At most {MAX_TOPIC_EXAMPLES} examples."),
                ));
            }
            for (j, e) in t.examples.iter().enumerate() {
                bounded_text(
                    &format!("{base}/examples/{j}"),
                    e,
                    MAX_TOPIC_TEXT_LEN,
                    &mut errors,
                );
            }
        }

        if self.instructions.text.chars().count() > MAX_ORG_INSTRUCTIONS_CHARS {
            errors.push(FieldError::new(
                "/instructions/text",
                "too_long",
                format!("At most {MAX_ORG_INSTRUCTIONS_CHARS} characters."),
            ));
        }
        if self
            .instructions
            .text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            errors.push(FieldError::new(
                "/instructions/text",
                "invalid_format",
                "Only newline and tab control characters are allowed.",
            ));
        }

        if let Some(override_) = &self.defaults.art_direction {
            let field = "/defaults/artDirection/text";
            if override_.text.trim().is_empty() {
                errors.push(FieldError::new(
                    field,
                    "required",
                    "Must not be empty. Use null to reset to the RantAI default.",
                ));
            }
            if override_.text.chars().count() > MAX_PROMPT_OVERRIDE_CHARS {
                errors.push(FieldError::new(
                    field,
                    "too_long",
                    format!("At most {MAX_PROMPT_OVERRIDE_CHARS} characters."),
                ));
            }
            if override_
                .text
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
            {
                errors.push(FieldError::new(
                    field,
                    "invalid_format",
                    "Only newline and tab control characters are allowed.",
                ));
            }
        }

        for category in SafetyCategory::ALL {
            if self
                .safety
                .categories
                .iter()
                .filter(|r| r.category == category)
                .count()
                != 1
            {
                errors.push(FieldError::new(
                    "/safety/categories",
                    "invalid_set",
                    "List every safety category exactly once.",
                ));
                break;
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom() -> CustomRecognizer {
        CustomRecognizer {
            name: "Employee ID".into(),
            entity: "EMPLOYEE_ID".into(),
            enabled: true,
            patterns: vec![PatternSpec {
                regex: r"\bEMP-\d{6}\b".into(),
                score: 0.6,
            }],
            context: vec!["NIP".into()],
            validator: Validator::None,
            deny_list: vec![],
            input: PiiAction::Mask,
            output: PiiAction::Mask,
            min_score: 0.5,
        }
    }

    #[test]
    fn default_policy_is_valid_and_matches_the_plan() {
        let p = AiPolicy::default();
        assert_eq!(p.validate(), Ok(()));
        assert_eq!(p.safety.on_unavailable, UnavailableAction::Block);
        assert_eq!(p.retracted_retention, RetractedRetention::Encrypted);
        assert!(
            p.safety
                .categories
                .iter()
                .all(|r| r.mode == GuardMode::Monitor)
        );
        let secret = p
            .pii
            .builtins
            .iter()
            .find(|r| r.entity == BuiltinEntity::Secret);
        assert_eq!(secret.map(|r| r.input), Some(PiiAction::Block));
    }

    #[test]
    fn round_trips_as_camel_case_json_and_rejects_unknown_fields() {
        let json = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        assert_eq!(
            json.pointer("/routing/switchThreshold"),
            Some(&serde_json::json!(0.75))
        );
        assert_eq!(
            json.pointer("/retractedRetention"),
            Some(&serde_json::json!("encrypted"))
        );
        let mut bad = json.clone();
        if let Some(routing) = bad.pointer_mut("/routing").and_then(|v| v.as_object_mut()) {
            routing.insert("surprise".into(), serde_json::json!(1));
        }
        assert!(serde_json::from_value::<AiPolicy>(bad).is_err());
    }

    #[test]
    fn rejects_out_of_range_thresholds_and_missing_builtins() {
        let mut p = AiPolicy::default();
        p.routing.switch_threshold = 1.5;
        p.pii.builtins.pop();
        let errors = p.validate().err().unwrap_or_default();
        let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
        assert!(fields.contains(&"/routing/switchThreshold"));
        assert!(fields.contains(&"/pii/builtins"));
    }

    #[test]
    fn bounds_custom_recognizers() {
        let mut p = AiPolicy::default();
        let mut r = custom();
        r.entity = "employee id".into();
        r.patterns.push(PatternSpec {
            regex: "x".repeat(MAX_PATTERN_LEN + 1),
            score: 0.5,
        });
        p.pii.custom = vec![r, custom(), custom()];
        let errors = p.validate().err().unwrap_or_default();
        let codes: Vec<(&str, &str)> = errors.iter().map(|e| (e.field.as_str(), e.code)).collect();
        assert!(codes.contains(&("/pii/custom/0/entity", "invalid_format")));
        assert!(codes.contains(&("/pii/custom/0/patterns/1/regex", "too_long")));
        assert!(codes.contains(&("/pii/custom", "duplicate")));
    }

    #[test]
    fn a_recognizer_needs_a_pattern_or_a_term() {
        let mut p = AiPolicy::default();
        let mut r = custom();
        r.patterns.clear();
        p.pii.custom = vec![r];
        let errors = p.validate().err().unwrap_or_default();
        assert!(
            errors
                .iter()
                .any(|e| e.field == "/pii/custom/0/patterns" && e.code == "required")
        );
    }

    #[test]
    fn a_policy_saved_under_the_old_taxonomy_still_loads() {
        let mut json = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        let old: Vec<serde_json::Value> = ["violence", "hate", "weapons", "jailbreak"]
            .iter()
            .map(|c| serde_json::json!({"category": c, "mode": "enforce", "strictness": "loose"}))
            .collect();
        if let Some(safety) = json.get_mut("safety") {
            safety["categories"] = serde_json::Value::Array(old);
        }
        let p: AiPolicy = serde_json::from_value(json).unwrap_or_default();
        assert_eq!(p.validate(), Ok(()));
        let rule = |c: SafetyCategory| p.safety.categories.iter().find(|r| r.category == c);
        // `hate` carries its saved setting over; a new category starts in the default state.
        assert_eq!(
            rule(SafetyCategory::UnethicalActs).map(|r| r.mode),
            Some(GuardMode::Enforce)
        );
        assert_eq!(
            rule(SafetyCategory::Copyright).map(|r| r.mode),
            Some(GuardMode::Monitor)
        );
        assert_eq!(p.safety.categories.len(), SafetyCategory::ALL.len());
    }

    #[test]
    fn an_unknown_safety_category_is_still_rejected() {
        let mut json = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        if let Some(safety) = json.get_mut("safety") {
            safety["categories"] = serde_json::json!([
                {"category": "gambling", "mode": "enforce", "strictness": "loose"}
            ]);
        }
        assert!(serde_json::from_value::<AiPolicy>(json).is_err());
    }

    #[test]
    fn a_policy_stored_before_the_second_backend_still_loads() {
        // Exactly what a row written before `engine`, `compare` and `decisionModel` existed holds.
        // `deny_unknown_fields` rejects a field the struct gained, so all three have to default;
        // refusing this document would take every tenant's routing offline until an admin re-saved
        // the policy.
        let current = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        let mut old = current.clone();
        if let Some(routing) = old
            .get_mut("routing")
            .and_then(|value| value.as_object_mut())
        {
            routing.remove("engine");
            routing.remove("compare");
            routing.remove("decisionModel");
        }
        assert!(
            old.pointer("/routing/engine").is_none(),
            "the fixture must not carry the new fields"
        );
        let loaded: AiPolicy = serde_json::from_value(old).unwrap_or_default();
        // `None` is "automatic", which is what those policies would have picked had the second
        // backend existed: the decision model when the deployment has one.
        assert_eq!(loaded.routing.engine, None);
        assert_eq!(
            RouterEngine::resolve(loaded.routing.engine, true),
            RouterEngine::DecisionModel
        );
        assert_eq!(
            RouterEngine::resolve(loaded.routing.engine, false),
            RouterEngine::Llm
        );
        assert!(!loaded.routing.compare);
        assert_eq!(loaded.routing.decision_model, None);
        assert_eq!(loaded, AiPolicy::default());
        assert_eq!(loaded.validate(), Ok(()));
    }

    #[test]
    fn the_engine_round_trips_as_snake_case_and_an_unknown_one_is_rejected() {
        let mut policy = AiPolicy::default();
        policy.routing.engine = Some(RouterEngine::Llm);
        policy.routing.compare = true;
        policy.routing.decision_model = Some("google/gemini-decision-1".to_owned());
        let json = serde_json::to_value(&policy).unwrap_or_default();
        assert_eq!(
            json.pointer("/routing/engine"),
            Some(&serde_json::json!("llm"))
        );
        assert_eq!(
            json.pointer("/routing/compare"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            json.pointer("/routing/decisionModel"),
            Some(&serde_json::json!("google/gemini-decision-1"))
        );
        let back: AiPolicy = serde_json::from_value(json.clone()).unwrap_or_default();
        assert_eq!(back, policy);

        // Automatic serializes as an explicit `null`, never as a missing key: a client that reads
        // the document back has to see the same choice it saved.
        policy.routing.engine = None;
        let automatic = serde_json::to_value(&policy).unwrap_or_default();
        assert_eq!(
            automatic.pointer("/routing/engine"),
            Some(&serde_json::Value::Null)
        );

        let mut bad = json;
        if let Some(routing) = bad.pointer_mut("/routing").and_then(|v| v.as_object_mut()) {
            routing.insert("engine".into(), serde_json::json!("quantum"));
        }
        assert!(serde_json::from_value::<AiPolicy>(bad).is_err());
    }

    #[test]
    fn a_stored_on_tie_both_loads_as_higher_confidence_and_is_never_written_back() {
        // F1: `both` stays readable so stored policies keep loading, but the document a client
        // reads back names the behaviour that actually runs.
        let mut json = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        if let Some(routing) = json
            .pointer_mut("/routing")
            .and_then(|value| value.as_object_mut())
        {
            routing.insert("onTie".into(), serde_json::json!("both"));
        }
        let loaded: AiPolicy = serde_json::from_value(json).unwrap_or_default();
        assert_eq!(loaded.routing.on_tie, TieAction::HigherConfidence);
        let written = serde_json::to_value(&loaded).unwrap_or_default();
        assert_eq!(
            written.pointer("/routing/onTie"),
            Some(&serde_json::json!("higher_confidence"))
        );
        assert_eq!(
            AiPolicy::default().routing.on_tie,
            TieAction::HigherConfidence
        );
    }

    #[test]
    fn automatic_engine_resolution_is_one_rule() {
        // With a decision model available, automatic means the decision model: the shipped default
        // is what makes every tenant use it the moment the operator sets a key.
        assert_eq!(
            RouterEngine::resolve(None, true),
            RouterEngine::DecisionModel
        );
        // Without one — on-prem, or Cloud before the key is set — automatic is the language model,
        // so the feature can never take routing offline.
        assert_eq!(RouterEngine::resolve(None, false), RouterEngine::Llm);
        // An explicit pick is never overridden by availability; the admin route refuses the one
        // combination that cannot work instead.
        assert_eq!(
            RouterEngine::resolve(Some(RouterEngine::Llm), true),
            RouterEngine::Llm
        );
        assert_eq!(
            RouterEngine::resolve(Some(RouterEngine::DecisionModel), false),
            RouterEngine::DecisionModel
        );
    }

    #[test]
    fn the_two_engines_name_what_the_decision_log_stores() {
        assert_eq!(RouterEngine::Llm.label(), "llm");
        assert_eq!(RouterEngine::DecisionModel.label(), "decision_model");
        assert_eq!(RouterEngine::Llm.other(), RouterEngine::DecisionModel);
        assert_eq!(RouterEngine::DecisionModel.other(), RouterEngine::Llm);
        assert_eq!(RouterEngine::default(), RouterEngine::Llm);
    }

    #[test]
    fn org_instructions_default_empty_and_old_policy_without_field_loads() {
        assert_eq!(OrgInstructions::default().text, "");
        assert_eq!(AiPolicy::default().instructions.text, "");
        let mut json = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        if let Some(obj) = json.as_object_mut() {
            obj.remove("instructions");
        }
        let loaded: AiPolicy = serde_json::from_value(json).unwrap_or_default();
        assert_eq!(loaded.instructions.text, "");
        assert_eq!(loaded.validate(), Ok(()));
    }

    #[test]
    fn org_instructions_char_limit_counts_unicode_scalars() {
        let mut p = AiPolicy::default();
        p.instructions.text = "é".repeat(MAX_ORG_INSTRUCTIONS_CHARS);
        assert_eq!(p.validate(), Ok(()));
        p.instructions.text = "é".repeat(MAX_ORG_INSTRUCTIONS_CHARS + 1);
        let errors = p.validate().err().unwrap_or_default();
        assert!(
            errors
                .iter()
                .any(|e| e.field == "/instructions/text" && e.code == "too_long"),
            "{errors:?}"
        );
    }

    #[test]
    fn org_instructions_reject_control_chars_except_newline_and_tab() {
        let mut p = AiPolicy::default();
        p.instructions.text = "hello\u{0}world".to_owned();
        let errors = p.validate().err().unwrap_or_default();
        assert!(
            errors
                .iter()
                .any(|e| e.field == "/instructions/text" && e.code == "invalid_format"),
            "{errors:?}"
        );
        p.instructions.text = "line one\nline\ttwo".to_owned();
        assert_eq!(p.validate(), Ok(()));
    }

    #[test]
    fn normalize_converts_crlf_and_cr_then_trims() {
        let mut p = AiPolicy::default();
        p.instructions.text = "\r\n  first\r\nsecond\rthird  \r\n".to_owned();
        p.normalize();
        assert_eq!(p.instructions.text, "first\nsecond\nthird");

        let mut ws = AiPolicy::default();
        ws.instructions.text = "  \r\n\t \n".to_owned();
        ws.normalize();
        assert_eq!(ws.instructions.text, "");
        assert_eq!(ws.validate(), Ok(()));
    }

    fn policy_with_override(text: &str) -> AiPolicy {
        let mut p = AiPolicy::default();
        p.defaults.art_direction = Some(PromptOverride {
            text: text.to_owned(),
            based_on: "art_direction@2".to_owned(),
        });
        p
    }

    #[test]
    fn a_policy_stored_before_defaults_existed_still_loads() {
        let mut json = serde_json::to_value(AiPolicy::default()).unwrap_or_default();
        if let Some(obj) = json.as_object_mut() {
            obj.remove("defaults");
        }
        let loaded: AiPolicy = serde_json::from_value(json).unwrap_or_default();
        assert_eq!(loaded.defaults, DefaultOverrides::default());
        assert_eq!(loaded.validate(), Ok(()));
    }

    #[test]
    fn prompt_override_validation_uses_the_defaults_pointer() {
        let required = policy_with_override("  \n ")
            .validate()
            .err()
            .unwrap_or_default();
        assert!(
            required
                .iter()
                .any(|e| e.field == "/defaults/artDirection/text" && e.code == "required"),
            "{required:?}"
        );
        let too_long = policy_with_override(&"é".repeat(MAX_PROMPT_OVERRIDE_CHARS + 1))
            .validate()
            .err()
            .unwrap_or_default();
        assert!(
            too_long
                .iter()
                .any(|e| e.field == "/defaults/artDirection/text" && e.code == "too_long"),
            "{too_long:?}"
        );
        let control = policy_with_override("hello\u{0}world")
            .validate()
            .err()
            .unwrap_or_default();
        assert!(
            control
                .iter()
                .any(|e| e.field == "/defaults/artDirection/text" && e.code == "invalid_format"),
            "{control:?}"
        );
        assert_eq!(
            policy_with_override(&"é".repeat(MAX_PROMPT_OVERRIDE_CHARS)).validate(),
            Ok(())
        );
    }

    #[test]
    fn prompt_override_normalises_like_org_instructions() {
        let mut p = policy_with_override("\r\n  brand colours\r\nsecond\rthird  \r\n");
        p.normalize();
        let text = p
            .defaults
            .art_direction
            .as_ref()
            .map(|override_| override_.text.as_str());
        assert_eq!(text, Some("brand colours\nsecond\nthird"));
        assert_eq!(p.validate(), Ok(()));
    }
}
