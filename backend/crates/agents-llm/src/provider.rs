//! Provider-family labels recorded on usage rows.
//!
//! The label names the billing/transport family, not the wire format: a TokenHub endpoint can be
//! OpenAI-compatible while billing as `tokenhub`. Every call site reads it from here so a new
//! gateway is added once.

use crate::client::LlmRequest;

/// TokenHub models that reason by default and accept `thinking: disabled`, checked against the live
/// gateway. Others (GLM 5.x, MiniMax) reject the field with a 400, so they are never sent it.
const TOKENHUB_OPTIONAL_THINKING: [&str; 4] =
    ["hy4", "deepseek-v4.1-flash", "kimi-k3.1-pro", "step-5"];

impl LlmRequest {
    /// Skips the reasoning pass where the provider allows it, and changes nothing elsewhere. A
    /// routing verdict has to fit a 1.2 s budget, which `hy4-flash` overruns while it reasons.
    #[must_use]
    pub fn without_thinking(mut self) -> Self {
        self.skip_thinking = detect_provider_family(&self.base_url) == "tokenhub"
            && TOKENHUB_OPTIONAL_THINKING
                .iter()
                .any(|prefix| self.model.starts_with(prefix));
        self
    }
}

/// Maps a provider base URL to the `usage_events.provider_family` label.
#[must_use]
pub fn detect_provider_family(base_url: &str) -> &'static str {
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("tencentcloudmaas.") || lower.contains("tencentmaas.") {
        "tokenhub"
    } else if lower.contains("anthropic.com") {
        "anthropic"
    } else {
        "openai-compatible"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenhub_hosts_are_recognised() {
        assert_eq!(
            detect_provider_family("https://tokenhub-intl.tencentcloudmaas.com/v1"),
            "tokenhub"
        );
        assert_eq!(
            detect_provider_family("https://tokenhub.tencentmaas.com/v1"),
            "tokenhub"
        );
        assert_eq!(
            detect_provider_family("https://api.openai.com/v1"),
            "openai-compatible"
        );
    }

    #[test]
    fn thinking_is_skipped_only_where_the_gateway_accepts_it() {
        let thinking = |model: &str, base: &str| {
            LlmRequest::new("p", model, base, "k")
                .without_thinking()
                .body()
                .get("thinking")
                .cloned()
        };
        let tokenhub = "https://tokenhub-intl.tencentcloudmaas.com/v1";
        assert_eq!(
            thinking("hy4-flash", tokenhub),
            Some(serde_json::json!({"type": "disabled"}))
        );
        assert_eq!(thinking("glm-5.4", tokenhub), None);
        assert_eq!(thinking("hy4-flash", "https://api.openai.com/v1"), None);
    }

    #[test]
    fn anthropic_hosts_are_their_own_family() {
        assert_eq!(
            detect_provider_family("https://api.anthropic.com/v1"),
            "anthropic"
        );
        // The wire-format label is not a cache key anywhere, but it must stay stable per host.
        assert_eq!(
            detect_provider_family("https://API.ANTHROPIC.COM"),
            "anthropic"
        );
        assert_eq!(
            detect_provider_family("https://proxy.example.test/v1"),
            "openai-compatible"
        );
    }
}
