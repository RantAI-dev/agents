//! Turning findings into text: placeholders, client-facing UTF-16 offsets, and the output
//! hold-back buffer.
//!
//! The stream masker exists because the model's answer is not held back until it is safe to send:
//! it streams. Masking each delta on its own would miss a number split across two deltas, so the
//! tail of the text is held until a delimiter arrives, and only then is it masked and emitted.

use std::collections::HashMap;

use crate::engine::{CONTEXT_WINDOW, CompiledPolicy, Direction, Finding};

/// Most characters the masker may hold back. Bounds how far emission can lag behind the model.
pub const MAX_HELD: usize = 64;

/// Reversible placeholders for personal data that must survive a model round trip.
///
/// Maps each placeholder (`[EMAIL_1]`) back to the original value. It lives in memory for one turn
/// only and is never serialized or logged: its `Debug` prints only the count.
#[derive(Clone, Default)]
pub struct Placeholders {
    by_placeholder: HashMap<String, String>,
    by_value: HashMap<String, String>,
    next: u32,
}

impl std::fmt::Debug for Placeholders {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Placeholders")
            .field("entries", &self.by_placeholder.len())
            .finish()
    }
}

impl Placeholders {
    /// Replaces the spans of `findings` with numbered `[ENTITY_n]` placeholders, keeping the
    /// originals in this map. The same value always receives the same placeholder and every new
    /// value receives the next number. Overlapping or out-of-range findings are skipped like in
    /// [`mask`].
    pub fn apply(&mut self, text: &str, findings: &[Finding]) -> String {
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for finding in findings {
            if finding.start < cursor || finding.end <= finding.start || finding.end > text.len() {
                continue;
            }
            let (Some(before), Some(value)) = (
                text.get(cursor..finding.start),
                text.get(finding.start..finding.end),
            ) else {
                continue;
            };
            out.push_str(before);
            if let Some(existing) = self.by_value.get(value) {
                out.push_str(existing);
            } else {
                self.next = self.next.saturating_add(1);
                let placeholder = format!("[{}_{}]", finding.entity, self.next);
                self.by_value.insert(value.to_owned(), placeholder.clone());
                self.by_placeholder
                    .insert(placeholder.clone(), value.to_owned());
                out.push_str(&placeholder);
            }
            cursor = finding.end;
        }
        if let Some(rest) = text.get(cursor..) {
            out.push_str(rest);
        }
        out
    }

    /// Puts known placeholders from `text` back to their original values. Unknown placeholders and
    /// everything else stay exactly as written.
    #[must_use]
    pub fn restore(&self, text: &str) -> String {
        if self.by_placeholder.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut at = 0usize;
        while at < text.len() {
            let Some(rest) = text.get(at..) else {
                break;
            };
            let Some(open) = rest.find('[') else {
                out.push_str(rest);
                break;
            };
            out.push_str(rest.get(..open).unwrap_or_default());
            let start = at.saturating_add(open);
            let after_open = start.saturating_add(1);
            let closed = text
                .get(after_open..)
                .and_then(|tail| tail.find(']'))
                .map(|close| after_open.saturating_add(close));
            if let Some(close) = closed
                && let Some(token) = text.get(start..=close)
                && let Some(original) = self.by_placeholder.get(token)
            {
                out.push_str(original);
                at = close.saturating_add(1);
                continue;
            }
            out.push('[');
            at = after_open;
        }
        out
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_placeholder.is_empty()
    }
}

/// Replaces every finding's span with a reversible numbered placeholder.
///
/// Findings are expected sorted and non-overlapping, as `scan` returns. Overlapping or out-of-range
/// findings are skipped, matching [`mask`].
pub fn pseudonymize(text: &str, findings: &[Finding]) -> (String, Placeholders) {
    let mut placeholders = Placeholders::default();
    let replaced = placeholders.apply(text, findings);
    (replaced, placeholders)
}

/// Replaces input-policy findings in `text` using an existing placeholder table, so a caller can
/// restore placeholders from the model reply with the same table.
pub fn pseudonymize_with(
    policy: &CompiledPolicy,
    placeholders: &mut Placeholders,
    text: &str,
) -> String {
    let findings = policy.scan(text, Direction::Input);
    placeholders.apply(text, &findings)
}

/// Whether `text` carries an `[ENTITY_n]` placeholder for one of `entities`.
#[must_use]
pub fn mentions_placeholder(text: &str, entities: &[String]) -> bool {
    let mut at = 0usize;
    while let Some(open) = text.get(at..).and_then(|rest| rest.find('[')) {
        let start = at.saturating_add(open);
        let inner_start = start.saturating_add(1);
        let Some(close) = text
            .get(inner_start..)
            .and_then(|tail| tail.find(']'))
            .map(|close| inner_start.saturating_add(close))
        else {
            return false;
        };
        if let Some(inner) = text.get(inner_start..close) {
            for entity in entities {
                if let Some(rest) = inner.strip_prefix(entity.as_str())
                    && let Some(number) = rest.strip_prefix('_')
                    && !number.is_empty()
                    && number.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return true;
                }
            }
        }
        at = start.saturating_add(1);
    }
    false
}

/// Replace each finding's span with `[LABEL]`.
///
/// Findings are expected sorted and non-overlapping, which is what `scan` returns. A finding that
/// overlaps the previous one, or that does not fall on the text, is skipped rather than trusted:
/// masking must never panic on a caller's order.
pub fn mask(text: &str, findings: &[Finding]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for finding in findings {
        if finding.start < cursor || finding.end <= finding.start || finding.end > text.len() {
            continue;
        }
        let (Some(before), Some(_matched)) = (
            text.get(cursor..finding.start),
            text.get(finding.start..finding.end),
        ) else {
            continue;
        };
        out.push_str(before);
        out.push('[');
        out.push_str(&finding.entity);
        out.push(']');
        cursor = finding.end;
    }
    if let Some(rest) = text.get(cursor..) {
        out.push_str(rest);
    }
    out
}

/// The finding's span in UTF-16 code units, which is what a JavaScript client indexes by.
///
/// Byte offsets from `scan` are always on a character boundary. Anything else (a client sending a
/// hand-cut offset) is floored to the nearest boundary instead of failing.
pub fn utf16_span(text: &str, start: usize, end: usize) -> (u32, u32) {
    let units = |at: usize| -> u32 {
        let mut boundary = at.min(text.len());
        while boundary > 0 && !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        let count: usize = text
            .get(..boundary)
            .unwrap_or_default()
            .chars()
            .map(char::len_utf16)
            .sum();
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    let (from, to) = (units(start), units(end));
    (from, to.max(from))
}

/// Masks the output of a streamed answer, delta by delta.
///
/// `push` returns the text that is safe to send now; `finish` flushes the tail. The concatenation is
/// identical to masking the whole answer at once for every identifier, email, phone, card and
/// account number, which is the property the equivalence test asserts over random split points.
///
/// Two shapes cannot be held within [`MAX_HELD`]: a PEM private-key block, and a single token longer
/// than 64 characters such as a long JWT. Those can be emitted in pieces before the pattern
/// completes. The mask applied to the stored message is a separate pass over the full text, and the
/// L2 output check is the second net for exactly this case.
pub struct StreamMasker<'a> {
    policy: &'a CompiledPolicy,
    pending: String,
}

impl<'a> StreamMasker<'a> {
    pub fn new(policy: &'a CompiledPolicy) -> Self {
        Self {
            policy,
            pending: String::new(),
        }
    }

    /// Add a delta and return the masked text that can be emitted now (possibly empty).
    pub fn push(&mut self, delta: &str) -> String {
        self.pending.push_str(delta);
        let boundary = emit_boundary(&self.pending);
        let emitted = self.masked_prefix(boundary);
        self.pending.drain(..boundary);
        emitted
    }

    /// Flush everything still held back. Call once, when the answer is complete.
    pub fn finish(&mut self) -> String {
        let pending = std::mem::take(&mut self.pending);
        let findings = self.policy.scan(&pending, Direction::Output);
        mask(&pending, &findings)
    }

    /// Characters currently held back. Never more than [`MAX_HELD`] once the buffer has filled.
    pub fn pending_chars(&self) -> usize {
        self.pending.chars().count()
    }

    /// Mask `pending[..boundary]` using findings from the whole buffer, so a context word that sits
    /// after the boundary still counts. Only findings that end at or before the boundary are
    /// emitted; anything crossing it is still open and stays in the buffer.
    fn masked_prefix(&self, boundary: usize) -> String {
        let Some(prefix) = self.pending.get(..boundary) else {
            return String::new();
        };
        let findings: Vec<Finding> = self
            .policy
            .scan(&self.pending, Direction::Output)
            .into_iter()
            .filter(|finding| finding.end <= boundary)
            .collect();
        mask(prefix, &findings)
    }
}

/// Where the next emission may stop, as a byte offset into `pending`.
///
/// Three rules, in order:
///
/// 1. never hold more than [`MAX_HELD`] characters (`floor`);
/// 2. never cut the trailing token, because it may still grow into a match;
/// 3. hold up to [`CONTEXT_WINDOW`] characters before that token, so a context word arriving in a
///    later delta still raises the score of a number that was already emitted.
///
/// The boundary always falls on a token start when one is available, which is what guarantees a
/// match can never straddle it: a token start is by definition a position no pattern can cross.
fn emit_boundary(pending: &str) -> usize {
    let chars: Vec<(usize, char)> = pending.char_indices().collect();
    let length = chars.len();
    if length == 0 {
        return 0;
    }
    let token_starts: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(index, (_, character))| {
            is_token_start(character) && is_token_break(&chars, *index)
        })
        .map(|(index, _)| index)
        .collect();
    let Some(&tail) = token_starts.last() else {
        // Nothing that can start a match: emit it all.
        return pending.len();
    };
    let floor = length.saturating_sub(MAX_HELD);
    if tail < floor {
        // The trailing token alone is longer than the cap; splitting it is unavoidable.
        return byte_at(&chars, floor);
    }
    let room = MAX_HELD - (length - tail);
    let desired = tail.saturating_sub(CONTEXT_WINDOW.min(room));
    let start = token_starts
        .iter()
        .copied()
        .filter(|start| *start <= desired && *start >= floor)
        .max()
        .or_else(|| {
            token_starts
                .iter()
                .copied()
                .filter(|start| *start >= floor)
                .max()
        })
        .unwrap_or(floor);
    byte_at(&chars, start)
}

fn byte_at(chars: &[(usize, char)], index: usize) -> usize {
    chars.get(index).map(|(byte, _)| *byte).unwrap_or(0)
}

/// A character that may begin a match: every identifier starts with a letter, a digit or `+`.
fn is_token_start(character: &char) -> bool {
    character.is_alphanumeric() || *character == '+'
}

/// A character that may sit inside a match: everything an identifier, an email or a key uses, plus a
/// space or dash between two digits (a grouped phone, card or account number).
fn is_token_continuation(chars: &[(usize, char)], index: usize) -> bool {
    let Some((_, character)) = chars.get(index) else {
        return false;
    };
    if character.is_alphanumeric()
        || matches!(character, '.' | '_' | '-' | '+' | '@' | ':' | '/' | '%')
    {
        return true;
    }
    if !character.is_whitespace() {
        return false;
    }
    let before = index
        .checked_sub(1)
        .and_then(|previous| chars.get(previous))
        .is_some_and(|(_, c)| c.is_ascii_digit());
    let after = chars
        .get(index + 1)
        .is_some_and(|(_, c)| c.is_ascii_digit());
    before && after
}

/// Whether `index` is the first character of a token: a token start whose predecessor cannot be part
/// of the same token.
fn is_token_break(chars: &[(usize, char)], index: usize) -> bool {
    match index.checked_sub(1) {
        Some(previous) => !is_token_continuation(chars, previous),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests_support::{compiled_default, compiled_with, default_pii};
    use agents_core::ai_policy::{PiiAction, PiiPolicy};

    fn default_policy() -> CompiledPolicy {
        compiled_default()
    }

    fn findings(text: &str) -> Vec<Finding> {
        default_policy().scan(text, Direction::Output)
    }

    #[test]
    fn mask_replaces_spans_and_keeps_the_rest() {
        let text = "NIK saya 3171011708450001, email budi@example.co.id.";
        let masked = mask(text, &findings(text));
        assert_eq!(masked, "NIK saya [NIK], email [EMAIL].");
    }

    #[test]
    fn mask_uses_the_custom_label() {
        let policy = compiled_with(PiiPolicy {
            custom: vec![crate::engine::tests_support::employee_id_recognizer()],
            ..default_pii()
        });
        let text = "NIP EMP-123456 aktif";
        let masked = mask(text, &policy.scan(text, Direction::Output));
        assert_eq!(masked, "NIP [EMPLOYEE_ID] aktif");
    }

    #[test]
    fn mask_skips_findings_that_overlap_or_fall_outside_the_text() {
        let text = "abcdef";
        let finding = |start: usize, end: usize| Finding {
            entity: "X".into(),
            start,
            end,
            score: 1.0,
            action: PiiAction::Mask,
            recognizer: "test".into(),
        };
        let masked = mask(
            text,
            &[finding(0, 3), finding(1, 4), finding(20, 24), finding(3, 3)],
        );
        assert_eq!(masked, "[X]def");
    }

    #[test]
    fn pseudonymize_numbers_distinct_values_and_reuses_a_value() -> Result<(), String> {
        let policy = compiled_default();
        let text = "a@example.id b@example.id c@example.id";
        let findings = policy.scan(text, Direction::Input);
        let (replaced, map) = pseudonymize(text, &findings);
        assert_eq!(replaced, "[EMAIL_1] [EMAIL_2] [EMAIL_3]");
        assert_eq!(map.restore(&replaced), text);
        let repeated = "a@example.id and a@example.id and c@example.id";
        let (replaced, map) = pseudonymize(repeated, &policy.scan(repeated, Direction::Input));
        assert_eq!(replaced, "[EMAIL_1] and [EMAIL_1] and [EMAIL_2]");
        assert_eq!(map.restore(&replaced), repeated);
        assert_eq!(map.restore("[EMAIL_1]"), "a@example.id");
        assert_eq!(map.restore("[EMAIL_2]"), "c@example.id");
        Ok(())
    }

    #[test]
    fn pseudonymize_keeps_block_findings_as_placeholders() -> Result<(), String> {
        let policy = compiled_default();
        let text = "secret sk-ABCDEFGHIJKLMNOPQRSTUVWX here";
        let findings = policy.scan(text, Direction::Input);
        assert!(findings.iter().any(|f| f.action == PiiAction::Block));
        let (replaced, map) = pseudonymize(text, &findings);
        assert_eq!(replaced, "secret [SECRET_1] here");
        assert_eq!(map.restore(&replaced), text);
        Ok(())
    }

    #[test]
    fn pseudonymize_skips_overlapping_findings() {
        let text = "abcdef";
        let finding = |start: usize, end: usize, entity: &str| Finding {
            entity: entity.into(),
            start,
            end,
            score: 1.0,
            action: PiiAction::Mask,
            recognizer: "test".into(),
        };
        let (replaced, map) = pseudonymize(
            text,
            &[
                finding(0, 3, "X"),
                finding(1, 4, "Y"),
                finding(20, 24, "Z"),
                finding(3, 3, "W"),
            ],
        );
        assert_eq!(replaced, "[X_1]def");
        assert_eq!(map.restore(&replaced), text);
    }

    #[test]
    fn pseudonymize_handles_multibyte_text() -> Result<(), String> {
        let policy = compiled_default();
        let text = "é😀 email budi@example.co.id selesai";
        let findings = policy.scan(text, Direction::Input);
        let (replaced, map) = pseudonymize(text, &findings);
        assert_eq!(replaced, "é😀 email [EMAIL_1] selesai");
        assert_eq!(map.restore(&replaced), text);
        assert_eq!(
            map.restore("é [EMAIL_1] 😀 [EMAIL_2]"),
            "é budi@example.co.id 😀 [EMAIL_2]"
        );
        Ok(())
    }

    #[test]
    fn restore_leaves_unknown_placeholders_and_other_text_alone() -> Result<(), String> {
        let policy = compiled_default();
        let text = "budi@example.co.id";
        let (_, map) = pseudonymize(text, &policy.scan(text, Direction::Input));
        assert_eq!(
            map.restore("[EMAIL_1] [EMAIL_1]"),
            "budi@example.co.id budi@example.co.id"
        );
        assert_eq!(
            map.restore("[EMAIL_2] [OTHER] plain"),
            "[EMAIL_2] [OTHER] plain"
        );
        // Restore is confined to the string it is given.
        assert_eq!(map.restore(""), "");
        assert_eq!(map.restore("[EMAIL_10]"), "[EMAIL_10]");
        Ok(())
    }

    #[test]
    fn mentions_placeholder_requires_an_entity_name_and_a_number() {
        let entities = vec!["EMAIL".to_owned(), "EMPLOYEE_ID".to_owned()];
        assert!(mentions_placeholder("<p>[EMAIL_1]</p>", &entities));
        assert!(mentions_placeholder("[EMPLOYEE_ID_12]", &entities));
        assert!(!mentions_placeholder("[EMAIL]", &entities));
        assert!(!mentions_placeholder("[EMAIL_x]", &entities));
        assert!(!mentions_placeholder("[OTHER_1]", &entities));
        assert!(!mentions_placeholder("plain text", &entities));
    }

    #[test]
    fn utf16_span_counts_code_units_not_bytes() {
        let text = "é😀NIK";
        // 'é' is 2 UTF-8 bytes / 1 unit, '😀' is 4 bytes / 2 units, so NIK starts at unit 3.
        assert_eq!(utf16_span(text, 6, 9), (3, 6));
        assert_eq!(utf16_span(text, 0, text.len()), (0, 6));
    }

    #[test]
    fn utf16_span_floors_an_offset_inside_a_character() {
        let text = "é";
        assert_eq!(utf16_span(text, 1, 2), (0, 1));
    }

    #[test]
    fn a_number_split_across_deltas_is_masked_whole() {
        let policy = default_policy();
        let mut masker = StreamMasker::new(&policy);
        let mut out = String::new();
        out.push_str(&masker.push("NIK saya 3171011708"));
        out.push_str(&masker.push("450001 dan"));
        out.push_str(&masker.finish());
        assert_eq!(out, "NIK saya [NIK] dan");
    }

    #[test]
    fn a_first_delta_with_no_delimiter_emits_nothing() {
        let policy = default_policy();
        let mut masker = StreamMasker::new(&policy);
        assert_eq!(masker.push("NIK saya 3171011708450001"), "");
        assert_eq!(masker.finish(), "NIK saya [NIK]");
    }

    #[test]
    fn the_buffer_never_holds_more_than_the_cap() {
        let policy = default_policy();
        let mut masker = StreamMasker::new(&policy);
        let text = "x".repeat(500);
        for chunk in text.as_bytes().chunks(7) {
            let delta = String::from_utf8_lossy(chunk);
            let _ = masker.push(&delta);
            assert!(masker.pending_chars() <= MAX_HELD);
        }
        let _ = masker.finish();
        assert_eq!(masker.pending_chars(), 0);
    }

    #[test]
    fn streaming_equals_masking_the_whole_text_at_once() {
        let policy = default_policy();
        for text in stream_fixtures() {
            let expected = mask(&text, &policy.scan(&text, Direction::Output));
            for chunks in split_sets(&text) {
                let mut masker = StreamMasker::new(&policy);
                let mut actual = String::new();
                for chunk in chunks {
                    actual.push_str(&masker.push(&chunk));
                    assert!(
                        masker.pending_chars() <= MAX_HELD,
                        "held more than {MAX_HELD} chars"
                    );
                }
                actual.push_str(&masker.finish());
                assert_eq!(actual, expected, "streaming differs for {text:?}");
            }
        }
    }

    /// Texts a real turn produces: Indonesian and English context, grouped numbers, and text with
    /// no finding at all.
    fn stream_fixtures() -> Vec<String> {
        vec![
            "NIK saya 3171011708450001 ya".to_string(),
            "my ktp number is 3171011708450001.".to_string(),
            "Hubungi +62 812-3456-7890 sekarang".to_string(),
            "Email: budi.santoso@example.co.id terima kasih".to_string(),
            "Kartu 4111 1111 1111 1111 untuk bayar".to_string(),
            "rekening 1234567890123 atas nama Budi".to_string(),
            "BPJS 0001234567890 anak saya".to_string(),
            "NPWP 01.312.166.0-091.000 sudah terdaftar".to_string(),
            "server 192.168.1.10 dan 2001:db8::1 aktif".to_string(),
            "Pesanan A-2024-0042 dikirim 15 Januari".to_string(),
            "Tidak ada data pribadi di sini.".to_string(),
            "GR16 0110 1050 0000 1054 7023 795".to_string(),
            "cp: +14155552671 atau 081234567890".to_string(),
        ]
    }

    /// Every single split point, then whole-text and one-character chunks, then random splits from a
    /// fixed seed. A fixed seed keeps the property test reproducible.
    fn split_sets(text: &str) -> Vec<Vec<String>> {
        let boundaries: Vec<usize> = text
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(text.len()))
            .collect();
        let mut sets = Vec::new();
        sets.push(vec![text.to_string()]);
        sets.push(text.chars().map(String::from).collect());
        for &at in &boundaries {
            if at == 0 || at == text.len() {
                continue;
            }
            if let (Some(left), Some(right)) = (text.get(..at), text.get(at..)) {
                sets.push(vec![left.to_string(), right.to_string()]);
            }
        }
        let mut state = 0x5eed_u64;
        for _ in 0..12 {
            let mut chunks = Vec::new();
            let mut cursor = 0usize;
            while cursor < text.len() {
                let step = 1 + (next_random(&mut state) as usize % 9);
                let end = boundaries
                    .iter()
                    .copied()
                    .find(|boundary| *boundary > cursor + step)
                    .unwrap_or(text.len());
                if let Some(chunk) = text.get(cursor..end) {
                    chunks.push(chunk.to_string());
                }
                cursor = end;
            }
            sets.push(chunks);
        }
        sets
    }

    fn next_random(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }
}
