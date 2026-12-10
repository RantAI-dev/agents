//! Provider-family labels recorded on usage rows.
//!
//! The label names the billing/transport family, not the wire format: a TokenHub endpoint can be
//! OpenAI-compatible while billing as `tokenhub`. Every call site reads it from here so a new
//! gateway is added once.

/// Maps a provider base URL to the `usage_events.provider_family` label.
#[must_use]
pub fn detect_provider_family(base_url: &str) -> &'static str {
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("tencentcloudmaas.") || lower.contains("tencentmaas.") {
        "tokenhub"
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
}
