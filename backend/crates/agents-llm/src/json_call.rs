//! Bounded side calls (JSON or a short text) and their request/response types.
//!
//! Kept apart from the streaming transport in `client`: a side call's contract is "one request, a
//! parsed value and its usage", while a chat stream owes the caller ordered deltas.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use thiserror::Error;
use tracing::{instrument, warn};

use crate::TokenUsage;
use crate::cancel::Cancel;
use crate::client::{LlmClient, LlmDelta, LlmError, LlmRequest, WireFormat};
use crate::deadlines::StreamDeadlines;
use crate::json_repair::parse_json_response;
use crate::wire::estimated_usage_for;

/// Side calls must never share the 120 s streaming budget: a 1.2 s total is the decision engine's
/// contract, and the first-token half of it bounds a provider that accepts but never answers.
pub const DEFAULT_JSON_FIRST_TOKEN_TIMEOUT: Duration = Duration::from_millis(800);
pub const DEFAULT_JSON_TOTAL_DEADLINE: Duration = Duration::from_millis(1200);
/// One attempt plus the two degraded fallbacks providers may need (`json_schema` → `json_object`
/// → prompt-only JSON). Bounded so a provider that rejects every form cannot loop.
pub const JSON_CALL_ATTEMPTS: u8 = 3;

/// OpenAI-compatible structured-output request. `None` on `LlmRequest` leaves the body exactly
/// as it was before response formats existed.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonResponseFormat {
    /// `{"type":"json_object"}`: valid JSON is guaranteed, the shape is not.
    JsonObject,
    /// `{"type":"json_schema", …}`: the provider enforces the schema when it supports it.
    JsonSchema {
        name: String,
        schema: Value,
        strict: bool,
    },
}

impl JsonResponseFormat {
    /// A strict `json_schema` request; `strict` is what OpenAI-compatible providers check.
    #[must_use]
    pub fn schema(name: impl Into<String>, schema: Value) -> Self {
        Self::JsonSchema {
            name: name.into(),
            schema,
            strict: true,
        }
    }

    pub(crate) fn to_body_value(&self) -> Value {
        match self {
            Self::JsonObject => json!({ "type": "json_object" }),
            Self::JsonSchema {
                name,
                schema,
                strict,
            } => json!({
                "type": "json_schema",
                "json_schema": {
                    "name": name,
                    "schema": schema,
                    "strict": strict,
                },
            }),
        }
    }
}

/// Deadlines for one completion, applied to the whole fallback chain so a tight decision budget is
/// never multiplied by the number of provider attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonCallLimits {
    pub first_token_timeout: Duration,
    pub overall_deadline: Duration,
}

impl Default for JsonCallLimits {
    fn default() -> Self {
        Self {
            first_token_timeout: DEFAULT_JSON_FIRST_TOKEN_TIMEOUT,
            overall_deadline: DEFAULT_JSON_TOTAL_DEADLINE,
        }
    }
}

impl JsonCallLimits {
    #[must_use]
    pub const fn new(first_token_timeout: Duration, overall_deadline: Duration) -> Self {
        Self {
            first_token_timeout,
            overall_deadline,
        }
    }

    /// Reuses a streaming budget for a call that is not a decision: same phases, but the caller's
    /// own total. Used by side calls whose output is longer than a routing verdict.
    #[must_use]
    pub const fn from_deadlines(deadlines: StreamDeadlines) -> Self {
        Self {
            first_token_timeout: deadlines.first_token_timeout,
            overall_deadline: deadlines.overall_run_deadline,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonCompletion {
    /// Parsed, repaired JSON. Callers validate the shape themselves.
    pub value: Value,
    pub usage: TokenUsage,
}

/// One bounded text completion and what it cost (`LlmClient::complete_text`).
#[derive(Debug, Clone, PartialEq)]
pub struct TextCompletion {
    /// The streamed content, concatenated in order. Callers parse it.
    pub text: String,
    pub usage: TokenUsage,
}

/// Typed failure of a side call. Messages are fixed text: an upstream body or a driver string is
/// never surfaced, it stays in the log line that recorded the attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum JsonCallError {
    #[error("side call deadline exceeded")]
    Timeout,
    #[error("provider returned status {status}")]
    Http { status: u16 },
    #[error("provider transport failure")]
    Transport,
    #[error("provider response was not valid JSON")]
    Parse,
    /// The provider completed the call, but the model declined to answer.
    #[error("model refused the request")]
    Refused,
    /// The provider stopped at the output limit, so the answer is incomplete.
    #[error("model stopped at the output token limit")]
    Truncated,
    #[error("side call was cancelled")]
    Cancelled,
}

impl JsonCallError {
    pub(crate) fn from_stream(error: LlmError) -> Self {
        match error {
            LlmError::RateLimited => Self::Http { status: 429 },
            LlmError::UpstreamStatus(status) => Self::Http { status },
            LlmError::CircuitOpen | LlmError::Egress | LlmError::Transport => Self::Transport,
            LlmError::ConnectionDeadline
            | LlmError::FirstTokenDeadline
            | LlmError::IdleDeadline
            | LlmError::OverallDeadline => Self::Timeout,
            LlmError::Cancelled => Self::Cancelled,
            LlmError::Refused => Self::Refused,
            LlmError::MaxTokens => Self::Truncated,
            LlmError::InvalidResponse | LlmError::StreamTruncated | LlmError::ProviderError => {
                Self::Parse
            }
        }
    }

    /// A 4xx is only worth a fallback when the provider refused the format, not the whole request.
    pub(crate) const fn is_format_rejection(self) -> bool {
        matches!(self, Self::Http { status } if status >= 400 && status < 500)
    }
}

/// The next weaker JSON mode, or `None` when the request was already prompt-only.
pub(crate) fn degrade_response_format(
    format: &Option<JsonResponseFormat>,
) -> Option<Option<JsonResponseFormat>> {
    match format {
        Some(JsonResponseFormat::JsonSchema { .. }) => Some(Some(JsonResponseFormat::JsonObject)),
        Some(JsonResponseFormat::JsonObject) => Some(None),
        None => None,
    }
}

impl LlmClient {
    /// Runs one bounded, non-interactive completion and returns the parsed JSON plus token usage.
    ///
    /// The stream is drained, never surfaced: side calls only need the verdict. When the provider
    /// rejects the requested `response_format` with a 4xx, the call degrades once to
    /// `json_object` and once to prompt-only JSON, all inside the same total deadline. Parsing is
    /// strict first and then the shared extract-and-repair path.
    ///
    /// # Errors
    /// Returns [`JsonCallError::Timeout`] when a deadline expires, [`JsonCallError::Http`] for a
    /// provider status, [`JsonCallError::Transport`] for a network or policy failure,
    /// [`JsonCallError::Parse`] when no JSON can be recovered, and [`JsonCallError::Cancelled`]
    /// when cancellation wins.
    #[instrument(skip_all, fields(provider = %request.provider, model = %request.model))]
    pub async fn complete_json(
        &self,
        request: &LlmRequest,
        limits: JsonCallLimits,
    ) -> Result<JsonCompletion, JsonCallError> {
        let started = Instant::now();
        let mut format = request.response_format.clone();
        let mut attempts: u8 = 0;
        loop {
            attempts = attempts.saturating_add(1);
            let remaining = limits.overall_deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(JsonCallError::Timeout);
            }
            let deadline = StreamDeadlines {
                first_token_timeout: limits.first_token_timeout.min(remaining),
                inter_chunk_idle_timeout: self.deadlines.inter_chunk_idle_timeout.min(remaining),
                overall_run_deadline: remaining,
                ..self.deadlines
            };
            let mut attempt_request = request.clone();
            attempt_request.response_format = format.clone();
            let mut stream = self
                .with_deadlines(deadline)
                .stream(attempt_request, Cancel::never());

            let mut text = String::new();
            let mut usage = None;
            let mut failure = None;
            while let Some(delta) = stream.next_delta().await {
                match delta {
                    Ok(LlmDelta::Text(part)) => text.push_str(&part),
                    Ok(LlmDelta::Usage(reported)) => usage = Some(reported),
                    Ok(LlmDelta::Done) => break,
                    Ok(LlmDelta::ToolCallDelta(_)) => {}
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }

            if let Some(error) = failure {
                let mapped = JsonCallError::from_stream(error);
                let rejected_format =
                    mapped.is_format_rejection() && stream.rejection_mentions_response_format();
                if rejected_format
                    && attempts < JSON_CALL_ATTEMPTS
                    && let Some(degraded) = degrade_response_format(&format)
                {
                    warn!(
                        attempts,
                        "provider rejected the response format; retrying a simpler JSON mode"
                    );
                    // Anthropic has no `json_object` mode, so the schema degrades straight to
                    // prompt-only JSON instead of sending an empty middle attempt.
                    let anthropic_object_mode = request.wire_format
                        == WireFormat::AnthropicMessages
                        && matches!(degraded, Some(JsonResponseFormat::JsonObject));
                    format = if anthropic_object_mode {
                        None
                    } else {
                        degraded
                    };
                    continue;
                }
                warn!(error = ?mapped, attempts, "side JSON call failed");
                return Err(mapped);
            }

            let Some(value) = parse_json_response(&text) else {
                warn!(
                    attempts,
                    bytes = text.len(),
                    "side JSON call returned no parseable JSON"
                );
                return Err(JsonCallError::Parse);
            };
            let usage = usage.unwrap_or_else(|| estimated_usage_for(&request.messages, &text, ""));
            return Ok(JsonCompletion { value, usage });
        }
    }

    /// Runs one bounded completion and returns its text plus token usage.
    ///
    /// This is the non-JSON sibling of [`Self::complete_json`], for side calls whose contract is a
    /// short piece of text rather than a document (a safety model's `Safety: …` verdict). It makes
    /// exactly one attempt: there is no response-format fallback to degrade through.
    ///
    /// # Errors
    /// Returns [`JsonCallError::Timeout`] when either deadline expires, [`JsonCallError::Http`] for
    /// a provider status, [`JsonCallError::Transport`] for a network or egress failure,
    /// [`JsonCallError::Parse`] when the stream ends without its done sentinel, and
    /// [`JsonCallError::Cancelled`] when cancellation wins.
    #[instrument(skip_all, fields(provider = %request.provider, model = %request.model))]
    pub async fn complete_text(
        &self,
        request: &LlmRequest,
        limits: JsonCallLimits,
    ) -> Result<TextCompletion, JsonCallError> {
        let remaining = limits.overall_deadline;
        if remaining.is_zero() {
            return Err(JsonCallError::Timeout);
        }
        let deadline = StreamDeadlines {
            first_token_timeout: limits.first_token_timeout.min(remaining),
            inter_chunk_idle_timeout: self.deadlines.inter_chunk_idle_timeout.min(remaining),
            overall_run_deadline: remaining,
            ..self.deadlines
        };
        let mut stream = self
            .with_deadlines(deadline)
            .stream(request.clone(), Cancel::never());

        let mut text = String::new();
        let mut usage = None;
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => text.push_str(&part),
                Ok(LlmDelta::Usage(reported)) => usage = Some(reported),
                Ok(LlmDelta::Done) => break,
                Ok(LlmDelta::ToolCallDelta(_)) => {}
                // A verdict comes first; a safety model that rambles on after it still gave one.
                Err(LlmError::MaxTokens) => break,
                Err(error) => {
                    let mapped = JsonCallError::from_stream(error);
                    warn!(error = ?mapped, "side text call failed");
                    return Err(mapped);
                }
            }
        }
        let usage = usage.unwrap_or_else(|| estimated_usage_for(&request.messages, &text, ""));
        Ok(TextCompletion { text, usage })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_chain_degrades_once_per_mode() {
        let schema = Some(JsonResponseFormat::schema("s", serde_json::json!({})));
        let object = degrade_response_format(&schema).unwrap_or(None);
        assert_eq!(object, Some(JsonResponseFormat::JsonObject));
        assert_eq!(degrade_response_format(&object), Some(None));
        assert_eq!(degrade_response_format(&None), None);
    }
}
