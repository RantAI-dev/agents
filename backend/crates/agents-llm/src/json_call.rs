//! Structured-output request/response types for bounded JSON side calls.
//!
//! Kept apart from the streaming transport in `client`: a side call's contract is "one request, a
//! parsed value and its usage", while a chat stream owes the caller ordered deltas.

use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;

use crate::TokenUsage;
use crate::client::LlmError;
use crate::deadlines::StreamDeadlines;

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
