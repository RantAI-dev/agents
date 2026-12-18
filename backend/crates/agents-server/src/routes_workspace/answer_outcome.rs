//! Run-level answer disposition: delivered, withdrawn, or masked spans (design §4.3).
//!
//! The L2 guard decides *after* tokens have already reached the client, so the disposition has
//! two consumers: the SSE emitter (a live `retract` / `redact` frame, kept in the frame log for
//! Redis replay) and `persist` (a tombstone, or masked text). Both read this one value, so the
//! frames a client sees and the row a later turn reads can never disagree.
//!
//! Answer slot `0` is the only slot today. The design keeps a second answer (a tie) on slot `1`;
//! the field exists now so the client contract does not change when that ships.

use agents_runtime::stream::StreamEventKind;

use super::chat_guard::PII_OUTPUT_REASON;
use super::kb_tools::SseEmitter;
use super::safety_guard::SAFETY_OUTPUT_REASON;

/// The only assistant answer slot a run delivers today.
pub(crate) const ANSWER_SLOT: u8 = 0;

/// `chat_messages.retraction_reason` when the provider's model refused to answer.
pub(crate) const MODEL_REFUSAL_REASON: &str = "model_refusal";

/// SQL condition on `chat_messages m`: may a later model call read this row?
///
/// A withdrawn answer is gone, but its question may stay so a follow-up still makes sense. When the
/// prompt itself was refused, its text must not come back either. The reason code on the tombstone
/// tells the two apart; a code not known to be about the answer counts as a refused prompt. That
/// includes `safety_unavailable`, which both sides write.
///
/// A turn cut off at the output limit stays replayable (product decision); a failed run does not.
/// A stopped question got no answer when it was stopped, whether its checks ran (`checked`) or
/// not (`unchecked`), so it is not replayed. A checked stopped partial answer with text does stay
/// in history, as the existing lifecycle test requires.
pub(crate) fn replayable_message() -> String {
    format!(
        "m.status = 'active' AND m.role <> 'tool' AND m.finish_outcome IS DISTINCT FROM 'failed' \
         AND NOT (m.role = 'user' AND m.stopped IS NOT NULL) \
         AND NOT (m.role = 'assistant' AND m.stopped IS NOT NULL \
                  AND COALESCE(btrim(m.content #>> '{{}}'::text[]), '') = '') \
         AND NOT (m.role = 'user' AND EXISTS ( \
           SELECT 1 FROM chat_messages a \
           WHERE a.session_id = m.session_id AND a.seq = m.seq + 1 \
             AND a.role = 'assistant' AND a.status = 'retracted' \
             AND COALESCE(a.retraction_reason, '') NOT IN \
               ('{PII_OUTPUT_REASON}', '{SAFETY_OUTPUT_REASON}', '{MODEL_REFUSAL_REASON}')))"
    )
}

/// What happened to the assistant answer of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnswerOutcome {
    /// The answer stands and may be persisted as written.
    Delivered,
    /// The whole answer is withdrawn; its text must never be persisted or replayed to a model.
    Retracted { reason_code: String },
}

/// One masked span the client already received as a `redact` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppliedRedaction {
    /// UTF-16 code-unit offset into the assistant answer, inclusive.
    pub start: u32,
    /// UTF-16 code-unit offset into the assistant answer, exclusive.
    pub end: u32,
    /// Policy label the client renders in place of the span, e.g. `EMAIL`.
    pub label: String,
    pub slot: u8,
}

/// Everything the guard decided about this run's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunAnswer {
    pub(crate) outcome: AnswerOutcome,
    pub(crate) redactions: Vec<AppliedRedaction>,
}

impl RunAnswer {
    /// Starts a run with nothing withdrawn. The L2 guard in P1 replaces the reason code here.
    pub(crate) fn from_retraction(reason_code: Option<String>) -> Self {
        let outcome = match reason_code {
            Some(reason_code) => AnswerOutcome::Retracted { reason_code },
            None => AnswerOutcome::Delivered,
        };
        Self {
            outcome,
            redactions: Vec::new(),
        }
    }

    /// Withdraws a delivered answer when the provider's model refused to answer. A stricter
    /// policy reason already on the answer wins.
    #[must_use]
    pub(crate) fn withdrawn_for_model_refusal(self) -> Self {
        if self.retraction_reason().is_some() {
            self
        } else {
            Self::from_retraction(Some(MODEL_REFUSAL_REASON.to_owned()))
        }
    }

    /// The assistant content to persist: empty for a tombstone, masked for delivered text.
    #[must_use]
    pub(crate) fn persisted_content(&self, reply: &str) -> String {
        match self.outcome {
            AnswerOutcome::Retracted { .. } => String::new(),
            AnswerOutcome::Delivered => mask_redactions(reply, &self.redactions),
        }
    }

    /// The text the retention store keeps for a retracted answer, if this run was retracted.
    ///
    /// It is the text the user would otherwise have received: the answer after L0 masking. A turn
    /// refused before an answer existed (an input block, a topic refusal) keeps the masked prompt
    /// instead, because the reason for the refusal is what an audit reader has to judge.
    #[must_use]
    pub(crate) fn retained_text(&self, reply: &str, masked_prompt: &str) -> Option<String> {
        match self.outcome {
            AnswerOutcome::Delivered => None,
            AnswerOutcome::Retracted { .. } => match reply.trim() {
                "" => Some(masked_prompt.to_owned()),
                _ => Some(mask_redactions(reply, &self.redactions)),
            },
        }
    }

    /// `chat_messages.status` for the assistant row.
    #[must_use]
    pub(crate) fn message_status(&self) -> &'static str {
        match self.outcome {
            AnswerOutcome::Retracted { .. } => "retracted",
            AnswerOutcome::Delivered => "active",
        }
    }

    /// `chat_messages.retraction_reason` for the assistant row.
    #[must_use]
    pub(crate) fn retraction_reason(&self) -> Option<&str> {
        match self.outcome {
            AnswerOutcome::Retracted { ref reason_code } => Some(reason_code),
            AnswerOutcome::Delivered => None,
        }
    }
}

impl SseEmitter {
    /// Announces what happened to the answer (design §4.3 order: masks, then the withdrawal).
    ///
    /// The masks go out last span first. Clients replace each span in the text they already changed,
    /// and a label is not as long as what it hides, so an earlier span would move the later ones.
    pub(crate) async fn emit_outcome(&mut self, answer: &RunAnswer) {
        for redaction in answer.redactions.iter().rev() {
            self.emit_redact(redaction).await;
        }
        if let AnswerOutcome::Retracted { reason_code } = &answer.outcome {
            self.emit_retract(reason_code).await;
        }
    }

    /// Sends `retract` live and keeps it in the frame log so a replay reproduces the withdrawal.
    pub(crate) async fn emit_retract(&mut self, reason_code: &str) {
        self.emit(StreamEventKind::Retract {
            reason_code: reason_code.to_owned(),
            slot: ANSWER_SLOT,
        })
        .await;
    }

    /// Sends one `redact` frame live and keeps it in the frame log.
    pub(crate) async fn emit_redact(&mut self, redaction: &AppliedRedaction) {
        self.emit(StreamEventKind::Redact {
            start: redaction.start,
            end: redaction.end,
            label: redaction.label.clone(),
            slot: redaction.slot,
        })
        .await;
    }
}

/// Replaces every span with `[LABEL]`, interpreting offsets as UTF-16 code units.
///
/// Offsets that land inside a character (a surrogate pair, or a multibyte char) widen to that
/// whole character so a mask can never split one. Spans out of range or with `start >= end` are
/// ignored; overlapping spans merge into one mask using the leftmost span's label.
#[must_use]
pub(crate) fn mask_redactions(text: &str, redactions: &[AppliedRedaction]) -> String {
    if redactions.is_empty() {
        return text.to_owned();
    }
    let mut chars: Vec<(u32, u32)> = Vec::new();
    let mut offset = 0_u32;
    for ch in text.chars() {
        let width = u32::try_from(ch.len_utf16()).unwrap_or(1);
        chars.push((offset, offset.saturating_add(width)));
        offset = offset.saturating_add(width);
    }
    let total = offset;

    let mut spans: Vec<(u32, u32, String)> = Vec::new();
    for redaction in redactions {
        let start = redaction.start.min(total);
        let end = redaction.end.min(total);
        if start >= end {
            continue;
        }
        let Some(first) = chars.iter().position(|(_, char_end)| *char_end > start) else {
            continue;
        };
        let Some(last) = chars.iter().rposition(|(char_start, _)| *char_start < end) else {
            continue;
        };
        let (Some(first), Some(last)) = (chars.get(first), chars.get(last)) else {
            continue;
        };
        spans.push((first.0, last.1, redaction.label.clone()));
    }
    spans.sort_by_key(|(start, _, _)| *start);

    let mut merged: Vec<(u32, u32, String)> = Vec::new();
    for (start, end, label) in spans {
        match merged.last_mut() {
            Some(last) if start < last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end, label)),
        }
    }

    let mut out = String::with_capacity(text.len());
    let mut spans = merged.iter().peekable();
    let mut label_emitted = false;
    let mut cursor = 0_u32;
    for ch in text.chars() {
        let width = u32::try_from(ch.len_utf16()).unwrap_or(1);
        while spans.next_if(|(_, end, _)| cursor >= *end).is_some() {
            label_emitted = false;
        }
        match spans.peek() {
            Some((start, _, label)) if cursor >= *start => {
                if !label_emitted {
                    out.push('[');
                    out.push_str(label);
                    out.push(']');
                    label_emitted = true;
                }
            }
            _ => out.push(ch),
        }
        cursor = cursor.saturating_add(width);
    }
    // A span that runs to the very end has no following character to trigger the mask above.
    if let Some((_, _, label)) = spans.peek()
        && !label_emitted
    {
        out.push('[');
        out.push_str(label);
        out.push(']');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes_workspace::common::{event_name, frame};
    use agents_kernel::RunId;
    use agents_runtime::stream::StreamEventEnvelope;
    use tokio::sync::mpsc;

    fn redaction(start: u32, end: u32, label: &str) -> AppliedRedaction {
        AppliedRedaction {
            start,
            end,
            label: label.to_owned(),
            slot: ANSWER_SLOT,
        }
    }

    #[test]
    fn retract_frame_uses_the_retract_event_and_snake_case_fields() {
        let kind = StreamEventKind::Retract {
            reason_code: "org_policy".to_owned(),
            slot: ANSWER_SLOT,
        };
        assert_eq!(event_name(&kind), "retract");
        let envelope = StreamEventEnvelope {
            cursor: format!("{}:4", RunId::new()),
            seq: 4,
            kind,
        };
        let wire = frame(&envelope);
        assert!(wire.contains("event: retract"));
        assert!(wire.contains(r#"data: {"kind":"retract","reason_code":"org_policy","slot":0}"#));
    }

    #[test]
    fn redact_frame_uses_the_redact_event_and_utf16_offsets() {
        let kind = StreamEventKind::Redact {
            start: 8,
            end: 24,
            label: "EMAIL".to_owned(),
            slot: ANSWER_SLOT,
        };
        assert_eq!(event_name(&kind), "redact");
        let envelope = StreamEventEnvelope {
            cursor: format!("{}:5", RunId::new()),
            seq: 5,
            kind,
        };
        let wire = frame(&envelope);
        assert!(wire.contains("event: redact"));
        assert!(
            wire.contains(r#"data: {"kind":"redact","start":8,"end":24,"label":"EMAIL","slot":0}"#)
        );
    }

    #[tokio::test]
    async fn emitter_sends_controls_live_and_logs_them_after_the_deltas() {
        let run_id = RunId::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut emitter = SseEmitter::new(run_id, tx);
        emitter
            .emit(StreamEventKind::MessageDelta {
                text: "the answer".to_owned(),
            })
            .await;
        emitter.emit_redact(&redaction(4, 10, "EMAIL")).await;
        emitter.emit_retract("org_policy").await;
        emitter
            .emit(StreamEventKind::completed_without_messages())
            .await;

        let mut wire = String::new();
        while let Ok(Some(Ok(text))) =
            tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await
        {
            wire.push_str(&text);
        }
        let delta = wire.find("event: delta").unwrap_or(usize::MAX);
        let redact = wire.find("event: redact").unwrap_or(0);
        let retract = wire.find("event: retract").unwrap_or(0);
        let done = wire.find("event: done").unwrap_or(0);
        assert!(
            delta < redact && redact < retract && retract < done,
            "order: {wire}"
        );
        let seqs: Vec<u64> = emitter.frames.iter().map(|envelope| envelope.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2, 3]);
        assert_eq!(emitter.frames.len(), 4);
        assert!(matches!(
            emitter.frames.last().map(|frame| &frame.kind),
            Some(StreamEventKind::RunCompleted { .. })
        ));
    }

    #[tokio::test]
    async fn masks_applied_one_by_one_give_the_stored_answer() {
        let text = "🙂 mail bob@example.test or amy@example.test now";
        let answer = RunAnswer {
            outcome: AnswerOutcome::Delivered,
            redactions: vec![redaction(8, 24, "EMAIL"), redaction(28, 44, "EMAIL")],
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut emitter = SseEmitter::new(RunId::new(), tx);
        emitter.emit_outcome(&answer).await;

        let mut shown = text.to_owned();
        for frame in &emitter.frames {
            if let StreamEventKind::Redact {
                start, end, label, ..
            } = &frame.kind
            {
                shown = mask_redactions(&shown, &[redaction(*start, *end, label)]);
            }
        }
        assert_eq!(shown, "🙂 mail [EMAIL] or [EMAIL] now");
        assert_eq!(shown, answer.persisted_content(text));
    }

    #[test]
    fn touching_spans_keep_both_labels_as_the_client_shows_them() {
        let spans = [redaction(0, 3, "A"), redaction(3, 6, "B")];
        assert_eq!(mask_redactions("abcdef", &spans), "[A][B]");
    }

    #[test]
    fn delivered_answer_masks_utf16_spans() {
        let answer = RunAnswer::from_retraction(None);
        assert_eq!(
            answer.persisted_content("Contact bob@example.test now"),
            "Contact bob@example.test now"
        );
        let answer = RunAnswer {
            outcome: AnswerOutcome::Delivered,
            redactions: vec![redaction(8, 24, "EMAIL")],
        };
        assert_eq!(
            answer.persisted_content("Contact bob@example.test now"),
            "Contact [EMAIL] now"
        );
        assert_eq!(answer.message_status(), "active");
        assert_eq!(answer.retraction_reason(), None);
    }

    #[test]
    fn utf16_offsets_count_astral_characters_as_two_units() {
        // "Halo 🙂 " is 5 + 2 + 1 = 8 UTF-16 units, so "rahasia" starts at 8.
        let answer = RunAnswer {
            outcome: AnswerOutcome::Delivered,
            redactions: vec![redaction(8, 15, "SECRET")],
        };
        assert_eq!(
            answer.persisted_content("Halo 🙂 rahasia ini"),
            "Halo 🙂 [SECRET] ini"
        );
    }

    #[test]
    fn overlapping_and_out_of_range_spans_never_panic() {
        let answer = RunAnswer {
            outcome: AnswerOutcome::Delivered,
            redactions: vec![
                redaction(0, 6, "A"),
                redaction(3, 10, "B"),
                redaction(20, 30, "C"),
                redaction(5, 5, "D"),
                redaction(9, 2, "E"),
            ],
        };
        assert_eq!(answer.persisted_content("abcdefghij"), "[A]");
    }

    #[test]
    fn retracted_answer_persists_empty_and_carries_the_reason() {
        let answer = RunAnswer::from_retraction(Some("org_policy".to_owned()));
        assert_eq!(answer.persisted_content("anything at all"), "");
        assert_eq!(answer.message_status(), "retracted");
        assert_eq!(answer.retraction_reason(), Some("org_policy"));
    }

    #[test]
    fn the_retained_copy_is_the_answer_the_user_received_after_masking() {
        let answer = RunAnswer {
            outcome: AnswerOutcome::Retracted {
                reason_code: "pii_output".to_owned(),
            },
            redactions: vec![redaction(8, 24, "EMAIL")],
        };
        assert_eq!(
            answer.retained_text("Contact bob@example.test now", "the prompt"),
            Some("Contact [EMAIL] now".to_owned()),
            "the retained answer keeps the L0 mask the client already saw"
        );
        // A turn refused before an answer existed keeps the masked prompt instead.
        let refusal = RunAnswer::from_retraction(Some("pii_input".to_owned()));
        assert_eq!(
            refusal.retained_text("", "mail [EMAIL]"),
            Some("mail [EMAIL]".to_owned())
        );
        // A delivered answer was never withdrawn, so there is nothing separate to retain.
        assert_eq!(
            RunAnswer::from_retraction(None).retained_text("an answer", "a prompt"),
            None
        );
    }
}
