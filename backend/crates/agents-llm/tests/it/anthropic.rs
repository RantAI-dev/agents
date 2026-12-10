//! Anthropic Messages wire-format tests: request assembly and SSE decoding against a loopback
//! stub that speaks the real event vocabulary.

use std::error::Error;
use std::time::Duration;

use agents_llm::UsageSource;
use agents_llm::client::{
    Cancel, JsonCallError, JsonCallLimits, JsonResponseFormat, LlmDelta, LlmError, LlmRequest,
    WireFormat,
};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

use super::{
    SSE_HEADERS, bind_stub, finish_chunks, request as openai_request, stub_client, write_chunk,
    write_headers,
};

type TestResult = Result<(), Box<dyn Error>>;

/// Reads one full request (head + content-length body) so the test can assert headers and body.
async fn read_wire(stream: &mut TcpStream) -> Result<String, std::io::Error> {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut content_length = 0_usize;
    loop {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buffer.get(..read).unwrap_or(&[]));
        if content_length == 0
            && let Some(head_end) = data.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(data.get(..head_end).unwrap_or(&[]));
            content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if data.len() >= head_end.saturating_add(4).saturating_add(content_length) {
                break;
            }
        }
        if content_length > 0
            && data.len()
                >= data
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .unwrap_or(0)
                    .saturating_add(4)
                    .saturating_add(content_length)
        {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn frame(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

fn parse_wire(raw: &str) -> Option<(String, Value)> {
    let (head, body) = raw.split_once("\r\n\r\n")?;
    let body: Value = serde_json::from_str(body).ok()?;
    Some((head.to_ascii_lowercase(), body))
}

fn anthropic_request(base_url: String) -> LlmRequest {
    openai_request(base_url).with_wire_format(WireFormat::AnthropicMessages)
}

fn message_start(input: u64, cache_read: u64, cache_write: u64) -> String {
    frame(
        "message_start",
        json!({
            "type": "message_start",
            "message": {
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [],
                "usage": {
                    "input_tokens": input,
                    "output_tokens": 1,
                    "cache_read_input_tokens": cache_read,
                    "cache_creation_input_tokens": cache_write
                }
            }
        }),
    )
}

fn message_delta(stop_reason: &str, output_tokens: u64) -> String {
    frame(
        "message_delta",
        json!({
            "type": "message_delta",
            "delta": {"stop_reason": stop_reason, "stop_sequence": null},
            "usage": {"output_tokens": output_tokens}
        }),
    )
}

fn message_stop() -> String {
    frame("message_stop", json!({"type": "message_stop"}))
}

fn text_block(index: u64, text: &str) -> Vec<String> {
    vec![
        frame(
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}}),
        ),
        frame(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}}),
        ),
        frame(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": index}),
        ),
    ]
}

async fn collect(stream: &mut agents_llm::client::LlmStream) -> Vec<Result<LlmDelta, LlmError>> {
    let mut deltas = Vec::new();
    while let Some(delta) = stream.next_delta().await {
        deltas.push(delta);
    }
    deltas
}

#[tokio::test]
async fn text_stream_uses_messages_headers_and_records_usage() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let raw = read_wire(&mut stream).await.unwrap_or_default();
            let sent = parse_wire(&raw);
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(11, 4, 2)).await;
            let _ = write_chunk(&mut stream, &frame("ping", json!({"type": "ping"}))).await;
            for event in text_block(0, "Hello") {
                let _ = write_chunk(&mut stream, &event).await;
            }
            let _ = write_chunk(
                &mut stream,
                &frame(
                    "content_block_delta",
                    json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": " world"}}),
                ),
            )
            .await;
            let _ = write_chunk(&mut stream, &message_delta("end_turn", 5)).await;
            let _ = write_chunk(&mut stream, &message_stop()).await;
            finish_chunks(&mut stream).await;
            // The assertion payload travels back through the join handle.
            return sent;
        }
        None
    });

    let mut request = anthropic_request(base_url);
    request
        .messages
        .insert(0, json!({"role": "system", "content": "You are helpful."}));
    let mut stream = stub_client().stream(request, Cancel::never());
    let deltas = collect(&mut stream).await;
    let sent = server.await?.ok_or("the stub was never called")?;

    let text: String = deltas
        .iter()
        .filter_map(|delta| match delta {
            Ok(LlmDelta::Text(text)) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello world");
    assert!(matches!(deltas.last(), Some(Ok(LlmDelta::Done))));
    let usage = deltas
        .iter()
        .find_map(|delta| match delta {
            Ok(LlmDelta::Usage(usage)) => Some(*usage),
            _ => None,
        })
        .ok_or("no usage was reported")?;
    assert_eq!(usage.source, UsageSource::Provider);
    assert_eq!(usage.input_tokens, 11);
    assert_eq!(usage.output_tokens, 5);
    assert_eq!(usage.cache_read_tokens, 4);
    assert_eq!(usage.cache_write_tokens, 2);

    let (head, body) = sent;
    assert!(head.starts_with("post /v1/messages "), "{head}");
    assert!(head.contains("x-api-key: test-key"), "{head}");
    assert!(head.contains("anthropic-version: 2023-06-01"), "{head}");
    assert_eq!(body.get("system"), Some(&json!("You are helpful.")));
    assert_eq!(body.pointer("/messages/0/role"), Some(&json!("user")));
    assert_eq!(body.get("stream"), Some(&json!(true)));
    assert_eq!(body.get("max_tokens"), Some(&json!(8192)));
    for forbidden in ["temperature", "top_p", "top_k", "thinking"] {
        assert!(body.get(forbidden).is_none(), "sent {forbidden}");
    }
    assert!(body.get("response_format").is_none());
    Ok(())
}

#[tokio::test]
async fn tool_use_arguments_survive_split_input_json_deltas() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let raw = read_wire(&mut stream).await.unwrap_or_default();
            let sent = parse_wire(&raw);
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(21, 0, 0)).await;
            let _ = write_chunk(
                &mut stream,
                &frame(
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": {
                            "type": "tool_use",
                            "id": "toolu_1",
                            "name": "get_weather",
                            "input": {}
                        }
                    }),
                ),
            )
            .await;
            for partial in ["{\"locat", "ion\":\"Band", "ung\"}"] {
                let _ = write_chunk(
                    &mut stream,
                    &frame(
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": {"type": "input_json_delta", "partial_json": partial}
                        }),
                    ),
                )
                .await;
            }
            let _ = write_chunk(
                &mut stream,
                &frame(
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": 0}),
                ),
            )
            .await;
            let _ = write_chunk(&mut stream, &message_delta("tool_use", 12)).await;
            let _ = write_chunk(&mut stream, &message_stop()).await;
            finish_chunks(&mut stream).await;
            return sent;
        }
        None
    });

    let mut request = anthropic_request(base_url);
    request.tools = vec![json!({
        "type": "function",
        "function": {
            "name": "get_weather",
            "description": "Weather for a city",
            "parameters": {
                "type": "object",
                "properties": {"location": {"type": "string"}},
                "required": ["location"]
            }
        }
    })];
    let mut stream = stub_client().stream(request, Cancel::never());
    let deltas = collect(&mut stream).await;
    let sent = server.await?.ok_or("the stub was never called")?;

    let mut name = String::new();
    let mut id = String::new();
    let mut arguments = String::new();
    for delta in &deltas {
        if let Ok(LlmDelta::ToolCallDelta(call)) = delta {
            if let Some(part) = &call.id {
                id = part.clone();
            }
            if let Some(part) = &call.name {
                name = part.clone();
            }
            arguments.push_str(&call.arguments_delta);
        }
    }
    assert_eq!(id, "toolu_1");
    assert_eq!(name, "get_weather");
    assert_eq!(arguments, "{\"location\":\"Bandung\"}");
    let parsed: Value = serde_json::from_str(&arguments)?;
    assert_eq!(parsed.get("location"), Some(&json!("Bandung")));

    let (_, body) = sent;
    assert_eq!(body.pointer("/tools/0/name"), Some(&json!("get_weather")));
    assert_eq!(
        body.pointer("/tools/0/input_schema/type"),
        Some(&json!("object"))
    );
    assert!(body.pointer("/tools/0/function").is_none());
    Ok(())
}

#[tokio::test]
async fn json_schema_call_sends_output_config_and_repairs_the_answer() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let raw = read_wire(&mut stream).await.unwrap_or_default();
            let sent = parse_wire(&raw);
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(31, 0, 0)).await;
            let fenced = "```json\n{\"route\": {\"switch\": true,},}\n```";
            for event in text_block(0, fenced) {
                let _ = write_chunk(&mut stream, &event).await;
            }
            let _ = write_chunk(&mut stream, &message_delta("end_turn", 9)).await;
            let _ = write_chunk(&mut stream, &message_stop()).await;
            finish_chunks(&mut stream).await;
            return sent;
        }
        None
    });

    let schema = json!({
        "type": "object",
        "properties": {"route": {"type": "object"}},
        "required": ["route"],
        "additionalProperties": false
    });
    let request = anthropic_request(base_url)
        .with_response_format(JsonResponseFormat::schema("decision", schema.clone()));
    let limits = JsonCallLimits::new(Duration::from_millis(500), Duration::from_millis(900));
    let completion = stub_client().complete_json(&request, limits).await?;
    let sent = server.await?.ok_or("the stub was never called")?;

    assert_eq!(
        completion.value.pointer("/route/switch"),
        Some(&json!(true))
    );
    assert_eq!(completion.usage.source, UsageSource::Provider);
    assert_eq!(completion.usage.input_tokens, 31);
    assert_eq!(completion.usage.output_tokens, 9);

    let (_, body) = sent;
    assert_eq!(
        body.pointer("/output_config/format/type"),
        Some(&json!("json_schema"))
    );
    assert_eq!(body.pointer("/output_config/format/schema"), Some(&schema));
    assert!(body.get("response_format").is_none());
    Ok(())
}

#[tokio::test]
async fn refusal_stop_reason_withdraws_the_chat_answer_and_leaves_json_unanswered() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_wire(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(7, 0, 0)).await;
            for event in text_block(0, "I cannot help with that.") {
                let _ = write_chunk(&mut stream, &event).await;
            }
            let _ = write_chunk(&mut stream, &message_delta("refusal", 6)).await;
            let _ = write_chunk(&mut stream, &message_stop()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(anthropic_request(base_url.clone()), Cancel::never());
    let deltas = collect(&mut stream).await;
    assert!(
        deltas
            .iter()
            .all(|delta| !matches!(delta, Ok(LlmDelta::Done))),
        "a refusal must not complete the stream"
    );
    assert_eq!(
        deltas.last().and_then(|delta| delta.as_ref().err()),
        Some(&LlmError::Refused)
    );
    let usage = deltas
        .iter()
        .find_map(|delta| match delta {
            Ok(LlmDelta::Usage(usage)) => Some(*usage),
            _ => None,
        })
        .ok_or("a refusal still costs tokens")?;
    assert_eq!(usage.output_tokens, 6);

    let limits = JsonCallLimits::new(Duration::from_millis(500), Duration::from_millis(900));
    let result = stub_client()
        .complete_json(&anthropic_request(base_url), limits)
        .await;
    server.abort();
    assert_eq!(result.err(), Some(JsonCallError::Refused));
    Ok(())
}

#[tokio::test]
async fn error_event_mid_stream_is_a_typed_provider_error() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_wire(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(5, 0, 0)).await;
            for event in text_block(0, "partial") {
                let _ = write_chunk(&mut stream, &event).await;
            }
            let _ = write_chunk(
                &mut stream,
                &frame(
                    "error",
                    json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}}),
                ),
            )
            .await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(anthropic_request(base_url), Cancel::never());
    let deltas = collect(&mut stream).await;
    server.abort();

    assert!(
        deltas
            .iter()
            .any(|delta| matches!(delta, Ok(LlmDelta::Text(text)) if text == "partial")),
        "the text before the error must be delivered"
    );
    assert_eq!(
        deltas.last().and_then(|delta| delta.as_ref().err()),
        Some(&LlmError::ProviderError)
    );
    Ok(())
}

#[tokio::test]
async fn thinking_and_signature_deltas_never_become_answer_text() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_wire(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(3, 0, 0)).await;
            let _ = write_chunk(
                &mut stream,
                &frame(
                    "content_block_start",
                    json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
                ),
            )
            .await;
            for delta in [
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "secret reasoning"}}),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig=="}}),
            ] {
                let _ = write_chunk(&mut stream, &frame("content_block_delta", delta)).await;
            }
            let _ = write_chunk(
                &mut stream,
                &frame(
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": 0}),
                ),
            )
            .await;
            for event in text_block(1, "Visible") {
                let _ = write_chunk(&mut stream, &event).await;
            }
            let _ = write_chunk(&mut stream, &message_delta("end_turn", 4)).await;
            let _ = write_chunk(&mut stream, &message_stop()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(anthropic_request(base_url), Cancel::never());
    let deltas = collect(&mut stream).await;
    server.abort();

    let text: String = deltas
        .iter()
        .filter_map(|delta| match delta {
            Ok(LlmDelta::Text(text)) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Visible");
    Ok(())
}

#[tokio::test]
async fn max_tokens_stop_reason_is_a_typed_truncation() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_wire(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &message_start(2, 0, 0)).await;
            for event in text_block(0, "half an ans") {
                let _ = write_chunk(&mut stream, &event).await;
            }
            let _ = write_chunk(&mut stream, &message_delta("max_tokens", 8)).await;
            let _ = write_chunk(&mut stream, &message_stop()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(anthropic_request(base_url), Cancel::never());
    let deltas = collect(&mut stream).await;
    server.abort();

    assert_eq!(
        deltas.last().and_then(|delta| delta.as_ref().err()),
        Some(&LlmError::MaxTokens)
    );
    Ok(())
}
