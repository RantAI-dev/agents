//! Detachable run streams with durable `{run_id}:{seq}` cursors.
//!
//! `InMemoryStreamLog` models Redis `XADD run:{id} MAXLEN` plus a short mobile
//! disconnect grace window: trimmed events stay replayable inside the grace
//! period, after which a late reconnect gets an explicit `StreamGap`.

use std::collections::VecDeque;
use std::time::Duration;

use agents_kernel::{AgentId, MessageId, PrismId, RunId};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default mobile disconnect grace (inside the 60–120s blueprint window).
pub const DEFAULT_DISCONNECT_GRACE_SECS: u64 = 90;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamEventKind {
    /// First frame of a run. The agent-test sandbox carries the composed prompt's provenance
    /// (`id@rev` tokens, §3) here so its first event names the exact prompt revisions; ordinary
    /// chat runs omit it (skipped on the wire, so their frames are unchanged).
    RunStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_revs: Option<String>,
    },
    MessageDelta {
        text: String,
    },
    ToolCallStarted {
        call_id: String,
        name: String,
    },
    ToolResult {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        /// Structured approval request metadata when an MCP tool with `approval_policy = 'ask'`
        /// requires single-use human approval before execution.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_request: Option<serde_json::Value>,
    },
    Heartbeat,
    Citations {
        citations: Vec<serde_json::Value>,
    },
    /// Which agent answers this turn and which rule picked it (`docs/design/decision-engine.md`
    /// §3.4). Emitted immediately after `start` and before the user echo, so the answer can be
    /// labelled ("Answered by X · switch") while it streams.
    ///
    /// `step` is one of `named`, `sticky`, `decided` or `fallback`. `alternate_agent_id` is
    /// always `null` (side-by-side ties were never built, F1). Field names stay snake_case for the
    /// same reason as `retract`'s `reason_code`: the enum-level rename only renames variants.
    Route {
        agent_id: AgentId,
        agent_name: String,
        step: String,
        alternate_agent_id: Option<AgentId>,
    },
    /// Withdraws the whole assistant answer of this run after it already reached the client.
    ///
    /// `slot` is the answer slot inside the run (`0` today; a tie later delivers a second answer
    /// as slot `1`). `reason_code` is a stable policy code, never the phrase that tripped it.
    ///
    /// Wire fields stay snake_case (`reason_code`) because `StreamEventKind` sets
    /// `rename_all = "snake_case"` on the enum only: it renames variants, not fields, matching
    /// `tool_call`'s `call_id` / `tool_result`'s `elapsed_ms` the clients already decode.
    Retract {
        reason_code: String,
        slot: u8,
    },
    /// Masks one span of an already-streamed answer instead of withdrawing the whole message.
    ///
    /// `start`/`end` are UTF-16 code-unit offsets into the assistant answer text the client
    /// accumulated from this run's `delta` frames, excluding the first delta (the user echo).
    /// The client replaces `[start, end)` with `[LABEL]`; the label is a policy category, never
    /// the masked text itself.
    Redact {
        start: u32,
        end: u32,
        label: String,
        slot: u8,
    },
    /// The answer is stored. The ids are absent where no chat row exists (an agent preview).
    RunCompleted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_message_id: Option<MessageId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assistant_message_id: Option<MessageId>,
    },
    /// The person stopped the run, and what they had is stored. `assistant_message_id` is `null`
    /// when no answer text existed yet, so only the question was kept.
    RunCancelled {
        user_message_id: Option<MessageId>,
        assistant_message_id: Option<MessageId>,
    },
    RunFailed {
        reason: String,
    },
    /// The model stopped at its output limit and what it produced is stored as a partial answer.
    /// Distinct from `RunCompleted` (a finished answer) and `RunFailed` (no answer stands): the
    /// client keeps the partial text but must not present it as done.
    RunTruncated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_message_id: Option<MessageId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assistant_message_id: Option<MessageId>,
    },
    /// The artifacts of the finished answer the server saved as Prisms, announced one frame
    /// before the terminal `done`/`truncated` frame so the client links its cards without a
    /// second round trip. Field names stay snake_case like the other frames' fields.
    PrismsSaved {
        artifacts: Vec<SavedPrismArtifact>,
    },
}

/// One artifact named by a [`StreamEventKind::PrismsSaved`] frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPrismArtifact {
    pub binding_key: String,
    pub kind: String,
    /// `saved`, `conflict` or `failed` (not saved).
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prism_id: Option<PrismId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<i32>,
    pub ordinal: i32,
}

impl StreamEventKind {
    /// The end of a run that stored no chat message.
    #[must_use]
    pub const fn completed_without_messages() -> Self {
        Self::RunCompleted {
            user_message_id: None,
            assistant_message_id: None,
        }
    }

    /// Whether this is the last frame of its run.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::RunCompleted { .. }
                | Self::RunCancelled { .. }
                | Self::RunFailed { .. }
                | Self::RunTruncated { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StreamEventEnvelope {
    /// Stable `Last-Event-ID`: `"{run_id}:{seq}"`.
    pub cursor: String,
    pub seq: u64,
    pub kind: StreamEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamGap {
    pub requested: String,
    pub oldest_retained: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayResult {
    Events(Vec<StreamEventEnvelope>),
    Gap(StreamGap),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReplayError {
    #[error("malformed stream cursor: {0}")]
    MalformedCursor(String),
    #[error("unknown run for cursor: {0}")]
    UnknownRun(String),
    #[error("cursor was never issued: {0}")]
    CursorNotFound(String),
}

/// Parses the sequence number out of a `{run_id}:{seq}` cursor.
#[must_use]
pub fn cursor_seq(cursor: &str) -> Option<u64> {
    cursor
        .rsplit_once(':')
        .and_then(|(_, seq)| seq.parse::<u64>().ok())
}

#[derive(Debug, Default, Clone)]
struct StreamState {
    next_seq: u64,
    active: VecDeque<(StreamEventEnvelope, DateTime<Utc>)>,
    /// Events past `MAXLEN`, kept only until the disconnect grace expires.
    overflow: VecDeque<(StreamEventEnvelope, DateTime<Utc>)>,
}

pub struct InMemoryStreamLog {
    max_len: usize,
    grace: Duration,
    clock: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    streams: std::collections::HashMap<String, StreamState>,
}

impl InMemoryStreamLog {
    #[must_use]
    pub fn new(max_len: usize, grace: Duration) -> Self {
        Self::with_clock(max_len, grace, Utc::now)
    }

    /// Injectable clock keeps grace-window replay deterministic in tests.
    pub fn with_clock<F>(max_len: usize, grace: Duration, clock: F) -> Self
    where
        F: Fn() -> DateTime<Utc> + Send + Sync + 'static,
    {
        Self {
            max_len: max_len.max(1),
            grace,
            clock: Box::new(clock),
            streams: std::collections::HashMap::new(),
        }
    }

    /// Appends one event and returns its durable envelope.
    pub fn append(&mut self, run_id: RunId, kind: StreamEventKind) -> StreamEventEnvelope {
        let now = (self.clock)();
        let key = run_id.to_string();
        let state = self.streams.entry(key.clone()).or_default();
        let seq = state.next_seq;
        state.next_seq = state.next_seq.saturating_add(1);
        let envelope = StreamEventEnvelope {
            cursor: format!("{key}:{seq}"),
            seq,
            kind,
        };
        state.active.push_back((envelope.clone(), now));

        while state.active.len() > self.max_len {
            if let Some(item) = state.active.pop_front() {
                state.overflow.push_back(item);
            }
        }
        let grace_delta = TimeDelta::from_std(self.grace).unwrap_or_default();
        while let Some((_, appended_at)) = state.overflow.front() {
            if now.signed_duration_since(*appended_at) > grace_delta {
                state.overflow.pop_front();
            } else {
                break;
            }
        }
        envelope
    }

    /// Replays every event after `last_event_id`, or reports a trim gap.
    ///
    /// # Errors
    /// Returns `ReplayError` for malformed, unknown or never-issued cursors.
    pub fn replay_after(&self, last_event_id: &str) -> Result<ReplayResult, ReplayError> {
        let Some((run, raw_seq)) = last_event_id.rsplit_once(':') else {
            return Err(ReplayError::MalformedCursor(last_event_id.to_owned()));
        };
        let Some(seq) = raw_seq.parse::<u64>().ok() else {
            return Err(ReplayError::MalformedCursor(last_event_id.to_owned()));
        };
        let state = self
            .streams
            .get(run)
            .ok_or_else(|| ReplayError::UnknownRun(run.to_owned()))?;

        if let Some(position) = state.active.iter().position(|(event, _)| event.seq == seq) {
            let events = state
                .active
                .iter()
                .skip(position.saturating_add(1))
                .map(|(event, _)| event.clone())
                .collect();
            return Ok(ReplayResult::Events(events));
        }

        if let Some(position) = state
            .overflow
            .iter()
            .position(|(event, _)| event.seq == seq)
        {
            let now = (self.clock)();
            let grace_delta = TimeDelta::from_std(self.grace).unwrap_or_default();
            let mut events: Vec<StreamEventEnvelope> = state
                .overflow
                .iter()
                .skip(position.saturating_add(1))
                .filter(|(_, appended_at)| now.signed_duration_since(*appended_at) <= grace_delta)
                .map(|(event, _)| event.clone())
                .collect();
            events.extend(state.active.iter().map(|(event, _)| event.clone()));
            return Ok(ReplayResult::Events(events));
        }

        let oldest = state
            .overflow
            .front()
            .or_else(|| state.active.front())
            .map(|(event, _)| event.cursor.clone());
        let gap = oldest.filter(|cursor| cursor_seq(cursor).is_some_and(|oldest| seq < oldest));

        match gap {
            Some(oldest_retained) => Ok(ReplayResult::Gap(StreamGap {
                requested: last_event_id.to_owned(),
                oldest_retained,
            })),
            None => Err(ReplayError::CursorNotFound(last_event_id.to_owned())),
        }
    }

    /// Number of events still available for replay from the active window.
    #[must_use]
    pub fn active_len(&self) -> usize {
        self.streams.values().map(|state| state.active.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn fixed_clock() -> (Arc<AtomicI64>, impl Fn() -> DateTime<Utc>) {
        let tick = Arc::new(AtomicI64::new(0));
        let clock_tick = Arc::clone(&tick);
        let clock = move || {
            DateTime::<Utc>::UNIX_EPOCH
                .checked_add_signed(TimeDelta::seconds(clock_tick.load(Ordering::SeqCst)))
                .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        };
        (tick, clock)
    }

    #[test]
    fn retract_and_redact_serialize_as_tagged_snake_case_frames() {
        let retract = serde_json::to_value(StreamEventKind::Retract {
            reason_code: "org_policy".to_owned(),
            slot: 0,
        })
        .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            retract,
            serde_json::json!({"kind": "retract", "reason_code": "org_policy", "slot": 0})
        );

        let redact = serde_json::to_value(StreamEventKind::Redact {
            start: 8,
            end: 24,
            label: "EMAIL".to_owned(),
            slot: 0,
        })
        .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            redact,
            serde_json::json!({"kind": "redact", "start": 8, "end": 24, "label": "EMAIL", "slot": 0})
        );

        let decoded: StreamEventKind =
            serde_json::from_value(retract).unwrap_or(StreamEventKind::Heartbeat);
        assert!(matches!(
            decoded,
            StreamEventKind::Retract { ref reason_code, slot: 0 } if reason_code == "org_policy"
        ));
    }

    #[test]
    fn route_frame_names_the_agent_and_its_rule() {
        let agent = AgentId::new();
        let route = serde_json::to_value(StreamEventKind::Route {
            agent_id: agent,
            agent_name: "Contract reviewer".to_owned(),
            step: "decided".to_owned(),
            alternate_agent_id: None,
        })
        .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            route,
            serde_json::json!({
                "kind": "route",
                "agent_id": agent.to_string(),
                "agent_name": "Contract reviewer",
                "step": "decided",
                "alternate_agent_id": null,
            })
        );
    }

    #[test]
    fn run_started_carries_prompt_revs_only_when_present() {
        let bare = serde_json::to_value(StreamEventKind::RunStarted { prompt_revs: None })
            .unwrap_or(serde_json::Value::Null);
        assert_eq!(bare, serde_json::json!({"kind": "run_started"}));
        let carrying = serde_json::to_value(StreamEventKind::RunStarted {
            prompt_revs: Some("just_chat@1".to_owned()),
        })
        .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            carrying,
            serde_json::json!({"kind": "run_started", "prompt_revs": "just_chat@1"})
        );
        // A pre-registry frame without the field still decodes.
        let decoded: Result<StreamEventKind, _> =
            serde_json::from_value(serde_json::json!({"kind": "run_started"}));
        assert!(matches!(
            decoded,
            Ok(StreamEventKind::RunStarted { prompt_revs: None })
        ));
    }

    #[test]
    fn terminal_frames_name_the_stored_messages() {
        let (user, assistant) = (MessageId::new(), MessageId::new());
        let wire = |kind: StreamEventKind| {
            assert!(kind.is_terminal());
            serde_json::to_value(kind).unwrap_or(serde_json::Value::Null)
        };
        assert_eq!(
            wire(StreamEventKind::RunCompleted {
                user_message_id: Some(user),
                assistant_message_id: Some(assistant),
            }),
            serde_json::json!({
                "kind": "run_completed",
                "user_message_id": user.to_string(),
                "assistant_message_id": assistant.to_string(),
            })
        );
        assert_eq!(
            wire(StreamEventKind::completed_without_messages()),
            serde_json::json!({"kind": "run_completed"}),
            "a preview run keeps the frame it had"
        );
        assert_eq!(
            wire(StreamEventKind::RunCancelled {
                user_message_id: Some(user),
                assistant_message_id: None,
            }),
            serde_json::json!({
                "kind": "run_cancelled",
                "user_message_id": user.to_string(),
                "assistant_message_id": null,
            })
        );
        assert!(!StreamEventKind::Heartbeat.is_terminal());
    }

    #[test]
    fn run_truncated_is_terminal_and_distinct_from_completed_and_failed() {
        let (user, assistant) = (MessageId::new(), MessageId::new());
        let kind = StreamEventKind::RunTruncated {
            user_message_id: Some(user),
            assistant_message_id: Some(assistant),
        };
        assert!(kind.is_terminal());
        assert_eq!(
            serde_json::to_value(&kind).unwrap_or(serde_json::Value::Null),
            serde_json::json!({
                "kind": "run_truncated",
                "user_message_id": user.to_string(),
                "assistant_message_id": assistant.to_string(),
            })
        );
        assert_eq!(
            serde_json::to_value(StreamEventKind::RunTruncated {
                user_message_id: None,
                assistant_message_id: None,
            })
            .unwrap_or(serde_json::Value::Null),
            serde_json::json!({"kind": "run_truncated"})
        );
    }

    #[test]
    fn cursor_has_run_id_and_sequence() {
        let (_, clock) = fixed_clock();
        let mut log = InMemoryStreamLog::with_clock(4, Duration::from_secs(60), clock);
        let run = RunId::new();
        let first = log.append(run, StreamEventKind::RunStarted { prompt_revs: None });
        let second = log.append(run, StreamEventKind::Heartbeat);
        assert!(first.cursor.starts_with(&run.to_string()));
        assert_eq!(cursor_seq(&first.cursor), Some(0));
        assert_eq!(cursor_seq(&second.cursor), Some(1));
    }

    #[test]
    fn trimmed_cursor_becomes_gap_after_grace() {
        let (tick, clock) = fixed_clock();
        let mut log = InMemoryStreamLog::with_clock(2, Duration::from_secs(60), clock);
        let run = RunId::new();
        let first = log.append(run, StreamEventKind::RunStarted { prompt_revs: None });
        for _ in 0..4 {
            log.append(run, StreamEventKind::Heartbeat);
        }
        assert!(
            matches!(
                log.replay_after(&first.cursor),
                Ok(ReplayResult::Events(ref events)) if events.len() == 4
            ),
            "expected four replayed events inside the grace window"
        );

        tick.store(200, Ordering::SeqCst);
        log.append(run, StreamEventKind::completed_without_messages());
        assert!(
            matches!(log.replay_after(&first.cursor), Ok(ReplayResult::Gap(_))),
            "expected a stream gap once the grace window expired"
        );
    }
}
