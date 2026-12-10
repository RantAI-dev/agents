//! Wire-level helpers shared by the provider transports: endpoint joins, usage decoding and the
//! character-based usage estimate used when a provider reports nothing.

use serde_json::Value;
use url::Url;

use crate::client::LlmError;
use crate::{TokenUsage, UsageSource};

pub(crate) fn chat_completions_url(base: &Url) -> Result<Url, LlmError> {
    let mut url = base.clone();
    let mut path = url.path().to_owned();
    if !path.ends_with('/') {
        path.push('/');
    }
    url.set_path(&path);
    url.join("chat/completions")
        .map_err(|_| LlmError::InvalidResponse)
}

pub(crate) fn as_u64(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

pub(crate) fn parse_usage(value: &Value) -> TokenUsage {
    let input = value
        .get("prompt_tokens")
        .or_else(|| value.get("input_tokens"));
    let output = value
        .get("completion_tokens")
        .or_else(|| value.get("output_tokens"));
    let cached = value
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .or_else(|| value.get("cache_read_input_tokens"));
    let reasoning = value
        .get("completion_tokens_details")
        .and_then(|details| details.get("reasoning_tokens"))
        .or_else(|| value.get("reasoning_tokens"));
    TokenUsage {
        input_tokens: as_u64(input),
        cache_read_tokens: as_u64(cached),
        cache_write_tokens: as_u64(value.get("cache_creation_input_tokens")),
        output_tokens: as_u64(output),
        reasoning_tokens: as_u64(reasoning),
        source: UsageSource::Provider,
    }
}

pub(crate) fn estimated_usage_for(messages: &[Value], text: &str, tool_args: &str) -> TokenUsage {
    let serialized = serde_json::to_string(messages).unwrap_or_default();
    TokenUsage {
        input_tokens: estimate_tokens(&serialized),
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: estimate_tokens(text).saturating_add(estimate_tokens(tool_args)),
        reasoning_tokens: 0,
        source: UsageSource::Estimated,
    }
}

/// Four characters per token is the standard character-based fallback estimate.
fn estimate_tokens(text: &str) -> u64 {
    let chars = u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
    chars.saturating_add(3) / 4
}

/// Keeps provider error bodies out of user-facing errors; only a bounded excerpt is logged.
pub(crate) async fn drain_error_body(mut response: reqwest::Response, limit: usize) -> String {
    let mut body = Vec::new();
    while body.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let room = limit.saturating_sub(body.len());
                let take = chunk.len().min(room);
                body.extend_from_slice(chunk.get(..take).unwrap_or(&[]));
            }
            Ok(None) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&body).chars().take(512).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimated_usage_is_character_based() {
        let usage = estimated_usage_for(&[], "abcdefgh", "");
        assert_eq!(usage.input_tokens, 1);
        assert_eq!(usage.output_tokens, 2);
        assert_eq!(usage.source, UsageSource::Estimated);
    }
}
