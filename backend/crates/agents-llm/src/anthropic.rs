//! Anthropic Messages wire format: request assembly and streaming event decoding.
//!
//! The rest of the platform speaks the OpenAI chat-completions shape (`messages`, `tools`,
//! `response_format`, `image_url` parts). This module converts that canonical request into
//! `POST /v1/messages` and decodes the Anthropic SSE vocabulary back into the same [`LlmDelta`]
//! stream, so no caller branches on the provider.
//!
//! Two rules are structural rather than configurable:
//!
//! - Sampling knobs are never sent. Current Claude models reject `temperature`, `top_p` and
//!   `top_k`, and `thinking: {type: "disabled"}` is rejected too.
//! - `tool_choice` is omitted: the auto default is the only choice current Claude models accept.
//!
//! [`LlmDelta`]: crate::client::LlmDelta

use serde_json::{Map, Value, json};
use url::Url;

use crate::TokenUsage;
use crate::UsageSource;
use crate::client::{LlmError, LlmRequest};

/// The version pin Anthropic requires on every Messages request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Upper bound on generated tokens when the caller does not set one. `max_tokens` is mandatory
/// for Anthropic, unlike OpenAI where omitting it means the provider default.
pub const DEFAULT_MAX_TOKENS: u32 = 8192;

/// Which provider wire protocol a request uses.
///
/// Resolution order: `RANTAI_LLM_API_FORMAT` (`openai` or `anthropic`) when it names one of the
/// two, else the host — Anthropic's own API host is Messages, everything else is OpenAI-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireFormat {
    #[default]
    OpenAiChat,
    AnthropicMessages,
}

impl WireFormat {
    /// Resolves the format from the process environment and the destination host.
    #[must_use]
    pub fn resolve(base_url: &str) -> Self {
        Self::from_override(
            std::env::var("RANTAI_LLM_API_FORMAT").ok().as_deref(),
            base_url,
        )
    }

    /// The pure half of [`Self::resolve`], so tests never touch process state.
    #[must_use]
    pub fn from_override(raw_override: Option<&str>, base_url: &str) -> Self {
        match raw_override.map(|raw| raw.trim().to_ascii_lowercase()) {
            Some(value) if value == "anthropic" => Self::AnthropicMessages,
            Some(value) if value == "openai" => Self::OpenAiChat,
            _ if is_anthropic_host(base_url) => Self::AnthropicMessages,
            _ => Self::OpenAiChat,
        }
    }
}

fn is_anthropic_host(base_url: &str) -> bool {
    let host = Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    match host {
        Some(host) => host == "api.anthropic.com" || host.ends_with(".api.anthropic.com"),
        // Unparseable URLs fall back to the literal suffix so a proxy string still routes.
        None => base_url
            .to_ascii_lowercase()
            .contains("://api.anthropic.com"),
    }
}

/// Builds the `POST /v1/messages` body from the canonical OpenAI-shaped request.
pub(crate) fn build_body(request: &LlmRequest) -> Value {
    let mut system: Vec<String> = Vec::new();
    let mut messages: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
        {
            "system" | "developer" => {
                system.extend(text_pieces(message.get("content")));
            }
            "user" => push_blocks(&mut messages, "user", user_blocks(message.get("content"))),
            "assistant" => push_blocks(&mut messages, "assistant", assistant_blocks(message)),
            "tool" => push_blocks(&mut messages, "user", tool_result_blocks(message)),
            _ => {}
        }
    }

    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "messages": messages,
        "stream": true,
    });
    let Some(object) = body.as_object_mut() else {
        return body;
    };
    if !system.is_empty() {
        object.insert("system".to_owned(), Value::String(system.join("\n\n")));
    }
    if !request.tools.is_empty() {
        object.insert(
            "tools".to_owned(),
            Value::Array(request.tools.iter().map(tool_definition).collect()),
        );
    }
    // Anthropic has no `json_object` mode; prompt-only JSON is the degraded form and the shared
    // extract-and-repair path already handles it.
    if let Some(crate::json_call::JsonResponseFormat::JsonSchema { schema, .. }) =
        &request.response_format
    {
        object.insert(
            "output_config".to_owned(),
            json!({ "format": { "type": "json_schema", "schema": schema } }),
        );
    }
    body
}

/// The Messages endpoint for a configured base URL, accepting it with or without `/v1`.
pub(crate) fn messages_url(base: &Url) -> Result<Url, LlmError> {
    let mut url = base.clone();
    let trimmed = url.path().trim_end_matches('/');
    let path = if trimmed.is_empty() || trimmed == "/v1" {
        "/v1/messages".to_owned()
    } else if trimmed.ends_with("/messages") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/v1/messages")
    };
    url.set_path(&path);
    Ok(url)
}

fn text_pieces(content: Option<&Value>) -> Vec<String> {
    match content {
        Some(Value::String(text)) if !text.is_empty() => vec![text.clone()],
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn push_blocks(messages: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        existing.extend(blocks);
        return;
    }
    messages.push(json!({ "role": role, "content": blocks }));
}

fn user_blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        Some(Value::String(text)) if !text.is_empty() => {
            vec![json!({ "type": "text", "text": text })]
        }
        Some(Value::Array(parts)) => parts.iter().filter_map(content_part).collect(),
        Some(Value::String(_)) | None => Vec::new(),
        Some(other) => vec![json!({ "type": "text", "text": other.to_string() })],
    }
}

fn content_part(part: &Value) -> Option<Value> {
    match part.get("type").and_then(Value::as_str) {
        Some("text") => part
            .get("text")
            .and_then(Value::as_str)
            .map(|text| json!({ "type": "text", "text": text })),
        Some("image_url") => part
            .pointer("/image_url/url")
            .and_then(Value::as_str)
            .and_then(image_block),
        Some("image") => part
            .get("source")
            .map(|source| json!({ "type": "image", "source": source })),
        _ => part
            .get("text")
            .and_then(Value::as_str)
            .map(|text| json!({ "type": "text", "text": text })),
    }
}

/// Converts an OpenAI `image_url` value into an Anthropic image block. Data URLs travel as base64
/// bytes; any other URL uses the remote-source form Claude fetches itself.
fn image_block(url: &str) -> Option<Value> {
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, data) = rest.split_once(',')?;
        let media_type = meta.strip_suffix(";base64")?;
        if media_type.is_empty() || data.is_empty() {
            return None;
        }
        return Some(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media_type, "data": data },
        }));
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return Some(json!({
            "type": "image",
            "source": { "type": "url", "url": url },
        }));
    }
    None
}

fn assistant_blocks(message: &Value) -> Vec<Value> {
    let mut blocks: Vec<Value> = match message.get("content") {
        Some(Value::String(text)) if !text.is_empty() => {
            vec![json!({ "type": "text", "text": text })]
        }
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .filter(|text| !text.is_empty())
            .map(|text| json!({ "type": "text", "text": text }))
            .collect(),
        _ => Vec::new(),
    };
    let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
        return blocks;
    };
    for call in calls {
        let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
        let function = call.get("function");
        let name = function
            .and_then(|value| value.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let input = function
            .and_then(|value| value.get("arguments"))
            .map(tool_input)
            .unwrap_or_else(|| json!({}));
        blocks.push(json!({
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": input,
        }));
    }
    blocks
}

fn tool_input(arguments: &Value) -> Value {
    match arguments {
        Value::String(raw) => serde_json::from_str(raw).unwrap_or_else(|_| json!({})),
        other => other.clone(),
    }
}

fn tool_result_blocks(message: &Value) -> Vec<Value> {
    let Some(id) = message.get("tool_call_id").and_then(Value::as_str) else {
        return Vec::new();
    };
    let content = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    vec![json!({
        "type": "tool_result",
        "tool_use_id": id,
        "content": content,
    })]
}

fn tool_definition(tool: &Value) -> Value {
    let source = tool.get("function").unwrap_or(tool);
    let mut definition = Map::new();
    if let Some(name) = source.get("name") {
        definition.insert("name".to_owned(), name.clone());
    }
    if let Some(description) = source.get("description") {
        definition.insert("description".to_owned(), description.clone());
    }
    let schema = source
        .get("parameters")
        .or_else(|| source.get("input_schema"))
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object" }));
    definition.insert("input_schema".to_owned(), schema);
    Value::Object(definition)
}

/// The final stop reason Anthropic reports on `message_delta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    Normal,
    MaxTokens,
    Refusal,
}

impl StopReason {
    fn parse(raw: &str) -> Self {
        match raw {
            "max_tokens" => Self::MaxTokens,
            "refusal" => Self::Refusal,
            _ => Self::Normal,
        }
    }
}

/// One decoded Anthropic stream action, already mapped onto the canonical delta vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnthropicEvent {
    Text(String),
    ToolStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolArgs {
        index: usize,
        delta: String,
    },
    Stop(StopReason),
    MessageStop,
}

/// Incremental decoder for the Anthropic SSE payloads. Usage counters accumulate here because
/// `message_start` and `message_delta` split them across two events.
#[derive(Debug, Default)]
pub(crate) struct StreamState {
    saw_usage: bool,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl StreamState {
    #[must_use]
    pub(crate) fn usage(&self) -> Option<TokenUsage> {
        self.saw_usage.then_some(TokenUsage {
            input_tokens: self.input_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            output_tokens: self.output_tokens,
            reasoning_tokens: 0,
            source: UsageSource::Provider,
        })
    }

    /// Decodes one `data:` payload. `Err(())` means the provider sent a malformed frame or an
    /// error event, which the caller turns into a typed stream failure.
    pub(crate) fn handle(&mut self, payload: &str) -> Result<Vec<AnthropicEvent>, ()> {
        let value: Value = serde_json::from_str(payload).map_err(|_| ())?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind == "error" || value.get("error").is_some() {
            return Err(());
        }
        let mut events = Vec::new();
        match kind {
            "message_start" => {
                self.read_usage(value.pointer("/message/usage"));
            }
            "content_block_start" => {
                let index = index_of(&value);
                if let Some(block) = value.get("content_block")
                    && block.get("type").and_then(Value::as_str) == Some("tool_use")
                {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if !name.is_empty() {
                        events.push(AnthropicEvent::ToolStart { index, id, name });
                    }
                    if let Some(input) = block.get("input")
                        && input.as_object().is_some_and(|object| !object.is_empty())
                    {
                        events.push(AnthropicEvent::ToolArgs {
                            index,
                            delta: input.to_string(),
                        });
                    }
                }
            }
            "content_block_delta" => {
                let index = index_of(&value);
                let delta = value.get("delta");
                match delta
                    .and_then(|delta| delta.get("type"))
                    .and_then(Value::as_str)
                {
                    Some("text_delta") => {
                        if let Some(text) = delta
                            .and_then(|delta| delta.get("text"))
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            events.push(AnthropicEvent::Text(text.to_owned()));
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta
                            .and_then(|delta| delta.get("partial_json"))
                            .and_then(Value::as_str)
                            .filter(|partial| !partial.is_empty())
                        {
                            events.push(AnthropicEvent::ToolArgs {
                                index,
                                delta: partial.to_owned(),
                            });
                        }
                    }
                    // Thinking and signature deltas are model bookkeeping, never answer text.
                    Some("thinking_delta" | "signature_delta") | None => {}
                    Some(_) => {}
                }
            }
            "message_delta" => {
                self.read_usage(value.get("usage"));
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    events.push(AnthropicEvent::Stop(StopReason::parse(reason)));
                }
            }
            "message_stop" => events.push(AnthropicEvent::MessageStop),
            // `ping`, `content_block_stop` and unknown future events carry nothing to forward.
            _ => {}
        }
        Ok(events)
    }

    fn read_usage(&mut self, usage: Option<&Value>) {
        let Some(usage) = usage.and_then(Value::as_object) else {
            return;
        };
        self.saw_usage = true;
        if let Some(value) = usage.get("input_tokens").and_then(Value::as_u64) {
            self.input_tokens = value;
        }
        if let Some(value) = usage.get("output_tokens").and_then(Value::as_u64) {
            self.output_tokens = value;
        }
        if let Some(value) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.cache_read_tokens = value;
        }
        if let Some(value) = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
        {
            self.cache_write_tokens = value;
        }
    }
}

fn index_of(value: &Value) -> usize {
    value
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> LlmRequest {
        LlmRequest::new("anthropic", "claude", "http://127.0.0.1:1/v1", "k")
    }

    #[test]
    fn system_moves_to_the_top_level_and_tool_messages_become_blocks() {
        let mut request = request();
        request.messages = vec![
            json!({"role": "system", "content": "be terse"}),
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "toolu_1",
                "type": "function",
                "function": {"name": "lookup", "arguments": "{\"id\":1}"}
            }]}),
            json!({"role": "tool", "tool_call_id": "toolu_1", "content": "{\"ok\":true}"}),
        ];
        let body = build_body(&request);
        assert_eq!(body.get("system"), Some(&json!("be terse")));
        assert_eq!(body.pointer("/messages/0/role"), Some(&json!("user")));
        assert_eq!(
            body.pointer("/messages/1/content/0/type"),
            Some(&json!("tool_use"))
        );
        assert_eq!(
            body.pointer("/messages/1/content/0/input/id"),
            Some(&json!(1))
        );
        assert_eq!(
            body.pointer("/messages/2/content/0/type"),
            Some(&json!("tool_result"))
        );
        assert_eq!(
            body.pointer("/messages/2/content/0/tool_use_id"),
            Some(&json!("toolu_1"))
        );
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn tools_use_input_schema_and_json_schema_uses_output_config() {
        let mut request = request();
        request.messages = vec![json!({"role": "user", "content": "hi"})];
        request.tools = vec![json!({
            "type": "function",
            "function": {
                "name": "lookup",
                "description": "find",
                "parameters": {"type": "object", "properties": {"id": {"type": "integer"}}}
            }
        })];
        request.response_format = Some(crate::json_call::JsonResponseFormat::schema(
            "decision",
            json!({"type": "object"}),
        ));
        let body = build_body(&request);
        assert_eq!(body.pointer("/tools/0/name"), Some(&json!("lookup")));
        assert_eq!(
            body.pointer("/tools/0/input_schema/type"),
            Some(&json!("object"))
        );
        assert!(body.pointer("/tools/0/function").is_none());
        assert_eq!(
            body.pointer("/output_config/format/type"),
            Some(&json!("json_schema"))
        );
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn data_url_images_become_base64_sources() {
        let parts = user_blocks(Some(&json!([
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ])));
        assert_eq!(
            parts.get(1),
            Some(&json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}
            }))
        );
    }

    #[test]
    fn wire_format_prefers_the_override_and_defaults_on_the_host() {
        assert_eq!(
            WireFormat::from_override(Some("openai"), "https://api.anthropic.com/v1"),
            WireFormat::OpenAiChat
        );
        assert_eq!(
            WireFormat::from_override(Some("anthropic"), "https://api.openai.com/v1"),
            WireFormat::AnthropicMessages
        );
        assert_eq!(
            WireFormat::from_override(None, "https://api.anthropic.com/v1"),
            WireFormat::AnthropicMessages
        );
        assert_eq!(
            WireFormat::from_override(None, "https://api.openai.com/v1"),
            WireFormat::OpenAiChat
        );
    }

    #[test]
    fn messages_url_accepts_with_or_without_v1() -> Result<(), LlmError> {
        for base in ["https://api.anthropic.com", "https://api.anthropic.com/v1"] {
            let url = messages_url(&Url::parse(base).map_err(|_| LlmError::InvalidResponse)?)?;
            assert_eq!(url.as_str(), "https://api.anthropic.com/v1/messages");
        }
        Ok(())
    }

    #[test]
    fn thinking_deltas_are_skipped_and_tool_arguments_accumulate() -> Result<(), ()> {
        let mut state = StreamState::default();
        state.handle(
            &json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}})
                .to_string(),
        )?;
        state.handle(&json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking"}}).to_string())?;
        state.handle(&json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "secret"}}).to_string())?;
        state.handle(&json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}).to_string())?;
        state.handle(&json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "f", "input": {}}}).to_string())?;
        state.handle(&json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"a\":"}}).to_string())?;
        state.handle(&json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "1}"}}).to_string())?;
        let events = state.handle(&json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 9}}).to_string())?;
        assert!(events.contains(&AnthropicEvent::Stop(StopReason::Normal)));
        assert_eq!(
            state
                .usage()
                .map(|usage| (usage.input_tokens, usage.output_tokens)),
            Some((3, 9))
        );
        Ok(())
    }
}
