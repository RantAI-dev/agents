//! Model selection and reply generation for workspace chat.

use agents_egress::EgressPolicy;
use agents_kernel::ApiError;
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use serde_json::json;

use super::common::internal;
use crate::AppState;

/// Only literal loopback destinations are operator-explicit test/dev stubs. Every other base URL
/// goes through the DNS-pinning private-address refusal in `agents-egress`.
fn is_loopback_base_url(base_url: &str) -> bool {
    let authority = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .unwrap_or(base_url);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Resolves semantic UI model aliases (`just-chat`, `knowledge-chat`, `auto`, `nano`,
/// `swift`/`fast`, `prime`) to concrete TokenHub model IDs while passing explicit catalog IDs
/// straight through.
pub(super) fn resolve_model_id(state: &AppState, requested: Option<&str>) -> String {
    let raw = requested.map(str::trim).filter(|s| !s.is_empty());
    match raw {
        None | Some("auto") => state.llm_default_model.to_string(),
        Some("just-chat") => std::env::var("RANTAI_LLM_JUST_CHAT_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| state.llm_default_model.to_string()),
        Some("knowledge-chat") => std::env::var("RANTAI_LLM_KNOWLEDGE_CHAT_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("RANTAI_LLM_SWIFT_MODEL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "deepseek-v4.1-flash-1017".to_owned()),
        Some("nano") => std::env::var("RANTAI_LLM_NANO_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hy4-flash".to_owned()),
        Some("swift" | "fast") => std::env::var("RANTAI_LLM_SWIFT_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("RANTAI_LLM_FAST_MODEL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "deepseek-v4.1-flash-1017".to_owned()),
        Some("prime") => std::env::var("RANTAI_LLM_PRIME_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hy4".to_owned()),
        Some(explicit) => explicit.to_owned(),
    }
}

fn detect_provider_family(base_url: &str) -> &'static str {
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("tencentcloudmaas.") || lower.contains("tencentmaas.") {
        "tokenhub"
    } else {
        "openai-compatible"
    }
}

/// Streams an OpenAI-compatible reply, aggregating text deltas and provider token usage. With no
/// base URL configured the deterministic echo path is preserved for local contract tests.
pub(super) async fn generate_reply(
    state: &AppState,
    content: &str,
    model: &str,
    system_prompt: &str,
    has_citations: bool,
) -> Result<(String, u64, u64, &'static str), ApiError> {
    let Some(base_url) = state.llm_base_url.as_deref() else {
        let marker = if has_citations { " [1]" } else { "" };
        return Ok((format!("Echo: {content}{marker}"), 0, 0, "local"));
    };
    let provider_family = detect_provider_family(base_url);
    let mut builder = LlmClient::builder().deadlines(state.llm_deadlines);
    if is_loopback_base_url(base_url) {
        // Explicit loopback stub for local dev / integration tests only; public destinations stay pinned.
        builder = builder.allow_loopback_for_tests();
    } else {
        builder = builder.egress_policy(EgressPolicy::default());
    }
    let client = builder.build();
    let mut request = LlmRequest::new(
        provider_family,
        model,
        base_url,
        state.llm_api_key.as_deref().unwrap_or(""),
    );
    if !system_prompt.is_empty() {
        request
            .messages
            .push(json!({"role": "system", "content": system_prompt}));
    }
    request
        .messages
        .push(json!({"role": "user", "content": content}));
    let mut stream = client.stream(request, Cancel::never());
    let mut text = String::new();
    let mut input_tokens = 0;
    let mut output_tokens = 0;
    while let Some(delta) = stream.next_delta().await {
        match delta {
            Ok(LlmDelta::Done) => break,
            Ok(LlmDelta::Text(part)) => text.push_str(&part),
            Ok(LlmDelta::Usage(usage)) => {
                input_tokens = usage.input_tokens;
                output_tokens = usage.output_tokens;
            }
            Ok(LlmDelta::ToolCallDelta(_)) => {}
            Err(_) => return Err(internal()),
        }
    }
    Ok((text, input_tokens, output_tokens, provider_family))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{detect_provider_family, resolve_model_id};
    use crate::AppState;

    #[test]
    fn tokenhub_provider_detection_and_model_aliases_resolve_cleanly() {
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

        let state = AppState {
            llm_default_model: Arc::from("hy4-flash"),
            ..AppState::default()
        };
        assert_eq!(resolve_model_id(&state, None), "hy4-flash");
        assert_eq!(resolve_model_id(&state, Some("auto")), "hy4-flash");
        assert_eq!(resolve_model_id(&state, Some("just-chat")), "hy4-flash");
        assert_eq!(
            resolve_model_id(&state, Some("knowledge-chat")),
            "deepseek-v4.1-flash-1017"
        );
        assert_eq!(resolve_model_id(&state, Some("nano")), "hy4-flash");
        assert_eq!(
            resolve_model_id(&state, Some("swift")),
            "deepseek-v4.1-flash-1017"
        );
        assert_eq!(resolve_model_id(&state, Some("prime")), "hy4");
        for explicit in [
            "mimo-v2.6-pro",
            "kimi-k3.1-pro",
            "glm-5.3",
            "glm-5.3-flash",
            "minimax-m3.1-flash",
            "minimax-m3",
        ] {
            assert_eq!(resolve_model_id(&state, Some(explicit)), explicit);
        }
    }
}
