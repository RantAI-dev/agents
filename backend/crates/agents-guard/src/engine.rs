//! The L0 rule engine: compile a tenant's `PiiPolicy` once, then scan text in linear time.
//!
//! Nothing here does I/O. A policy is compiled when it is saved and when a turn starts; a scan is
//! pure work over a string, which is what keeps the input check under the 5 ms budget in the plan
//! (`docs/design/decision-engine.md` §4).

use std::cmp::Ordering;

use agents_core::ai_policy::{
    BuiltinEntity, BuiltinRule, CustomRecognizer, MAX_PATTERN_LEN, PiiAction, PiiPolicy,
};
use agents_kernel::FieldError;
use regex::{Regex, RegexBuilder};
use serde::Serialize;

use crate::builtins::{self, RecognizerDef};
use crate::validators::{Candidate, Check};

/// Upper bound on a compiled regex program. The `regex` crate compiles a bounded repetition by
/// expanding it, so `(?:a{1000}){1000}` is small to write and huge to compile; this limit is what
/// turns that from an out-of-memory into a field error on save.
pub(crate) const SIZE_LIMIT: usize = 1 << 20;

/// Upper bound on the lazy DFA cache. Without it a pattern with a large character-class product can
/// make a matching thread allocate hundreds of megabytes.
pub(crate) const DFA_SIZE_LIMIT: usize = 1 << 20;

/// How far before or after a match a context word still counts, in characters.
pub(crate) const CONTEXT_WINDOW: usize = 40;

/// Score added when a context word is near a match (Presidio's default bonus).
pub(crate) const CONTEXT_BOOST: f64 = 0.35;

/// Minimum score for a built-in finding; a `0.3` base plus context clears it, `0.3` alone does not.
const BUILTIN_MIN_SCORE: f64 = 0.5;

/// Which way the text is travelling: `Input` is the user's prompt, `Output` the model's answer.
/// The action of a rule is per direction because a secret blocks a prompt but only masks an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

/// One piece of personal data found in the text.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Label shown in a mask: a built-in's upper snake case name (`NIK`) or a custom entity.
    pub entity: String,
    /// Byte offset of the first character.
    pub start: usize,
    /// Byte offset one past the last character.
    pub end: usize,
    /// Confidence after context words, 0–1.
    pub score: f64,
    /// What the policy says to do with a finding in this direction.
    pub action: PiiAction,
    /// Which recognizer produced it (`builtin:nik`, or a custom recognizer's name).
    pub recognizer: String,
}

/// A policy compiled into the form the scanner runs.
#[derive(Debug)]
pub struct CompiledPolicy {
    recognizers: Vec<Recognizer>,
    allow_list: Vec<String>,
}

#[derive(Debug)]
struct Recognizer {
    id: String,
    entity: String,
    patterns: Vec<Pattern>,
    /// Whole-word terms that always score 1.0 (a custom recognizer's deny list).
    deny: Vec<Regex>,
    /// One alternation over all the context words, or `None` when the recognizer has none.
    context: Option<Regex>,
    min_score: f64,
    input: PiiAction,
    output: PiiAction,
}

#[derive(Debug)]
struct Pattern {
    regex: Regex,
    score: f64,
    check: Check,
}

impl Recognizer {
    fn action(&self, direction: Direction) -> PiiAction {
        match direction {
            Direction::Input => self.input,
            Direction::Output => self.output,
        }
    }
}

impl CompiledPolicy {
    /// Compile every enabled built-in and custom recognizer.
    ///
    /// All bad patterns are reported, not just the first: the admin page shows the field it needs
    /// to fix, keyed by JSON Pointer (`/pii/custom/3/patterns/0/regex`).
    pub fn compile(policy: &PiiPolicy) -> Result<Self, Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut recognizers = Vec::new();
        let mut seen: Vec<BuiltinEntity> = Vec::new();

        for rule in &policy.builtins {
            if !rule.enabled || seen.contains(&rule.entity) {
                // A duplicate entity would report every span twice; the policy validator rejects it,
                // and compiling the first one keeps the engine usable in the meantime.
                continue;
            }
            seen.push(rule.entity);
            match compile_builtin(builtins::definition(rule.entity), rule) {
                Ok(recognizer) => recognizers.push(recognizer),
                Err(mut found) => errors.append(&mut found),
            }
        }

        for (index, custom) in policy.custom.iter().enumerate() {
            if !custom.enabled {
                continue;
            }
            match compile_custom(custom, index) {
                Ok(recognizer) => recognizers.push(recognizer),
                Err(mut found) => errors.append(&mut found),
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Self {
            recognizers,
            allow_list: policy.allow_list.clone(),
        })
    }

    /// Entity labels of the recognizers this policy compiled (for detecting their placeholders).
    #[must_use]
    pub fn entity_names(&self) -> Vec<String> {
        self.recognizers
            .iter()
            .map(|recognizer| recognizer.entity.clone())
            .collect()
    }

    /// Every finding in `text`, sorted by position and never overlapping.
    ///
    /// A built-in whose action is `allow` is skipped entirely: it has no effect by definition, and
    /// skipping it keeps a large policy as cheap as a small one.
    pub fn scan(&self, text: &str, direction: Direction) -> Vec<Finding> {
        if text.is_empty() {
            return Vec::new();
        }
        let mut found = Vec::new();
        for recognizer in &self.recognizers {
            let action = recognizer.action(direction);
            if action == PiiAction::Allow {
                continue;
            }
            for pattern in &recognizer.patterns {
                for matched in pattern.regex.find_iter(text) {
                    self.consider(
                        recognizer,
                        text,
                        matched.start(),
                        matched.end(),
                        pattern.score,
                        pattern.check,
                        action,
                        &mut found,
                    );
                }
            }
            for deny in &recognizer.deny {
                for matched in deny.find_iter(text) {
                    self.consider(
                        recognizer,
                        text,
                        matched.start(),
                        matched.end(),
                        1.0,
                        Check::None,
                        action,
                        &mut found,
                    );
                }
            }
        }
        resolve_overlaps(found)
    }

    /// Apply the checks a match must pass before it becomes a finding: the shape check, the
    /// allow-list, then the score after context.
    #[allow(
        clippy::too_many_arguments,
        reason = "the arguments are the columns of one row of the recognition table"
    )]
    fn consider(
        &self,
        recognizer: &Recognizer,
        text: &str,
        start: usize,
        end: usize,
        base: f64,
        check: Check,
        action: PiiAction,
        out: &mut Vec<Finding>,
    ) {
        let candidate = Candidate { text, start, end };
        if !check.accepts(&candidate) {
            return;
        }
        if self
            .allow_list
            .iter()
            .any(|allowed| allowed == candidate.matched())
        {
            return;
        }
        let mut score = base;
        if context_hit(recognizer.context.as_ref(), text, start, end) {
            score = (score + CONTEXT_BOOST).min(1.0);
        }
        if score < recognizer.min_score {
            return;
        }
        out.push(Finding {
            entity: recognizer.entity.clone(),
            start,
            end,
            score,
            action,
            recognizer: recognizer.id.clone(),
        });
    }
}

fn build(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .size_limit(SIZE_LIMIT)
        .dfa_size_limit(DFA_SIZE_LIMIT)
        .build()
}

fn compile_builtin(
    definition: &'static RecognizerDef,
    rule: &BuiltinRule,
) -> Result<Recognizer, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut patterns = Vec::new();
    for pattern in definition.patterns {
        match build(pattern.regex) {
            Ok(regex) => patterns.push(Pattern {
                regex,
                score: pattern.score,
                check: pattern.check,
            }),
            // A built-in pattern is tested to compile; this branch exists so a broken constant can
            // never panic in a request.
            Err(error) => errors.push(FieldError::new(
                "/pii/builtins",
                "invalid_format",
                format!(
                    "The {} recognizer is unavailable: {error}",
                    definition.entity
                ),
            )),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let context = match compile_terms(definition.context, true) {
        Ok(context) => context,
        Err(error) => {
            return Err(vec![FieldError::new(
                "/pii/builtins",
                "invalid_format",
                format!(
                    "The {} context words are unavailable: {error}",
                    definition.entity
                ),
            )]);
        }
    };
    Ok(Recognizer {
        id: format!("builtin:{}", definition.slug),
        entity: definition.entity.to_owned(),
        patterns,
        deny: Vec::new(),
        context,
        min_score: BUILTIN_MIN_SCORE,
        input: rule.input,
        output: rule.output,
    })
}

fn compile_custom(custom: &CustomRecognizer, index: usize) -> Result<Recognizer, Vec<FieldError>> {
    let base = format!("/pii/custom/{index}");
    let mut errors = Vec::new();
    let check = Check::from(custom.validator);
    let mut patterns = Vec::new();

    for (position, spec) in custom.patterns.iter().enumerate() {
        let field = format!("{base}/patterns/{position}/regex");
        if spec.regex.chars().count() > MAX_PATTERN_LEN {
            errors.push(FieldError::new(
                field,
                "too_long",
                format!("At most {MAX_PATTERN_LEN} characters."),
            ));
            continue;
        }
        match build(&spec.regex) {
            Ok(regex) => patterns.push(Pattern {
                regex,
                score: spec.score.clamp(0.0, 1.0),
                check,
            }),
            Err(error) => errors.push(FieldError::new(
                field,
                "invalid_format",
                format!("The pattern is not a valid regular expression: {error}"),
            )),
        }
    }

    let context = compile_custom_terms(
        &custom.context,
        &format!("{base}/context"),
        "context words",
        &mut errors,
    );
    let deny = compile_custom_terms(
        &custom.deny_list,
        &format!("{base}/denyList"),
        "deny-list terms",
        &mut errors,
    )
    .into_iter()
    .collect();
    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(Recognizer {
        id: custom.name.clone(),
        entity: custom.entity.clone(),
        patterns,
        deny,
        context,
        min_score: custom.min_score.clamp(0.0, 1.0),
        input: custom.input,
        output: custom.output,
    })
}

/// Compile one term list, reporting the field it came from. Terms are escaped before they reach the
/// regex, so the only way this fails is the size limit; a tenant's context list is bounded anyway.
fn compile_custom_terms<T: AsRef<str>>(
    terms: &[T],
    field: &str,
    label: &str,
    errors: &mut Vec<FieldError>,
) -> Option<Regex> {
    match compile_terms(terms, true) {
        Ok(compiled) => compiled,
        Err(error) => {
            errors.push(FieldError::new(
                field.to_owned(),
                "invalid_format",
                format!("The {label} are not usable: {error}"),
            ));
            None
        }
    }
}

/// One alternation over `terms`, each term escaped and wrapped in `\b` on the sides where a word
/// boundary exists (a term that starts with `-` has none there). `None` when there are no terms.
fn compile_terms<T: AsRef<str>>(
    terms: &[T],
    case_insensitive: bool,
) -> Result<Option<Regex>, regex::Error> {
    let branches: Vec<String> = terms
        .iter()
        .map(|term| term.as_ref().trim())
        .filter(|term| !term.is_empty())
        .map(anchored)
        .collect();
    if branches.is_empty() {
        return Ok(None);
    }
    let pattern = if case_insensitive {
        format!("(?i)(?:{})", branches.join("|"))
    } else {
        format!("(?:{})", branches.join("|"))
    };
    build(&pattern).map(Some)
}

fn anchored(term: &str) -> String {
    let is_word = |character: char| character.is_alphanumeric() || character == '_';
    let lead = if term.chars().next().is_some_and(is_word) {
        r"\b"
    } else {
        ""
    };
    let trail = if term.chars().next_back().is_some_and(is_word) {
        r"\b"
    } else {
        ""
    };
    format!("{lead}{}{trail}", regex::escape(term))
}

/// Whether a context word appears within [`CONTEXT_WINDOW`] characters before or after the match.
///
/// The window is taken in characters, not bytes, so a match in Indonesian text with multibyte
/// characters keeps the same distance as one in ASCII.
fn context_hit(context: Option<&Regex>, text: &str, start: usize, end: usize) -> bool {
    let Some(context) = context else {
        return false;
    };
    let window_start = window_start(text, start, CONTEXT_WINDOW);
    let window_end = window_end(text, end, CONTEXT_WINDOW);
    text.get(window_start..window_end)
        .is_some_and(|window| context.is_match(window))
}

fn window_start(text: &str, at: usize, chars: usize) -> usize {
    let Some(prefix) = text.get(..at) else {
        return at;
    };
    prefix
        .char_indices()
        .rev()
        .nth(chars.saturating_sub(1))
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn window_end(text: &str, at: usize, chars: usize) -> usize {
    let Some(suffix) = text.get(at..) else {
        return at;
    };
    suffix
        .char_indices()
        .nth(chars)
        .map(|(index, _)| at + index)
        .unwrap_or(text.len())
}

/// Keep the highest score, then the longest span, then the alphabetically first label.
///
/// Overlap is resolved by dropping the loser completely, which is what Presidio's
/// `remove_duplicates` does: a shorter, more confident entity inside a longer one is a different
/// reading of the same bytes, and merging two labels into one span is not representable.
fn resolve_overlaps(mut findings: Vec<Finding>) -> Vec<Finding> {
    findings.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| (right.end - right.start).cmp(&(left.end - left.start)))
            .then_with(|| left.entity.cmp(&right.entity))
    });
    let mut kept: Vec<Finding> = Vec::with_capacity(findings.len());
    for finding in findings {
        let Some(last) = kept.last_mut() else {
            kept.push(finding);
            continue;
        };
        if finding.start >= last.end {
            kept.push(finding);
            continue;
        }
        let better = finding
            .score
            .total_cmp(&last.score)
            .then_with(|| (finding.end - finding.start).cmp(&(last.end - last.start)))
            // Reversed: the alphabetically smaller label wins, so the result does not depend on
            // recognizer order.
            .then_with(|| last.entity.cmp(&finding.entity))
            == Ordering::Greater;
        if better {
            *last = finding;
        }
    }
    kept
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    pub(crate) fn compiled(policy: &PiiPolicy) -> CompiledPolicy {
        match CompiledPolicy::compile(policy) {
            Ok(compiled) => compiled,
            Err(errors) => {
                assert!(errors.is_empty(), "policy did not compile: {errors:?}");
                CompiledPolicy {
                    recognizers: Vec::new(),
                    allow_list: Vec::new(),
                }
            }
        }
    }

    pub(crate) fn compiled_default() -> CompiledPolicy {
        compiled(&default_pii())
    }

    /// The tenant defaults from `AiPolicy::default()`; `PiiPolicy` deliberately has no `Default` of
    /// its own, because the built-in list must always be complete.
    pub(crate) fn default_pii() -> PiiPolicy {
        agents_core::ai_policy::AiPolicy::default().pii
    }

    pub(crate) fn compiled_with(policy: PiiPolicy) -> CompiledPolicy {
        compiled(&policy)
    }

    pub(crate) fn entity_ids(findings: &[Finding]) -> Vec<&str> {
        findings
            .iter()
            .map(|finding| finding.entity.as_str())
            .collect()
    }

    pub(crate) fn employee_id_recognizer() -> CustomRecognizer {
        CustomRecognizer {
            name: "Employee ID".into(),
            entity: "EMPLOYEE_ID".into(),
            enabled: true,
            patterns: vec![agents_core::ai_policy::PatternSpec {
                regex: r"\bEMP-\d{6}\b".into(),
                score: 0.6,
            }],
            context: vec!["NIP".into(), "karyawan".into()],
            validator: agents_core::ai_policy::Validator::None,
            deny_list: Vec::new(),
            input: PiiAction::Mask,
            output: PiiAction::Mask,
            min_score: 0.5,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;
    use agents_core::ai_policy::{PatternSpec, Validator};

    fn scan(text: &str) -> Vec<Finding> {
        compiled_default().scan(text, Direction::Input)
    }

    fn labels(text: &str) -> Vec<String> {
        scan(text)
            .into_iter()
            .map(|finding| finding.entity)
            .collect()
    }

    fn custom(name: &str, entity: &str, pattern: &str, score: f64) -> CustomRecognizer {
        CustomRecognizer {
            name: name.into(),
            entity: entity.into(),
            enabled: true,
            patterns: vec![PatternSpec {
                regex: pattern.into(),
                score,
            }],
            context: Vec::new(),
            validator: Validator::None,
            deny_list: Vec::new(),
            input: PiiAction::Mask,
            output: PiiAction::Mask,
            min_score: 0.5,
        }
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-9
    }

    #[test]
    fn the_default_policy_compiles_and_finds_a_nik() {
        let findings = scan("NIK 3171011708450001 tercatat");
        let nik = findings.iter().find(|f| f.entity == "NIK");
        let Some(nik) = nik else {
            assert_eq!(entity_ids(&findings), ["NIK"], "expected a NIK finding");
            return;
        };
        assert!(close(nik.score, 0.85), "context word raises 0.5 by 0.35");
        assert_eq!(nik.start, 4);
        assert_eq!(nik.end, 20);
        assert_eq!(nik.recognizer, "builtin:nik");
        assert_eq!(nik.action, PiiAction::Mask);
    }

    #[test]
    fn a_disabled_builtin_reports_nothing() {
        let mut policy = default_pii();
        for rule in &mut policy.builtins {
            rule.enabled = false;
        }
        let compiled = compiled_with(policy);
        assert!(
            compiled
                .scan("NIK 3171011708450001", Direction::Input)
                .is_empty()
        );
    }

    #[test]
    fn a_builtin_whose_action_is_allow_is_not_scanned() {
        let mut policy = default_pii();
        for rule in &mut policy.builtins {
            if rule.entity == BuiltinEntity::Nik {
                rule.input = PiiAction::Allow;
            }
        }
        let compiled = compiled_with(policy);
        assert!(
            compiled
                .scan("NIK 3171011708450001", Direction::Input)
                .is_empty()
        );
    }

    #[test]
    fn the_action_is_per_direction() {
        let text = "key sk-abcdefghijklmnopqrstuvwx is exposed";
        let policy = compiled_default();
        let input = policy.scan(text, Direction::Input);
        let output = policy.scan(text, Direction::Output);
        assert_eq!(
            input.first().map(|finding| finding.action),
            Some(PiiAction::Block)
        );
        assert_eq!(
            output.first().map(|finding| finding.action),
            Some(PiiAction::Mask)
        );
    }

    #[test]
    fn a_nik_look_alike_with_an_impossible_birth_date_is_not_a_nik() {
        // 30 February. Without the calendar check in the validator this number is a NIK, which is
        // exactly what the guard must not report.
        assert!(
            labels("NIK 3175013002990001")
                .iter()
                .all(|label| label != "NIK"),
            "30 February is not a birth date"
        );
        // Month 55 is caught by the month range rather than the calendar.
        assert!(
            labels("NIK 3175010155990001")
                .iter()
                .all(|label| label != "NIK"),
            "month 55 is not a month"
        );
        assert_eq!(labels("NIK 3171011708450001"), ["NIK"]);
    }

    #[test]
    fn a_nik_outside_the_province_range_is_not_a_nik() {
        assert!(
            labels("NIK 9971011708450001")
                .iter()
                .all(|label| label != "NIK")
        );
        assert!(
            labels("NIK 1071011708450001")
                .iter()
                .all(|label| label != "NIK")
        );
    }

    #[test]
    fn a_sixteen_digit_number_is_npwp_only_with_the_word_nearby() {
        let near = labels("NPWP 3171011708450001 terdaftar");
        assert_eq!(near, ["NPWP"]);
        let far = labels("nomor 3171011708450001 terdaftar");
        assert_eq!(far, ["NIK"]);
    }

    #[test]
    fn npwp_matches_both_the_formatted_and_plain_legacy_numbers() {
        assert_eq!(labels("NPWP 01.312.166.0-091.000"), ["NPWP"]);
        assert_eq!(labels("NPWP 016090524017000"), ["NPWP"]);
        assert!(
            labels("nomor 013121661091000")
                .iter()
                .all(|label| label != "NPWP"),
            "a wrong Luhn digit in the first nine digits is not a tax id"
        );
    }

    #[test]
    fn bpjs_needs_its_context_word() {
        assert!(labels("nomor 0001234567890").is_empty());
        let findings = scan("BPJS 0001234567890 terdaftar");
        assert_eq!(entity_ids(&findings), ["BPJS"]);
        assert!(close(
            findings.first().map(|f| f.score).unwrap_or_default(),
            0.65
        ));
        assert_eq!(labels("kartu indonesia sehat 0001234567890"), ["BPJS"]);
        assert_eq!(labels("KIS 0001234567890"), ["BPJS"]);
    }

    #[test]
    fn a_bank_account_needs_its_context_word() {
        assert!(labels("nomor 1234567890123").is_empty());
        assert_eq!(labels("rekening 1234567890123"), ["BANK_ACCOUNT"]);
        assert_eq!(
            labels("Please transfer to account number 1234567890 today"),
            ["BANK_ACCOUNT"]
        );
        assert_eq!(labels("norek 1234567890123456"), ["BANK_ACCOUNT"]);
    }

    #[test]
    fn phone_numbers_are_found_in_every_indonesian_spelling() {
        for text in [
            "081234567890",
            "0812-3456-7890",
            "0812 3456 7890",
            "+6281234567890",
            "6281234567890",
        ] {
            assert_eq!(labels(text), ["PHONE"], "{text}");
        }
    }

    #[test]
    fn an_e164_number_from_another_country_is_found() {
        assert_eq!(labels("call +14155552671 now"), ["PHONE"]);
    }

    #[test]
    fn payment_cards_must_pass_luhn() {
        assert_eq!(labels("4111 1111 1111 1111"), ["PAYMENT_CARD"]);
        assert_eq!(labels("4111-1111-1111-1111"), ["PAYMENT_CARD"]);
        assert!(labels("4111 1111 1111 1112").is_empty(), "Luhn fails");
    }

    #[test]
    fn card_shapes_and_a_card_after_kartu_or_card_are_found() {
        for card in [
            "4111 1111 1111 1111",
            "4111-1111-1111-1111",
            "378282246310005",
            "3782 822463 10005",
            "kartu 4111111111111111",
            "card 378282246310005",
        ] {
            assert_eq!(labels(card), ["PAYMENT_CARD"], "{card}");
        }
    }

    #[test]
    fn svg_numeric_attributes_are_not_payment_cards() {
        for source in [
            r#"<svg viewBox="1000 1000 2000 2008"><rect/></svg>"#,
            r#"<svg viewBox="0 0 10 10"><path d="M0 315 C 120 285 220 330 340 304"/></svg>"#,
            r#"<polygon points="1200 1080 1200 1080"/>"#,
            r#"<g transform="translate(1200 1080)"/>"#,
        ] {
            assert!(labels(source).is_empty(), "{source}");
        }
    }

    #[test]
    fn coordinates_and_decimals_are_not_payment_cards() {
        // Each digit run passes Luhn, so only its grouping tells it from a card.
        for source in [
            r#"<path d="M0 315 C 120 285 220 330 340 304"/>"#,
            r#"<path d="M0 0 C 110 190 190 248 280 212"/>"#,
            "const k = 0.5522847498307935;",
        ] {
            assert!(labels(source).is_empty(), "{source}");
        }
        for card in [
            "3782 822463 10005",
            "kartu no.4111111111111111",
            "41111111 11111111",
        ] {
            assert_eq!(labels(card), ["PAYMENT_CARD"], "{card}");
        }
    }

    #[test]
    fn a_card_number_near_the_word_kartu_becomes_a_card_not_a_nik() {
        // 4111 1111 1111 1111 also passes the NIK checks; the card's higher score wins the overlap.
        assert_eq!(labels("kartu 4111111111111111 saya"), ["PAYMENT_CARD"]);
    }

    #[test]
    fn emails_are_found_with_indonesian_and_english_context() {
        assert_eq!(labels("email budi.santoso@example.co.id"), ["EMAIL"]);
        assert_eq!(labels("kirim ke budi+tag@mail.example.id"), ["EMAIL"]);
        assert!(labels("bukan email di sini").is_empty());
    }

    #[test]
    fn ibans_must_pass_the_mod_97_check() {
        assert_eq!(labels("IBAN GR16 0110 1050 0000 1054 7023 795"), ["IBAN"]);
        assert!(
            labels("IBAN GR16 0110 1050 0000 1054 7023 796").is_empty(),
            "one wrong digit fails mod-97"
        );
    }

    #[test]
    fn ip_addresses_are_found_in_both_families() {
        assert_eq!(labels("server 192.168.1.10"), ["IP_ADDRESS"]);
        assert_eq!(labels("host 2001:db8::1"), ["IP_ADDRESS"]);
        assert!(labels("versi 1.2.3.999").is_empty());
    }

    #[test]
    fn addresses_every_machine_has_are_not_personal() {
        for source in [
            "http://127.0.0.1:8000",
            "--host 0.0.0.0",
            "http://[::1]:8000",
        ] {
            assert!(labels(source).is_empty(), "{source}");
        }
    }

    #[test]
    fn ip_addresses_are_found_in_every_spelling_and_at_sentence_end() -> Result<(), String> {
        for (source, expected) in [
            ("fdab::beef", "fdab::beef"),
            ("2001:db8::1:2", "2001:db8::1:2"),
            ("2001:db8::7.", "2001:db8::7"),
            ("192.168.1.10.", "192.168.1.10"),
            ("(192.168.1.10)", "192.168.1.10"),
            ("\"2001:db8::1:2\"", "2001:db8::1:2"),
            ("(fdab::beef)", "fdab::beef"),
            ("\"192.168.1.10\"", "192.168.1.10"),
        ] {
            let findings = scan(source);
            let ip = findings
                .iter()
                .find(|finding| finding.entity == "IP_ADDRESS")
                .ok_or_else(|| format!("{source}: {findings:?}"))?;
            assert_eq!(
                source.get(ip.start..ip.end),
                Some(expected),
                "{source}: {findings:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn double_colons_in_source_code_are_not_ip_addresses() {
        for source in [
            "body::before { content: \"\"; }",
            ".card::after { content: \"\"; }",
            "a::before",
            "let sum = Facade::add(1, 2);",
            "std::fmt",
            "a1::add",
            "ns::abc::def",
        ] {
            assert!(labels(source).is_empty(), "{source}");
        }
        for address in [
            "[2001:db8::7]:8080",
            "fe80::1%eth0",
            "2001:db8::/32",
            "ip=2001:db8::a1",
        ] {
            assert_eq!(labels(address), ["IP_ADDRESS"], "{address}");
        }
    }

    #[test]
    fn each_secret_shape_is_found() {
        for secret in [
            "sk-abcdefghijklmnopqrstuvwx",
            "rantai_sk_abcdefghijklmnop",
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "xoxb-1234567890-abcdef",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
        ] {
            let found = labels(&format!("token {secret} bocor"));
            assert_eq!(found, ["SECRET"], "{secret}");
        }
    }

    #[test]
    fn a_pem_private_key_block_is_one_finding() {
        let text = "-----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJBAK\n-----END RSA PRIVATE KEY-----";
        let findings = scan(text);
        assert_eq!(entity_ids(&findings), ["SECRET"]);
        assert_eq!(
            findings.first().map(|f| (f.start, f.end)),
            Some((0, text.len()))
        );
    }

    #[test]
    fn findings_are_sorted_and_never_overlap() {
        let text = "NIK 3171011708450001, kartu 4111 1111 1111 1111, email \
                    budi@example.co.id, server 10.0.0.1";
        let findings = compiled_default().scan(text, Direction::Input);
        assert!(findings.len() >= 4, "{findings:?}");
        let mut cursor = 0usize;
        for finding in &findings {
            assert!(finding.start >= cursor, "overlap at {finding:?}");
            assert!(finding.end > finding.start, "empty span at {finding:?}");
            assert!(finding.end <= text.len(), "past the end at {finding:?}");
            assert!((0.0..=1.0).contains(&finding.score), "score {finding:?}");
            cursor = finding.end;
        }
    }

    #[test]
    fn order_numbers_and_timestamps_are_not_pii() {
        for text in [
            "Pesanan 20240115123456 sudah dikirim",
            "dikirim 2024-01-15 12:34:56 WIB",
            "invoice INV-2024-0042 total 250000",
        ] {
            assert!(labels(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_custom_recognizer_matches_and_its_context_raises_the_score() {
        let policy = compiled_with(PiiPolicy {
            custom: vec![employee_id_recognizer()],
            ..default_pii()
        });
        let bare = policy.scan("EMP-123456 aktif", Direction::Input);
        let with_context = policy.scan("NIP EMP-123456 aktif", Direction::Input);
        assert_eq!(entity_ids(&bare), ["EMPLOYEE_ID"]);
        assert!(close(
            bare.first().map(|f| f.score).unwrap_or_default(),
            0.6
        ));
        assert!(close(
            with_context.first().map(|f| f.score).unwrap_or_default(),
            0.95
        ));
        assert_eq!(
            with_context.first().map(|f| f.recognizer.as_str()),
            Some("Employee ID")
        );
    }

    #[test]
    fn a_custom_recognizer_uses_its_validator() {
        let mut recognizer = custom("Employee NIK", "EMPLOYEE_NIK", r"\b\d{16}\b", 0.6);
        recognizer.validator = Validator::Nik;
        let policy = compiled_with(PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        });
        // The custom recognizer scores higher than the built-in, so it wins the same span.
        assert_eq!(
            entity_ids(&policy.scan("3171011708450001", Direction::Input)),
            ["EMPLOYEE_NIK"]
        );
        assert!(
            policy
                .scan("3175010155990001", Direction::Input)
                .iter()
                .all(|finding| finding.entity != "EMPLOYEE_NIK"),
            "the custom recognizer applies the same NIK check"
        );
    }

    #[test]
    fn a_custom_recognizer_respects_its_minimum_score() {
        let mut recognizer = custom("Weak", "WEAK", r"\bID-\d{4}\b", 0.2);
        recognizer.min_score = 0.5;
        let policy = compiled_with(PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        });
        assert!(policy.scan("ID-1234", Direction::Input).is_empty());
    }

    #[test]
    fn a_deny_list_matches_case_insensitively_on_word_boundaries() {
        let mut recognizer = custom("Codename", "CODENAME", r"\bZZZ\b", 0.5);
        recognizer.deny_list = vec!["Project Phoenix".into()];
        let policy = compiled_with(PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        });
        let found = policy.scan("kode project phoenix aktif", Direction::Input);
        assert_eq!(entity_ids(&found), ["CODENAME"]);
        assert!(close(
            found.first().map(|f| f.score).unwrap_or_default(),
            1.0
        ));
        assert!(
            policy.scan("projectphoenix", Direction::Input).is_empty(),
            "a term only matches on a word boundary"
        );
    }

    #[test]
    fn the_allow_list_drops_an_exact_match() {
        let policy = compiled_with(PiiPolicy {
            allow_list: vec!["3171011708450001".into()],
            ..default_pii()
        });
        assert!(
            policy
                .scan("NIK 3171011708450001", Direction::Input)
                .is_empty()
        );
        assert_eq!(
            entity_ids(&policy.scan("NIK 3171011708450002", Direction::Input)),
            ["NIK"]
        );
    }

    #[test]
    fn overlaps_keep_the_highest_score() {
        let policy = compiled_with(PiiPolicy {
            custom: vec![
                custom("Weak", "WEAK", r"\d{6}", 0.6),
                custom("Strong", "STRONG", r"\d{6}", 0.9),
            ],
            ..default_pii()
        });
        assert_eq!(
            entity_ids(&policy.scan("123456", Direction::Input)),
            ["STRONG"]
        );
    }

    #[test]
    fn overlaps_keep_the_longest_span_on_a_score_tie() {
        let policy = compiled_with(PiiPolicy {
            custom: vec![
                custom("Short", "SHORT", r"\d{4}", 0.8),
                custom("Long", "LONG", r"\d{6}", 0.8),
            ],
            ..default_pii()
        });
        assert_eq!(
            entity_ids(&policy.scan("123456", Direction::Input)),
            ["LONG"]
        );
    }

    #[test]
    fn a_span_tie_is_broken_by_label_so_the_result_is_stable() {
        let policy = compiled_with(PiiPolicy {
            custom: vec![
                custom("Zulu", "ZULU", r"\d{4}", 0.8),
                custom("Alpha", "ALPHA", r"\d{4}", 0.8),
            ],
            ..default_pii()
        });
        assert_eq!(
            entity_ids(&policy.scan("1234", Direction::Input)),
            ["ALPHA"]
        );
    }

    #[test]
    fn context_is_capped_at_one() {
        let mut recognizer = custom("Contextual", "CONTEXTUAL", r"\bID-\d{4}\b", 0.9);
        recognizer.context = vec!["nomor".into()];
        let policy = compiled_with(PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        });
        let found = policy.scan("nomor ID-1234", Direction::Input);
        assert!(close(
            found.first().map(|f| f.score).unwrap_or_default(),
            1.0
        ));
    }

    #[test]
    fn a_context_word_outside_the_window_does_not_count() {
        let mut recognizer = custom("Contextual", "CONTEXTUAL", r"\bID-\d{4}\b", 0.3);
        recognizer.context = vec!["nomor".into()];
        let policy = compiled_with(PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        });
        let near = format!("nomor{}ID-1234", " ".repeat(CONTEXT_WINDOW - 6));
        let far = format!("nomor{}ID-1234", " ".repeat(CONTEXT_WINDOW));
        assert_eq!(
            entity_ids(&policy.scan(&near, Direction::Input)),
            ["CONTEXTUAL"]
        );
        assert!(policy.scan(&far, Direction::Input).is_empty());
    }

    #[test]
    fn context_matches_a_multi_word_phrase() {
        let findings = scan("nomor induk kependudukan 3171011708450001");
        assert_eq!(entity_ids(&findings), ["NIK"]);
        assert!(close(
            findings.first().map(|f| f.score).unwrap_or_default(),
            0.85
        ));
    }

    #[test]
    fn an_invalid_regex_is_reported_at_its_field() {
        let mut recognizer = custom("Broken", "BROKEN", "(", 0.5);
        recognizer.patterns.push(PatternSpec {
            regex: r"\b[0-9".into(),
            score: 0.5,
        });
        let errors = CompiledPolicy::compile(&PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        })
        .err()
        .unwrap_or_default();
        assert_eq!(errors.len(), 2);
        assert_eq!(
            errors.first().map(|error| error.field.as_str()),
            Some("/pii/custom/0/patterns/0/regex")
        );
        assert_eq!(
            errors.get(1).map(|error| error.field.as_str()),
            Some("/pii/custom/0/patterns/1/regex")
        );
    }

    #[test]
    fn a_pattern_too_long_is_reported_before_it_is_compiled() {
        let mut recognizer = custom("Long", "LONG", "x", 0.5);
        recognizer.patterns = vec![PatternSpec {
            regex: "a".repeat(MAX_PATTERN_LEN + 1),
            score: 0.5,
        }];
        let errors = CompiledPolicy::compile(&PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        })
        .err()
        .unwrap_or_default();
        assert_eq!(errors.first().map(|error| error.code), Some("too_long"));
    }

    #[test]
    fn a_hostile_pattern_is_rejected_by_the_size_limit() {
        // 16 characters on the wire, a million states once the repetition is expanded.
        let recognizer = custom("Hostile", "HOSTILE", "(?:a{1000}){1000}", 0.5);
        let errors = CompiledPolicy::compile(&PiiPolicy {
            custom: vec![recognizer],
            ..default_pii()
        })
        .err()
        .unwrap_or_default();
        assert_eq!(
            errors.first().map(|error| error.field.as_str()),
            Some("/pii/custom/0/patterns/0/regex")
        );
        assert_eq!(
            errors.first().map(|error| error.code),
            Some("invalid_format")
        );
    }

    #[test]
    fn an_unknown_custom_entity_never_shadows_a_builtin() {
        let policy = compiled_with(PiiPolicy {
            custom: vec![custom("Email masquerade", "EMAIL", r"\bID-\d{2}\b", 0.9)],
            ..default_pii()
        });
        let found = policy.scan("budi@example.id", Direction::Input);
        assert_eq!(
            found.first().map(|finding| finding.recognizer.as_str()),
            Some("builtin:email")
        );
    }
}
