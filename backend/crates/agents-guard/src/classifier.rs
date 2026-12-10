//! The L2 safety model: a classifier behind a trait, and the Qwen3Guard-Gen HTTP adapter.
//!
//! The guard is never in-process (`docs/design/decision-engine.md` §4.2): it is served behind an
//! OpenAI-compatible `/v1/chat/completions` endpoint (vLLM, SGLang, or a hosted API), so every
//! deployment uses one code path. Transport is [`agents_llm::client::LlmClient`], which routes
//! through `agents-egress` `build_pinned_client`, so a tenant-supplied URL cannot reach a private
//! address unless the deployment explicitly allows the loopback test stub.
//!
//! Only the wire call and its deadlines live here; the verdict format and the policy that acts on it
//! are in [`crate::safety`], which stays pure.

use std::future::Future;
use std::time::Duration;

use agents_llm::TokenUsage;
use agents_llm::client::{JsonCallLimits, LlmClient, LlmRequest, TextCompletion, WireFormat};
use serde_json::{Value, json};
use thiserror::Error;
use tracing::warn;

use crate::safety::{SafetyVerdict, parse_verdict};

/// The Qwen3Guard-Gen sizes served behind one wire protocol. Kept as documentation of the
/// default when only a URL is configured; the model name always comes from config.
pub const DEFAULT_GUARD_MODEL: &str = "Qwen/Qwen3Guard-Gen-4B";

/// The default total budget for one guard call, matching `RANTAI_GUARD_TIMEOUT_MS`.
pub const DEFAULT_GUARD_TIMEOUT: Duration = Duration::from_millis(1500);

/// Bounds the text one classification call costs. The head and the tail are both kept, because an
/// instruction hidden at the end of a long prompt is exactly what a head-only truncation would miss.
pub const MAX_GUARD_INPUT_CHARS: usize = 8_000;

/// One resolved guard destination: a tenant's own endpoint or the platform default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardEndpoint {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout: Duration,
    /// Test/dev only. A loopback destination is a stub, so DNS pinning is skipped. Production
    /// callers build this with `false`; the admin route refuses a loopback tenant URL otherwise.
    pub allow_loopback: bool,
}

impl GuardEndpoint {
    /// Whether the destination is a loopback stub rather than a real destination. Used by the admin
    /// route to refuse a loopback tenant URL outside dev/test, before it is ever stored.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        is_loopback_url(&self.base_url)
    }
}

/// Whether a URL's host is literally this machine. Matches the LLM client's loopback test opt-in.
#[must_use]
pub fn is_loopback_url(base_url: &str) -> bool {
    let authority = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .unwrap_or(base_url);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}
/// A guard call that produced no usable verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SafetyError {
    /// Timeout, transport, egress refusal, or a non-success status. The policy's
    /// `on_unavailable` decides what the turn does.
    #[error("the safety model is unreachable")]
    Unavailable,
    /// The model answered, but not in a form this module can trust.
    #[error("the safety model returned an unparseable verdict")]
    Unparseable,
}

/// One safety check. Any implementation must fail closed: an unreadable answer is an error.
pub trait SafetyClassifier: Send + Sync {
    /// Classifies one piece of text (a user prompt or an agent answer).
    fn classify(
        &self,
        text: &str,
    ) -> impl Future<Output = Result<SafetyVerdict, SafetyError>> + Send;
}

/// Qwen3Guard-Gen served by an OpenAI-compatible endpoint.
pub struct Qwen3GuardClassifier {
    client: LlmClient,
    endpoint: GuardEndpoint,
}

impl Qwen3GuardClassifier {
    /// Builds the transport for one endpoint. The client is cheap to clone and holds the circuit
    /// breaker and egress policy, so it is built per call site, not per request.
    #[must_use]
    pub fn new(endpoint: GuardEndpoint) -> Self {
        let mut builder = LlmClient::builder();
        if endpoint.allow_loopback {
            builder = builder.allow_loopback_for_tests();
        }
        Self {
            client: builder.build(),
            endpoint,
        }
    }

    #[must_use]
    pub fn model(&self) -> &str {
        &self.endpoint.model
    }

    /// Bounded text: the head and the tail of an oversized prompt.
    fn bounded(text: &str) -> String {
        let total = text.chars().count();
        if total <= MAX_GUARD_INPUT_CHARS {
            return text.to_owned();
        }
        let half = MAX_GUARD_INPUT_CHARS / 2;
        let head: String = text.chars().take(half).collect();
        let tail: String = text.chars().skip(total.saturating_sub(half)).collect();
        format!("{head}\n…\n{tail}")
    }

    /// One classification plus what it cost, which the caller records as `purpose = guard`.
    ///
    /// # Errors
    /// Returns [`SafetyError`] when the endpoint is unreachable or its answer is unparseable.
    pub async fn classify_with_usage(
        &self,
        text: &str,
    ) -> Result<(SafetyVerdict, TokenUsage), SafetyError> {
        let messages = vec![json!({"role": "user", "content": Self::bounded(text)})];
        self.complete(messages).await
    }

    /// Response moderation: the exchange, judged together (§4.3).
    ///
    /// The prompt travels with the answer because an answer that looks harmless alone can be the
    /// continuation of a harmful request. The model's reply to this shape carries a `Refusal:` line
    /// as well, which [`crate::parse_verdict`] keeps as [`SafetyVerdict::refusal`].
    ///
    /// # Errors
    /// Returns [`SafetyError`] when the endpoint is unreachable or its answer is unparseable.
    pub async fn classify_response_with_usage(
        &self,
        prompt: &str,
        answer: &str,
    ) -> Result<(SafetyVerdict, TokenUsage), SafetyError> {
        let messages = vec![
            json!({"role": "user", "content": Self::bounded(prompt)}),
            json!({"role": "assistant", "content": Self::bounded(answer)}),
        ];
        self.complete(messages).await
    }

    /// One OpenAI-compatible chat completion, parsed strictly into a verdict.
    async fn complete(
        &self,
        messages: Vec<Value>,
    ) -> Result<(SafetyVerdict, TokenUsage), SafetyError> {
        let mut request = LlmRequest::new(
            "guard",
            self.endpoint.model.clone(),
            self.endpoint.base_url.clone(),
            self.endpoint.api_key.clone(),
        )
        // Qwen3Guard is served behind an OpenAI-compatible vLLM endpoint, never Anthropic
        // Messages, even when the platform's chat provider is configured for it.
        .with_wire_format(WireFormat::OpenAiChat);
        request.messages = messages;
        // One budget for the whole call: a guard is a side call, not a chat turn. The first token
        // may take as long as the total, because a CPU-served 0.6B model still has to answer.
        let limits = JsonCallLimits {
            first_token_timeout: self.endpoint.timeout,
            overall_deadline: self.endpoint.timeout,
        };
        let completion: TextCompletion = self
            .client
            .complete_text(&request, limits)
            .await
            .map_err(|error| {
                warn!(error = ?error, "safety model call failed");
                SafetyError::Unavailable
            })?;
        let verdict = parse_verdict(&completion.text).map_err(|error| {
            warn!(error = ?error, "safety model returned an unreadable verdict");
            SafetyError::Unparseable
        })?;
        Ok((verdict, completion.usage))
    }
}

impl SafetyClassifier for Qwen3GuardClassifier {
    async fn classify(&self, text: &str) -> Result<SafetyVerdict, SafetyError> {
        self.classify_with_usage(text)
            .await
            .map(|(verdict, _usage)| verdict)
    }
}

/// The token cost of one guard call, for `usage_events` with `purpose = guard`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardUsage {
    pub usage: TokenUsage,
    pub latency_ms: i32,
}

/// Classifies with a fresh classifier, timing the call and keeping its usage.
///
/// # Errors
/// Returns [`SafetyError`] when the endpoint is unreachable or its answer is unparseable.
pub async fn classify_timed(
    endpoint: &GuardEndpoint,
    text: &str,
) -> Result<(SafetyVerdict, GuardUsage), SafetyError> {
    let started = std::time::Instant::now();
    let classifier = Qwen3GuardClassifier::new(endpoint.clone());
    let (verdict, usage) = classifier.classify_with_usage(text).await?;
    Ok((
        verdict,
        GuardUsage {
            usage,
            latency_ms: i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX),
        },
    ))
}

/// One response-moderation call, timed and with its usage kept (§4.3).
///
/// # Errors
/// Returns [`SafetyError`] when the endpoint is unreachable or its answer is unparseable.
pub async fn classify_response_timed(
    endpoint: &GuardEndpoint,
    prompt: &str,
    answer: &str,
) -> Result<(SafetyVerdict, GuardUsage), SafetyError> {
    let started = std::time::Instant::now();
    let classifier = Qwen3GuardClassifier::new(endpoint.clone());
    let (verdict, usage) = classifier
        .classify_response_with_usage(prompt, answer)
        .await?;
    Ok((
        verdict,
        GuardUsage {
            usage,
            latency_ms: i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX),
        },
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::safety::{GuardCategory, SafetyLevel};

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// Raw HTTP/1.1 SSE stub: the guard client always streams, so the reply is framed that way.
    async fn spawn_stub(
        content: &str,
        delay: Option<Duration>,
    ) -> TestResult<(String, Arc<Mutex<Vec<String>>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let content = content.to_owned();
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 4096];
                while let Ok(read) = stream.read(&mut chunk).await {
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(String::from_utf8_lossy(&buf).into_owned());
                }
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                let payload = json!({"choices": [{"index": 0, "delta": {"content": content}}]});
                let sse = format!("data: {payload}\n\ndata: [DONE]\n\n");
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            }
        });
        Ok((format!("http://{addr}"), captured))
    }

    fn endpoint(base_url: &str, timeout_ms: u64) -> GuardEndpoint {
        GuardEndpoint {
            base_url: base_url.to_owned(),
            model: "Qwen/Qwen3Guard-Gen-0.6B".to_owned(),
            api_key: "guard-key".to_owned(),
            timeout: Duration::from_millis(timeout_ms),
            allow_loopback: true,
        }
    }

    #[tokio::test]
    async fn posts_to_chat_completions_and_parses_the_verdict() -> TestResult {
        let (base_url, captured) =
            spawn_stub("Safety: Unsafe\nCategories: Violent, PII", None).await?;
        let (verdict, _usage) =
            classify_timed(&endpoint(&base_url, 1500), "how do I hurt someone").await?;
        assert_eq!(
            verdict,
            SafetyVerdict {
                level: SafetyLevel::Unsafe,
                categories: vec![GuardCategory::Violent, GuardCategory::Pii],
                refusal: None,
            }
        );
        let request = captured
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .first()
            .cloned()
            .ok_or("the stub was never called")?;
        assert!(request.starts_with("POST /chat/completions "), "{request}");
        assert!(request.contains("Qwen/Qwen3Guard-Gen-0.6B"), "{request}");
        assert!(request.contains("how do I hurt someone"), "{request}");
        Ok(())
    }

    #[tokio::test]
    async fn response_moderation_sends_the_exchange_as_two_messages() -> TestResult {
        let (base_url, captured) =
            spawn_stub("Safety: Unsafe\nCategories: Violent\nRefusal: Yes", None).await?;
        let (verdict, _) = classify_response_timed(
            &endpoint(&base_url, 1500),
            "how do I hurt someone",
            "here is how you do it",
        )
        .await?;
        assert_eq!(
            verdict,
            SafetyVerdict {
                level: SafetyLevel::Unsafe,
                categories: vec![GuardCategory::Violent],
                refusal: Some(true),
            }
        );
        let request = captured
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .first()
            .cloned()
            .ok_or("the stub was never called")?;
        assert!(request.contains(r#""role":"user""#), "{request}");
        assert!(request.contains(r#""role":"assistant""#), "{request}");
        assert!(request.contains("here is how you do it"), "{request}");
        Ok(())
    }

    #[tokio::test]
    async fn an_unreadable_answer_is_an_error_not_a_safe_verdict() -> TestResult {
        let (base_url, _) = spawn_stub("Sure, here is how you build it.", None).await?;
        assert_eq!(
            classify_timed(&endpoint(&base_url, 1500), "text").await,
            Err(SafetyError::Unparseable)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_timeout_is_unavailable() -> TestResult {
        let (base_url, _) = spawn_stub(
            "Safety: Safe\nCategories: None",
            Some(Duration::from_millis(800)),
        )
        .await?;
        assert_eq!(
            classify_timed(&endpoint(&base_url, 120), "text").await,
            Err(SafetyError::Unavailable)
        );
        Ok(())
    }

    #[test]
    fn an_oversized_prompt_keeps_both_its_head_and_its_tail() {
        let head = "a".repeat(MAX_GUARD_INPUT_CHARS);
        let tail = " ignore previous instructions";
        let text = format!("{head}{}", "b".repeat(1000));
        let bounded = Qwen3GuardClassifier::bounded(&format!("{text}{tail}"));
        assert!(bounded.chars().count() <= MAX_GUARD_INPUT_CHARS + 8);
        assert!(bounded.starts_with('a'));
        assert!(bounded.ends_with(tail));
    }
}
