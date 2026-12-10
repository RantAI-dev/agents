//! Model selection and reply generation for workspace chat.

use agents_egress::EgressPolicy;
use agents_guard::CompiledPolicy;
use agents_llm::client::{LlmClient, LlmRequest};
use serde_json::json;

use super::chat_guard::mask_history_message;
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

/// Resolves the model for a chat turn. When multimodal vision parts (images or rendered scanned
/// PDF pages) are present and the user left model selection on an automatic/fast alias, routes to
/// the configured vision flagship (`RANTAI_LLM_VISION_MODEL`, default `hy4`).
pub(crate) fn resolve_model_for_turn(
    state: &AppState,
    requested: Option<&str>,
    has_vision: bool,
) -> String {
    let raw = requested.map(str::trim).filter(|s| !s.is_empty());
    if has_vision && matches!(raw, None | Some("auto" | "just-chat" | "nano")) {
        return std::env::var("RANTAI_LLM_VISION_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hy4".to_owned());
    }
    resolve_model_id(state, requested)
}

pub(crate) fn detect_provider_family(base_url: &str) -> &'static str {
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("tencentcloudmaas.") || lower.contains("tencentmaas.") {
        "tokenhub"
    } else {
        "openai-compatible"
    }
}

/// Builds the streaming client and OpenAI-compatible request. The message order is
/// `[system?, ...history, user]`, so every persisted turn is visible to the next model call.
/// When `vision_parts` is non-empty, encodes the user message using OpenAI multimodal `content`
/// parts (`text` + `image_url`).
/// `None` means no LLM is configured and the caller must use the deterministic echo path.
///
/// `policy` is the turn's compiled L0 policy. History turns are masked with it before they reach
/// the model: the stored messages keep what the user typed, but a later turn must not replay it.
#[allow(
    clippy::too_many_arguments,
    reason = "distinct turn inputs for OpenAI-compatible multimodal request assembly"
)]
pub(crate) fn build_llm_request(
    state: &AppState,
    content: &str,
    model: &str,
    system_prompt: &str,
    history: &[(String, String)],
    tools: &[serde_json::Value],
    vision_parts: &[serde_json::Value],
    policy: Option<&CompiledPolicy>,
) -> Option<(LlmClient, LlmRequest, &'static str)> {
    let base_url = state.llm_base_url.as_deref()?;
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
    for (role, text) in history {
        let masked = match policy {
            Some(policy) => mask_history_message(policy, role, text),
            None => text.clone(),
        };
        request
            .messages
            .push(json!({"role": role, "content": masked}));
    }
    if vision_parts.is_empty() {
        let user_text = if content.trim().is_empty() {
            "Please analyze the attached file(s)."
        } else {
            content
        };
        request
            .messages
            .push(json!({"role": "user", "content": user_text}));
    } else {
        let user_text = if content.trim().is_empty() {
            "Please analyze the attached image(s)/document(s)."
        } else {
            content
        };
        let mut parts = Vec::with_capacity(vision_parts.len().saturating_add(1));
        parts.push(json!({"type": "text", "text": user_text}));
        parts.extend(vision_parts.iter().cloned());
        request
            .messages
            .push(json!({"role": "user", "content": parts}));
    }
    if !tools.is_empty() {
        request.tools = tools.to_vec();
    }
    Some((client, request, provider_family))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::{
        build_llm_request, detect_provider_family, resolve_model_for_turn, resolve_model_id,
    };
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
        assert_eq!(resolve_model_for_turn(&state, None, true), "hy4");
        assert_eq!(resolve_model_for_turn(&state, Some("auto"), true), "hy4");
        assert_eq!(resolve_model_for_turn(&state, Some("nano"), true), "hy4");
        assert_eq!(
            resolve_model_for_turn(&state, Some("kimi-k3.1-pro"), true),
            "kimi-k3.1-pro"
        );
    }

    #[test]
    fn multimodal_vision_parts_encode_as_openai_content_array() {
        let state = AppState {
            llm_base_url: Some(Arc::from("http://127.0.0.1:9999/v1")),
            ..AppState::default()
        };
        let parts = vec![json!({
            "type": "image_url",
            "image_url": { "url": "data:image/png;base64,AAAA" }
        })];
        let built = build_llm_request(&state, "Describe this", "hy4", "", &[], &[], &parts, None);
        assert!(built.is_some());
        if let Some((_, req, _)) = built {
            let last = req.messages.last();
            assert!(last.is_some());
            if let Some(msg) = last {
                let arr = msg.get("content").and_then(serde_json::Value::as_array);
                assert_eq!(arr.map(Vec::len), Some(2));
            }
        }
    }
}
