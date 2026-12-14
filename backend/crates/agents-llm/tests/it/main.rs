//! Deterministic in-process provider stub tests. The stub speaks raw HTTP/1.1 chunked SSE so a
//! stalled or truncated stream can be produced without any external service or flaky timing.

use std::error::Error;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use agents_llm::UsageSource;
use agents_llm::circuit_breaker::{
    BreakerState, CircuitBreaker, CircuitBreakerConfig, ProviderModel,
};
use agents_llm::client::{
    Cancel, JsonCallError, JsonCallLimits, JsonResponseFormat, LlmClient, LlmDelta, LlmError,
    LlmRequest,
};
use agents_llm::deadlines::StreamDeadlines;
use agents_llm::json_repair::{
    DEFAULT_MAX_ARG_BYTES, ToolArgSchema, ToolJsonError, repair_tool_args,
    repair_tool_args_with_limit,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type TestResult = Result<(), Box<dyn Error>>;

async fn bind_stub() -> Result<(String, TcpListener), io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    Ok((format!("http://{addr}/v1"), listener))
}

async fn read_request(stream: &mut TcpStream) -> Result<Vec<u8>, io::Error> {
    let mut buf = vec![0_u8; 4096];
    let mut data = Vec::new();
    let header_end = loop {
        let read = stream.read(&mut buf).await?;
        if read == 0 {
            return Ok(Vec::new());
        }
        data.extend_from_slice(buf.get(..read).unwrap_or(&[]));
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
    };
    let headers = String::from_utf8_lossy(data.get(..header_end).unwrap_or(&[]));
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let needed = header_end.saturating_add(4).saturating_add(content_length);
    while data.len() < needed {
        let read = stream.read(&mut buf).await?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buf.get(..read).unwrap_or(&[]));
    }
    Ok(data
        .get(header_end.saturating_add(4)..needed)
        .unwrap_or(&[])
        .to_vec())
}

async fn write_headers(stream: &mut TcpStream, status: &str, headers: &str) -> io::Result<()> {
    let message = format!("HTTP/1.1 {status}\r\n{headers}\r\n\r\n");
    stream.write_all(message.as_bytes()).await
}

async fn write_chunk(stream: &mut TcpStream, payload: &str) -> io::Result<()> {
    stream
        .write_all(format!("{:X}\r\n{}\r\n", payload.len(), payload).as_bytes())
        .await?;
    stream.flush().await
}

async fn finish_chunks(stream: &mut TcpStream) {
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let _ = stream.flush().await;
}

const SSE_HEADERS: &str =
    "content-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close";

fn sse(payload: &str) -> String {
    format!("data: {payload}\n\n")
}

fn text_frame(text: &str) -> String {
    sse(&json!({"choices": [{"index": 0, "delta": {"content": text}}]}).to_string())
}

fn done_frame() -> String {
    "data: [DONE]\n\n".to_owned()
}

fn request(base_url: String) -> LlmRequest {
    let mut request = LlmRequest::new("stub-provider", "stub-model", base_url, "test-key");
    request.messages = vec![json!({"role": "user", "content": "hello"})];
    request
}

fn stub_client() -> agents_llm::client::LlmClient {
    LlmClient::builder()
        .allow_loopback_for_tests()
        .max_retries(1)
        .retry_base(Duration::ZERO)
        .build()
}

#[tokio::test]
async fn retries_503_once_before_first_token_then_succeeds() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let attempt = server_calls.fetch_add(1, Ordering::SeqCst);
            let _ = read_request(&mut stream).await;
            if attempt == 0 {
                let _ = write_headers(
                    &mut stream,
                    "503 Service Unavailable",
                    "content-length: 0\r\nconnection: close",
                )
                .await;
                continue;
            }
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &text_frame("Hello")).await;
            let _ = write_chunk(&mut stream, &done_frame()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(request(base_url), Cancel::never());
    let mut deltas = Vec::new();
    while let Some(delta) = stream.next_delta().await {
        deltas.push(delta?);
    }
    server.abort();

    assert_eq!(calls.load(Ordering::SeqCst), 2, "expected one retry");
    assert!(
        deltas
            .iter()
            .any(|delta| matches!(delta, LlmDelta::Text(text) if text == "Hello"))
    );
    assert!(matches!(deltas.last(), Some(LlmDelta::Done)));
    Ok(())
}

#[tokio::test]
async fn post_first_token_drop_is_not_retried() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            server_calls.fetch_add(1, Ordering::SeqCst);
            let _ = read_request(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            // One token, then the connection ends without a [DONE] sentinel.
            let _ = write_chunk(&mut stream, &text_frame("partial")).await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(request(base_url), Cancel::never());
    let mut results = Vec::new();
    while let Some(delta) = stream.next_delta().await {
        results.push(delta);
    }
    server.abort();

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "mid-stream drop must not retry"
    );
    assert!(
        results
            .iter()
            .any(|result| matches!(result, Ok(LlmDelta::Text(text)) if text == "partial")),
        "the first token must have been delivered before the drop"
    );
    let terminal = results.last().and_then(|result| result.as_ref().err());
    assert_eq!(terminal, Some(&LlmError::StreamTruncated));
    let estimated = results.iter().find_map(|result| match result {
        Ok(LlmDelta::Usage(usage)) => Some(*usage),
        _ => None,
    });
    assert_eq!(
        estimated.map(|usage| usage.source),
        Some(UsageSource::Estimated)
    );
    Ok(())
}

#[tokio::test]
async fn inter_chunk_idle_timeout_fires_promptly() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            server_calls.fetch_add(1, Ordering::SeqCst);
            let _ = read_request(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &text_frame("start")).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = write_chunk(&mut stream, &done_frame()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let client = LlmClient::builder()
        .allow_loopback_for_tests()
        .max_retries(1)
        .retry_base(Duration::ZERO)
        .deadlines(StreamDeadlines {
            inter_chunk_idle_timeout: Duration::from_millis(100),
            ..StreamDeadlines::default()
        })
        .build();
    let mut stream = client.stream(request(base_url), Cancel::never());
    let started = Instant::now();
    let mut terminal = None;
    while let Some(delta) = stream.next_delta().await {
        if let Err(error) = delta {
            terminal = Some(error);
        }
    }
    let elapsed = started.elapsed();
    server.abort();

    assert_eq!(terminal, Some(LlmError::IdleDeadline));
    assert!(
        elapsed < Duration::from_millis(800),
        "idle timeout took too long: {elapsed:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_cancel_does_not_wait_for_a_silent_provider() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        read_request(&mut stream).await?;
        // No response headers at all; the read ends when the client hangs up.
        let mut byte = [0_u8; 1];
        stream.read(&mut byte).await
    });
    let (handle, cancel) = Cancel::channel();
    let mut stream = stub_client().stream(request(base_url), cancel);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        handle.cancel();
    });
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next_delta()).await?;
    assert!(
        matches!(first, Some(Ok(LlmDelta::Usage(_)))),
        "the request had left, so it is accounted for: {first:?}"
    );
    assert!(matches!(
        stream.next_delta().await,
        Some(Err(LlmError::Cancelled))
    ));
    drop(stream);
    let hung_up = tokio::time::timeout(Duration::from_secs(2), server).await??;
    assert!(matches!(hung_up, Ok(0) | Err(_)), "{hung_up:?}");
    Ok(())
}

#[tokio::test]
async fn a_request_cancelled_in_advance_is_not_sent_and_reports_no_usage() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let (handle, cancel) = Cancel::channel();
    handle.cancel();
    let mut stream = stub_client().stream(request(base_url), cancel);
    assert!(matches!(
        stream.next_delta().await,
        Some(Err(LlmError::Cancelled))
    ));
    let sent = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(sent.is_err(), "no connection may be opened");
    Ok(())
}

#[tokio::test]
async fn provider_usage_counts_are_exact_u64() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_request(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let usage = json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 9_007_199_254_740_993_u64,
                    "completion_tokens": 17,
                    "prompt_tokens_details": {"cached_tokens": 12_345_678_901_234_567_u64},
                    "completion_tokens_details": {"reasoning_tokens": 98_765_432_109_876_543_u64}
                }
            });
            let _ = write_chunk(&mut stream, &sse(&usage.to_string())).await;
            let _ = write_chunk(&mut stream, &done_frame()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let mut stream = stub_client().stream(request(base_url), Cancel::never());
    let usage = loop {
        match stream.next_delta().await {
            Some(Ok(LlmDelta::Usage(usage))) => break usage,
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(format!("unexpected error: {error}").into()),
            None => return Err("stream ended without usage".into()),
        }
    };
    server.abort();

    assert_eq!(usage.source, UsageSource::Provider);
    assert_eq!(usage.input_tokens, 9_007_199_254_740_993);
    assert_eq!(usage.cache_read_tokens, 12_345_678_901_234_567);
    assert_eq!(usage.reasoning_tokens, 98_765_432_109_876_543);
    assert_eq!(usage.output_tokens, 17);
    Ok(())
}

#[tokio::test]
async fn an_answer_cut_short_keeps_its_text_and_its_billed_usage() -> TestResult {
    for (reason, expected) in [
        ("length", Err(LlmError::MaxTokens)),
        ("content_filter", Err(LlmError::Refused)),
        ("stop", Ok(LlmDelta::Done)),
        ("tool_calls", Ok(LlmDelta::Done)),
    ] {
        for usage_arrives in [true, false] {
            // A clean finish without its end marker is a broken stream, tested above.
            if !usage_arrives && expected.is_ok() {
                continue;
            }
            let (base_url, listener) = bind_stub().await?;
            let server = tokio::spawn(async move {
                if let Ok((mut stream, _)) = listener.accept().await {
                    let _ = read_request(&mut stream).await;
                    let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
                    let last = json!({
                        "choices": [{"delta": {"content": "half"}, "finish_reason": reason}],
                        "usage": null
                    });
                    let _ = write_chunk(&mut stream, &sse(&last.to_string())).await;
                    if usage_arrives {
                        let usage = json!({
                            "choices": [],
                            "usage": {"prompt_tokens": 11, "completion_tokens": 4096}
                        });
                        let _ = write_chunk(&mut stream, &sse(&usage.to_string())).await;
                        let _ = write_chunk(&mut stream, &done_frame()).await;
                    }
                    finish_chunks(&mut stream).await;
                }
            });
            let mut stream = stub_client().stream(request(base_url), Cancel::never());
            let mut deltas = Vec::new();
            while let Some(delta) = stream.next_delta().await {
                deltas.push(delta);
            }
            server.abort();

            assert_eq!(deltas.first(), Some(&Ok(LlmDelta::Text("half".to_owned()))));
            assert_eq!(deltas.last(), Some(&expected));
            let usage = deltas.iter().find_map(|delta| match delta {
                Ok(LlmDelta::Usage(usage)) => Some(usage),
                _ => None,
            });
            let source = usage.map(|usage| usage.source);
            if usage_arrives {
                assert_eq!(source, Some(UsageSource::Provider));
                assert_eq!(usage.map(|usage| usage.output_tokens), Some(4096));
            } else {
                assert_eq!(source, Some(UsageSource::Estimated));
            }
        }
    }
    Ok(())
}

#[test]
fn json_repair_fixes_fences_and_trailing_commas() -> TestResult {
    let schema = ToolArgSchema::default();
    let value = repair_tool_args("```json\n{\"city\":\"Bandung\",\"n\":2,}\n```", &schema)?;
    assert_eq!(value.get("city").and_then(Value::as_str), Some("Bandung"));
    assert_eq!(value.get("n").and_then(Value::as_u64), Some(2));

    let nested = repair_tool_args("{\"items\":[1,2,],\"ok\":true,}", &schema)?;
    assert_eq!(
        nested.get("items").and_then(Value::as_array).map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[test]
fn json_repair_never_fabricates_an_object() {
    for raw in [
        "",
        "   ",
        "{",
        "{\"city\":",
        "{\"city\":\"unfinished",
        "```json\n{\"a\":",
    ] {
        assert_eq!(
            repair_tool_args(raw, &ToolArgSchema::default()),
            Err(ToolJsonError::EmptyOrTruncated),
            "input: {raw}"
        );
    }
}

#[test]
fn json_repair_enforces_byte_cap_and_schema() {
    let too_big = format!("{{\"a\":\"{}\"}}", "x".repeat(DEFAULT_MAX_ARG_BYTES));
    assert_eq!(
        repair_tool_args(&too_big, &ToolArgSchema::default()),
        Err(ToolJsonError::TooLarge {
            limit: DEFAULT_MAX_ARG_BYTES
        })
    );
    assert_eq!(
        repair_tool_args_with_limit("{\"a\":1}", &ToolArgSchema::default(), 4),
        Err(ToolJsonError::TooLarge { limit: 4 })
    );

    let strict = ToolArgSchema::strict(&["city"]);
    assert_eq!(
        repair_tool_args("{\"city\":\"X\",\"extra\":1}", &strict),
        Err(ToolJsonError::UnknownField("extra".to_owned()))
    );
    assert_eq!(
        repair_tool_args("{}", &strict),
        Err(ToolJsonError::MissingField("city".to_owned()))
    );
    assert_eq!(
        repair_tool_args("[1,2]", &ToolArgSchema::default()),
        Err(ToolJsonError::NotAnObject)
    );
}

const JSON_ANSWER: &str = "{\"standaloneQuery\":\"book a room\",\"route\":{\"switch\":false}}";

fn json_content_frame() -> String {
    text_frame(JSON_ANSWER)
}

fn complete_usage_frame() -> String {
    sse(&json!({
        "choices": [],
        "usage": {"prompt_tokens": 41, "completion_tokens": 7},
    })
    .to_string())
}

fn json_limits() -> JsonCallLimits {
    JsonCallLimits::new(Duration::from_millis(500), Duration::from_millis(900))
}

#[tokio::test]
async fn complete_json_returns_value_and_usage() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_request(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &json_content_frame()).await;
            let _ = write_chunk(&mut stream, &complete_usage_frame()).await;
            let _ = write_chunk(&mut stream, &done_frame()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let completion = stub_client()
        .complete_json(&request(base_url), json_limits())
        .await?;
    server.abort();

    assert_eq!(
        completion
            .value
            .get("standaloneQuery")
            .and_then(Value::as_str),
        Some("book a room")
    );
    assert_eq!(completion.usage.source, UsageSource::Provider);
    assert_eq!(completion.usage.input_tokens, 41);
    assert_eq!(completion.usage.output_tokens, 7);
    Ok(())
}

#[tokio::test]
async fn complete_json_repairs_fenced_json_with_a_trailing_comma() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_request(&mut stream).await;
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let fenced = "```json\n{\"route\": {\"switch\": true,},}\n```";
            let _ = write_chunk(&mut stream, &text_frame(fenced)).await;
            let _ = write_chunk(&mut stream, &done_frame()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let completion = stub_client()
        .complete_json(&request(base_url), json_limits())
        .await?;
    server.abort();

    assert_eq!(
        completion.value.pointer("/route/switch"),
        Some(&json!(true))
    );
    assert_eq!(completion.usage.source, UsageSource::Estimated);
    Ok(())
}

#[tokio::test]
async fn complete_json_times_out_on_a_silent_provider() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_request(&mut stream).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    let started = Instant::now();
    let result = stub_client()
        .complete_json(
            &request(base_url),
            JsonCallLimits::new(Duration::from_millis(100), Duration::from_millis(250)),
        )
        .await;
    let elapsed = started.elapsed();
    server.abort();

    assert_eq!(result.err(), Some(JsonCallError::Timeout));
    assert!(
        elapsed < Duration::from_millis(1200),
        "the side-call budget leaked: {elapsed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn complete_json_degrades_schema_to_object_to_prompt_only() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let server_calls = Arc::clone(&calls);
    let server_bodies = Arc::clone(&bodies);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let attempt = server_calls.fetch_add(1, Ordering::SeqCst);
            let raw = read_request(&mut stream).await.unwrap_or_default();
            if let Ok(body) = serde_json::from_slice::<Value>(&raw)
                && let Ok(mut list) = server_bodies.lock()
            {
                list.push(body);
            }
            if attempt < 2 {
                let message = "{\"error\":{\"message\":\"response_format is not supported\"}}";
                let headers = format!(
                    "content-type: application/json\r\ncontent-length: {}\r\nconnection: close",
                    message.len()
                );
                let _ = write_headers(&mut stream, "400 Bad Request", &headers).await;
                let _ = stream.write_all(message.as_bytes()).await;
                let _ = stream.flush().await;
                continue;
            }
            let _ = write_headers(&mut stream, "200 OK", SSE_HEADERS).await;
            let _ = write_chunk(&mut stream, &json_content_frame()).await;
            let _ = write_chunk(&mut stream, &done_frame()).await;
            finish_chunks(&mut stream).await;
        }
    });

    let schema = json!({"type": "object", "properties": {"route": {"type": "object"}}});
    let request =
        request(base_url).with_response_format(JsonResponseFormat::schema("decision", schema));
    let completion = stub_client().complete_json(&request, json_limits()).await?;
    server.abort();

    assert_eq!(calls.load(Ordering::SeqCst), 3, "expected the full chain");
    let sent: Vec<Option<String>> = bodies
        .lock()
        .map_err(|_| "body log poisoned")?
        .iter()
        .map(|body| {
            body.pointer("/response_format/type")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect();
    assert_eq!(
        sent,
        vec![
            Some("json_schema".to_owned()),
            Some("json_object".to_owned()),
            None
        ]
    );
    assert_eq!(
        completion
            .value
            .get("standaloneQuery")
            .and_then(Value::as_str),
        Some("book a room")
    );
    Ok(())
}

#[tokio::test]
async fn complete_json_does_not_degrade_on_an_unrelated_4xx() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            server_calls.fetch_add(1, Ordering::SeqCst);
            let _ = read_request(&mut stream).await;
            let message = "{\"error\":{\"message\":\"model not found\"}}";
            let headers = format!(
                "content-type: application/json\r\ncontent-length: {}\r\nconnection: close",
                message.len()
            );
            let _ = write_headers(&mut stream, "404 Not Found", &headers).await;
            let _ = stream.write_all(message.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });

    let request = request(base_url).with_response_format(JsonResponseFormat::JsonObject);
    let result = stub_client().complete_json(&request, json_limits()).await;
    server.abort();

    assert_eq!(result.err(), Some(JsonCallError::Http { status: 404 }));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "no fallback was warranted");
    Ok(())
}

#[tokio::test]
async fn circuit_breaker_opens_and_recovers_after_cooldown() -> TestResult {
    let breaker = CircuitBreaker::new(CircuitBreakerConfig {
        failure_threshold: 2,
        cooldown: Duration::from_millis(60),
    });
    let key = ProviderModel::new("stub-provider", "stub-model");
    assert_eq!(breaker.snapshot(&key), BreakerState::Closed);
    assert!(breaker.check(&key).is_ok());
    breaker.record_failure(&key);
    assert_eq!(breaker.snapshot(&key), BreakerState::Closed);
    breaker.record_failure(&key);
    assert_eq!(breaker.snapshot(&key), BreakerState::Open);
    assert!(breaker.check(&key).is_err());

    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(breaker.check(&key).is_ok());
    assert_eq!(breaker.snapshot(&key), BreakerState::HalfOpen);
    assert!(breaker.check(&key).is_err(), "only one probe at a time");
    breaker.record_success(&key);
    assert_eq!(breaker.snapshot(&key), BreakerState::Closed);
    Ok(())
}

#[tokio::test]
async fn open_breaker_blocks_requests_without_http_calls() -> TestResult {
    let (base_url, listener) = bind_stub().await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            server_calls.fetch_add(1, Ordering::SeqCst);
            let _ = read_request(&mut stream).await;
            let _ = write_headers(
                &mut stream,
                "503 Service Unavailable",
                "content-length: 0\r\nconnection: close",
            )
            .await;
        }
    });

    let breaker = CircuitBreaker::new(CircuitBreakerConfig {
        failure_threshold: 1,
        cooldown: Duration::from_secs(60),
    });
    let client = LlmClient::builder()
        .allow_loopback_for_tests()
        .max_retries(0)
        .circuit_breaker(Arc::new(breaker))
        .build();
    let mut first = client.stream(request(base_url.clone()), Cancel::never());
    while let Some(delta) = first.next_delta().await {
        if let Err(error) = delta {
            assert_ne!(error, LlmError::CircuitOpen);
        }
    }
    let mut second = client.stream(request(base_url), Cancel::never());
    let mut terminal = None;
    while let Some(delta) = second.next_delta().await {
        if let Err(error) = delta {
            terminal = Some(error);
        }
    }
    server.abort();

    assert_eq!(terminal, Some(LlmError::CircuitOpen));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

mod anthropic;
