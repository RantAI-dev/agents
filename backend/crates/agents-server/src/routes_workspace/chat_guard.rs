//! The tenant's L0 personal-data rules applied to one chat turn (design §4.1, §4.3).
//!
//! Input is checked before any model call: a `block` finding refuses the turn, a `mask` finding
//! rewrites only the text sent to the model, and the stored user message keeps what the user typed.
//! Output streams through [`StreamMasker`] so an identifier is replaced before the client receives
//! it; a full scan after the stream catches a single token longer than the masker's hold-back cap
//! (a 200-character JWT), which becomes a `redact` frame plus a persisted mask.
//!
//! Compiled policies are cached per `(tenant, version)` in [`AiPolicyCache`]. Compiling is pure CPU
//! work, so it happens outside the turn's database transaction; a policy is never recompiled on
//! every turn, and a new version cannot read the previous version's recognizers.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use agents_core::ai_policy::PiiAction;
use agents_db::ai_policy::TenantAiPolicy;
use agents_guard::{CompiledPolicy, Direction, Finding, StreamMasker, mask, utf16_span};
use agents_kernel::TenantId;
use agents_runtime::stream::StreamEventKind;
use chrono::DateTime;
use serde_json::Value;
use uuid::Uuid;

use super::answer_outcome::{ANSWER_SLOT, AppliedRedaction, RunAnswer};
use super::kb_tools::SseEmitter;
use crate::AppState;

/// Reason codes persisted in `chat_messages.retraction_reason` and sent in the `retract` frame.
pub(crate) const PII_INPUT_REASON: &str = "pii_input";
pub(crate) const PII_OUTPUT_REASON: &str = "pii_output";

/// How many `(tenant, version)` compiled policies stay resident. A cache miss costs one compile of
/// a bounded rule set, so a small cap is enough and keeps a shared server's memory flat.
const CACHE_CAP: usize = 64;

/// Compiled policies keyed by `(tenant id, policy version)`.
///
/// The insertion order queue is what makes eviction deterministic: the oldest entry goes first.
/// A poisoned lock only loses caching, never correctness — the caller compiles and carries on.
#[derive(Debug, Default)]
pub struct AiPolicyCache {
    entries: HashMap<(Uuid, i32), Arc<CompiledPolicy>>,
    order: VecDeque<(Uuid, i32)>,
}

impl AiPolicyCache {
    fn get(&self, key: (Uuid, i32)) -> Option<Arc<CompiledPolicy>> {
        self.entries.get(&key).cloned()
    }

    fn insert(&mut self, key: (Uuid, i32), policy: Arc<CompiledPolicy>) {
        // A concurrent caller may have compiled and inserted the same version first.
        if self.entries.contains_key(&key) {
            return;
        }
        if self.order.len() >= CACHE_CAP
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key);
        self.entries.insert(key, policy);
    }
}

/// Returns the compiled form of the tenant's policy, compiling it once per version.
///
/// # Errors
/// Returns `Err(())` when a stored policy no longer compiles. That is a hard failure: running a
/// turn with no guard would be worse than refusing it.
pub(crate) fn compiled_policy(
    state: &AppState,
    tenant: TenantId,
    document: &TenantAiPolicy,
) -> Result<Arc<CompiledPolicy>, ()> {
    let key = (tenant.as_uuid(), document.version);
    if let Ok(cache) = state.ai_policy_cache.lock()
        && let Some(policy) = cache.get(key)
    {
        return Ok(policy);
    }
    let compiled = Arc::new(CompiledPolicy::compile(&document.policy.pii).map_err(|_| ())?);
    if let Ok(mut cache) = state.ai_policy_cache.lock() {
        cache.insert(key, Arc::clone(&compiled));
    }
    Ok(compiled)
}

/// What the input scan decided about the user's text.
pub(crate) struct InputGuard {
    /// The user's text with every finding replaced, which is what the model may see.
    pub masked: String,
    /// A finding whose action is `block`; the turn must not reach a model.
    pub blocked: bool,
    pub tally: PiiTally,
}

pub(crate) fn scan_input(policy: &CompiledPolicy, content: &str) -> InputGuard {
    let findings = policy.scan(content, Direction::Input);
    let blocked = findings
        .iter()
        .any(|finding| finding.action == PiiAction::Block);
    let masked = if findings.is_empty() {
        content.to_owned()
    } else {
        mask(content, &findings)
    };
    let mut tally = PiiTally::default();
    tally.add("input", &findings);
    InputGuard {
        masked,
        blocked,
        tally,
    }
}

/// Masks one stored history message before it becomes model input on a later turn.
///
/// User turns are read with the input rules and assistant turns with the output rules, because a
/// secret that was blocked on input is only masked once it is part of the transcript.
pub(crate) fn mask_history_message(policy: &CompiledPolicy, role: &str, text: &str) -> String {
    let direction = if role == "user" {
        Direction::Input
    } else {
        Direction::Output
    };
    let findings = policy.scan(text, direction);
    if findings.is_empty() {
        text.to_owned()
    } else {
        mask(text, &findings)
    }
}

/// Applies the input rules to every text in a JSON value about to leave for a model or a search
/// provider. Ids and timestamps are left alone: a digit rule must not break a reference.
pub(crate) fn mask_input_json(policy: &CompiledPolicy, value: &mut Value) {
    match value {
        Value::String(text) => {
            if Uuid::parse_str(text).is_err() && DateTime::parse_from_rfc3339(text).is_err() {
                *text = mask_history_message(policy, "user", text);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| mask_input_json(policy, item)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| mask_input_json(policy, field)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Masks the answer as it streams, then decides its disposition from the full text.
///
/// `push` returns only text that is safe to emit now; `finish` flushes the tail. The final verdict
/// scans the unmasked model output for a `block` action and the emitted answer for a finding the
/// hold-back buffer could not mask (a token longer than `MAX_HELD`).
pub(crate) struct OutputGuard<'a> {
    policy: Option<&'a CompiledPolicy>,
    masker: Option<StreamMasker<'a>>,
    raw: Option<String>,
}

impl<'a> OutputGuard<'a> {
    pub(crate) fn new(policy: Option<&'a CompiledPolicy>) -> Self {
        Self {
            policy,
            masker: policy.map(StreamMasker::new),
            raw: policy.map(|_| String::new()),
        }
    }

    pub(crate) fn push(&mut self, delta: &str) -> String {
        let Some(masker) = self.masker.as_mut() else {
            return delta.to_owned();
        };
        let Some(raw) = self.raw.as_mut() else {
            return delta.to_owned();
        };
        raw.push_str(delta);
        let mut out = masker.push(delta);
        // The masker's purpose is to hold the word currently being formed, not to buffer a whole
        // short answer until the model stops. A whitespace that cannot sit inside a grouped number
        // ends the word, so flushing there keeps first-token latency honest without splitting a
        // phone or card number. A newline always ends it; a PEM block split this way is caught by
        // the full scan at the end of the answer.
        if ends_a_word(raw) {
            out.push_str(&masker.finish());
        }
        out
    }

    pub(crate) fn finish(&mut self) -> String {
        self.masker
            .as_mut()
            .map(StreamMasker::finish)
            .unwrap_or_default()
    }

    /// Flushes the held tail into `reply` and emits it as one more delta.
    pub(crate) async fn flush(&mut self, reply: &mut String, emitter: &mut SseEmitter) {
        let tail = self.finish();
        if !tail.is_empty() {
            reply.push_str(&tail);
            emitter
                .emit(StreamEventKind::MessageDelta { text: tail })
                .await;
        }
    }

    /// Guards a reply that exists in full already: the local echo, which no model streams.
    pub(crate) fn whole(policy: &'a CompiledPolicy, raw: &str) -> (String, RunAnswer, PiiTally) {
        let mut guard = Self::new(Some(policy));
        let mut reply = guard.push(raw);
        reply.push_str(&guard.finish());
        let (answer, tally) = guard.verdict(&reply);
        (reply, answer, tally)
    }

    pub(crate) fn verdict(&self, emitted: &str) -> (RunAnswer, PiiTally) {
        match (self.policy, self.raw.as_deref()) {
            (Some(policy), Some(raw)) => finalize_output(policy, emitted, raw),
            _ => (RunAnswer::from_retraction(None), PiiTally::default()),
        }
    }
}

/// Whether the accumulated text ends at a boundary that no built-in identifier can cross.
///
/// A run of whitespace between two digits is part of a grouped phone, card, account or IBAN
/// number, so it keeps the buffer open. Any other trailing whitespace ends the current word, and a
/// newline ends it unconditionally.
fn ends_a_word(text: &str) -> bool {
    let mut chars = text.chars().rev();
    let Some(last) = chars.next() else {
        return false;
    };
    if !last.is_whitespace() {
        return false;
    }
    if last == '\n' {
        return true;
    }
    !chars
        .find(|character| !character.is_whitespace())
        .is_some_and(|character| character.is_ascii_digit())
}

fn finalize_output(policy: &CompiledPolicy, emitted: &str, raw: &str) -> (RunAnswer, PiiTally) {
    let raw_findings = policy.scan(raw, Direction::Output);
    let mut tally = PiiTally::default();
    tally.add("output", &raw_findings);
    if raw_findings
        .iter()
        .any(|finding| finding.action == PiiAction::Block)
    {
        return (
            RunAnswer::from_retraction(Some(PII_OUTPUT_REASON.to_owned())),
            tally,
        );
    }
    let mut answer = RunAnswer::from_retraction(None);
    for finding in policy.scan(emitted, Direction::Output) {
        // A block shape that only survives masking is still a policy violation, never a mask.
        if finding.action == PiiAction::Block {
            return (
                RunAnswer::from_retraction(Some(PII_OUTPUT_REASON.to_owned())),
                tally,
            );
        }
        let (start, end) = utf16_span(emitted, finding.start, finding.end);
        answer.redactions.push(AppliedRedaction {
            start,
            end,
            label: finding.entity,
            slot: ANSWER_SLOT,
        });
    }
    (answer, tally)
}

/// Counts per `(entity, direction, action)` for the per-turn tracing event.
///
/// It deliberately holds labels and counts, never the matched text: an entity name comes from the
/// policy (`NIK`, a custom `EMPLOYEE_ID`) and the summary is safe to log.
#[derive(Debug, Default)]
pub(crate) struct PiiTally {
    counts: BTreeMap<(String, &'static str, &'static str), usize>,
}

impl PiiTally {
    fn add(&mut self, direction: &'static str, findings: &[Finding]) {
        for finding in findings {
            let action = match finding.action {
                PiiAction::Allow => "allow",
                PiiAction::Mask => "mask",
                PiiAction::Block => "block",
            };
            let count = self
                .counts
                .entry((finding.entity.clone(), direction, action))
                .or_default();
            *count = count.saturating_add(1);
        }
    }

    pub(crate) fn summary(&self) -> String {
        if self.counts.is_empty() {
            return "-".to_owned();
        }
        self.counts
            .iter()
            .map(|((entity, direction, action), count)| {
                format!("{entity}:{direction}:{action}={count}")
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_core::ai_policy::AiPolicy;

    type TestResult<T = ()> = Result<T, String>;

    fn default_policy() -> TestResult<CompiledPolicy> {
        CompiledPolicy::compile(&AiPolicy::default().pii).map_err(|errors| format!("{errors:?}"))
    }

    #[test]
    fn input_mask_rewrites_only_the_model_text() -> TestResult {
        let policy = default_policy()?;
        let guard = scan_input(&policy, "NIK saya 3171011708450001");
        assert!(!guard.blocked);
        assert_eq!(guard.masked, "NIK saya [NIK]");
        assert_eq!(guard.tally.summary(), "NIK:input:mask=1");
        Ok(())
    }

    #[test]
    fn a_block_finding_refuses_the_turn() -> TestResult {
        let policy = default_policy()?;
        let guard = scan_input(&policy, "key sk-ABCDEFGHIJKLMNOPQRSTUVWX");
        assert!(guard.blocked);
        assert_eq!(guard.tally.summary(), "SECRET:input:block=1");
        Ok(())
    }

    #[test]
    fn a_long_token_survives_the_stream_and_is_redacted_at_the_end() -> TestResult {
        let policy = default_policy()?;
        let jwt = format!(
            "eyJ{}.eyJ{}.{}",
            "a".repeat(80),
            "b".repeat(80),
            "c".repeat(20)
        );
        let mut guard = OutputGuard::new(Some(&policy));
        let mut emitted = String::new();
        for chunk in jwt.as_bytes().chunks(16) {
            emitted.push_str(&guard.push(&String::from_utf8_lossy(chunk)));
        }
        emitted.push_str(&guard.finish());
        let (answer, tally) = guard.verdict(&emitted);
        assert_eq!(
            answer.outcome,
            super::super::answer_outcome::AnswerOutcome::Delivered
        );
        assert_eq!(answer.redactions.len(), 1);
        assert_eq!(
            answer.redactions.first().map(|r| r.label.as_str()),
            Some("SECRET")
        );
        assert_eq!(tally.summary(), "SECRET:output:mask=1");
        Ok(())
    }

    #[test]
    fn cache_evicts_only_when_full() -> TestResult {
        let compiled = Arc::new(default_policy()?);
        let mut cache = AiPolicyCache::default();
        let tenant = TenantId::new();
        for version in 1..=CACHE_CAP + 1 {
            cache.insert(
                (tenant.as_uuid(), i32::try_from(version).unwrap_or(0)),
                Arc::clone(&compiled),
            );
        }
        assert_eq!(cache.entries.len(), CACHE_CAP);
        assert_eq!(cache.order.len(), CACHE_CAP);
        assert!(cache.get((tenant.as_uuid(), 1)).is_none());
        Ok(())
    }

    #[test]
    fn a_word_boundary_flushes_before_the_answer_ends() -> TestResult {
        let policy = default_policy()?;
        let mut guard = OutputGuard::new(Some(&policy));
        assert_eq!(guard.push("Hello "), "Hello ");
        assert_eq!(guard.push("world"), "");
        assert_eq!(guard.finish(), "world");
        Ok(())
    }

    #[test]
    fn a_space_between_digits_never_flushes_a_grouped_number() -> TestResult {
        let policy = default_policy()?;
        let mut guard = OutputGuard::new(Some(&policy));
        assert_eq!(guard.push("Kartu 4111 "), "");
        assert_eq!(guard.push("1111 1111 1111 untuk bayar"), "");
        let tail = guard.finish();
        assert!(
            tail.contains("[PAYMENT_CARD]"),
            "grouped card was split: {tail}"
        );
        Ok(())
    }

    #[test]
    fn tally_summary_never_contains_the_matched_text() -> TestResult {
        let policy = default_policy()?;
        let guard = scan_input(&policy, "budi@example.co.id");
        let summary = guard.tally.summary();
        assert!(!summary.contains("budi@example.co.id"));
        assert_eq!(summary, "EMAIL:input:mask=1");
        Ok(())
    }
}
