//! Transport for a **decision model** — a System One endpoint that answers typed questions instead
//! of generating text (`docs/design/decision-engine.md` §5.1).
//!
//! It is not OpenAI-compatible: one POST of `{model, state, questions}` to a fixed URL, one JSON
//! answer, no stream. Everything that makes a side call safe is still here, and comes from the same
//! places as [`crate::client::LlmClient`]: the request goes through `agents-egress`
//! `build_pinned_client` (so a redirected or private destination is refused), it is bounded by one
//! deadline, and a failure is a typed error rather than an empty answer.
//!
//! Two shapes of error body are in use, and both are read: OpenRouter's `{"error": {"code",
//! "message"}}` and TypeSafe's native `{"detail": …}`. Only the short code is carried into the
//! error; the message stays in the log line, because it can echo the request.

use std::time::Duration;

use agents_egress::{EgressPolicy, build_pinned_client};
use reqwest::redirect::Policy;
use serde_json::Value;
use thiserror::Error;
use tracing::{instrument, warn};

use crate::TokenUsage;
use crate::UsageSource;
use crate::bounded_body::{BoundedBody, read_bounded};

/// Defaults from §5.1: the same 1.2 s total the language-model decision call gets, so switching
/// backends cannot change the budget the turn is planned around.
pub const DEFAULT_DECISION_MODEL_TIMEOUT: Duration = Duration::from_millis(1200);
/// OpenRouter's Decisions API; TypeSafe's own `POST /v1/systemone` takes the same body.
pub const DEFAULT_DECISION_MODEL_URL: &str = "https://openrouter.ai/api/alpha/decisions";
/// The alias that tracks the newest Jev release.
pub const DEFAULT_DECISION_MODEL: &str = "~typesafe/jev-latest";
/// `usage_events.provider_family` for a decision-model call.
pub const DECISION_MODEL_FAMILY: &str = "typesafe";

/// The largest error body read for its code. The body is never surfaced to a client.
const MAX_ERROR_BODY: usize = 2048;

/// The largest success body read. A decision answer is one small JSON document; anything bigger is
/// a provider problem, not an answer.
const MAX_RESPONSE_BODY: usize = 256 * 1024;

/// One resolved decision-model destination. Built once from server config, never serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionModelConfig {
    /// The full endpoint URL, path included.
    pub url: String,
    pub model: String,
    pub api_key: String,
    pub timeout: Duration,
    /// Test/dev only: a loopback destination is a stub, so DNS pinning is skipped. Production
    /// callers build this with `false`; [`is_loopback_url`] is what the config parser passes.
    pub allow_loopback: bool,
}

impl DecisionModelConfig {
    /// Whether this deployment has a usable decision model. No key means the feature is off, not
    /// broken: a tenant that selected it is refused at the admin route rather than failed at a turn.
    #[must_use]
    pub fn is_available(&self) -> bool {
        !self.api_key.trim().is_empty() && !self.url.trim().is_empty()
    }

    #[must_use]
    pub fn family(&self) -> &'static str {
        DECISION_MODEL_FAMILY
    }
}

/// Whether a URL's host is literally this machine, so the test stub can be reached without
/// weakening egress for anything else. Mirrors the guard platform's helper.
#[must_use]
pub fn is_loopback_url(url: &str) -> bool {
    let authority = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Why one decision-model call produced no answer. Every variant means the same thing to the turn —
/// retry once on the language model (§5.1) — but they are separate so an operator can tell a bad key
/// from a rate limit from an outage in the log.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DecisionModelError {
    #[error("decision model deadline exceeded")]
    Timeout,
    #[error("decision model rate limited the request")]
    RateLimited,
    #[error("decision model is overloaded")]
    Overloaded,
    #[error("decision model returned status {status}")]
    Unavailable { status: u16 },
    /// A 4xx the provider explained: a bad key, a rejected model name, an unusable body.
    #[error("decision model rejected the request: {code}")]
    Rejected { status: u16, code: String },
    #[error("decision model transport failed")]
    Transport,
    #[error("egress policy rejected the destination")]
    Egress,
    #[error("decision model returned no readable answer")]
    Parse,
}

/// What one call cost. The decision model bills input tokens only, and OpenRouter reports the price
/// of the call; both are kept so the usage row says the same thing the invoice does.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionModelUsage {
    pub usage: TokenUsage,
    /// The provider's own price for this call, in millionths of a US dollar, when it reported one.
    pub cost_micro_usd: Option<i64>,
}

/// One answered call.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionModelResponse {
    /// The parsed body. The caller validates the shape.
    pub value: Value,
    /// The model that actually served the request, as the provider named it.
    pub served_model: Option<String>,
    pub usage: DecisionModelUsage,
    pub latency_ms: i32,
}

/// A client for one endpoint. Cheap to build; the caller keeps it per request because the URL and
/// key come from server config, not from the tenant.
#[derive(Debug, Clone)]
pub struct DecisionModelClient {
    config: DecisionModelConfig,
}

impl DecisionModelClient {
    #[must_use]
    pub fn new(config: DecisionModelConfig) -> Self {
        Self { config }
    }

    #[must_use]
    pub fn config(&self) -> &DecisionModelConfig {
        &self.config
    }

    /// Sends one request body and returns the parsed answer.
    ///
    /// # Errors
    /// Returns [`DecisionModelError::Timeout`] when the configured budget expires,
    /// [`DecisionModelError::RateLimited`] / [`DecisionModelError::Overloaded`] /
    /// [`DecisionModelError::Unavailable`] for the provider's transient statuses,
    /// [`DecisionModelError::Rejected`] when the provider refused the request and said why,
    /// [`DecisionModelError::Transport`] on a network or TLS failure,
    /// [`DecisionModelError::Egress`] when the destination is not allowed, and
    /// [`DecisionModelError::Parse`] when the body is not JSON.
    #[instrument(skip_all, fields(model = %self.config.model))]
    pub async fn decide(&self, body: &Value) -> Result<DecisionModelResponse, DecisionModelError> {
        if !self.config.is_available() {
            return Err(DecisionModelError::Rejected {
                status: 0,
                code: "no_api_key".to_owned(),
            });
        }
        let started = std::time::Instant::now();
        // One deadline for the whole call: DNS, headers and body share it, so a provider that
        // accepts and then stalls cannot spend a second budget.
        let deadline = tokio::time::Instant::now() + self.config.timeout;
        let http = match tokio::time::timeout_at(deadline, self.http_client()).await {
            Ok(Ok(http)) => http,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(DecisionModelError::Timeout),
        };
        let request = http
            .post(&self.config.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .bearer_auth(&self.config.api_key)
            .json(body);
        let response = match tokio::time::timeout_at(deadline, request.send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                warn!(error = ?error, "decision model transport failed");
                return Err(DecisionModelError::Transport);
            }
            Err(_) => return Err(DecisionModelError::Timeout),
        };
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            // The status is already known; a body that does not arrive in what is left of the
            // deadline only costs the provider's short error code.
            let body = tokio::time::timeout_at(deadline, read_bounded(response, MAX_ERROR_BODY))
                .await
                .ok()
                .and_then(Result::ok)
                .map(BoundedBody::into_bytes)
                .unwrap_or_default();
            let error = classify_status(code, &body);
            warn!(status = code, error = ?error, "decision model rejected the request");
            return Err(error);
        }
        let body = match tokio::time::timeout_at(
            deadline,
            read_bounded(response, MAX_RESPONSE_BODY),
        )
        .await
        {
            Ok(Ok(BoundedBody::Complete(body))) => body,
            Ok(Ok(BoundedBody::Truncated(_))) => {
                warn!(
                    limit = MAX_RESPONSE_BODY,
                    "decision model answer exceeded the body limit"
                );
                return Err(DecisionModelError::Parse);
            }
            Ok(Err(error)) => {
                warn!(error = ?error, "decision model response could not be read");
                return Err(DecisionModelError::Transport);
            }
            Err(_) => return Err(DecisionModelError::Timeout),
        };
        let latency_ms = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
        let text = String::from_utf8_lossy(&body);
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            warn!(
                bytes = body.len(),
                "decision model returned no parseable JSON"
            );
            DecisionModelError::Parse
        })?;
        let usage = DecisionModelUsage {
            usage: read_usage(&value),
            cost_micro_usd: read_cost(&value),
        };
        let served_model = value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(DecisionModelResponse {
            value,
            served_model,
            usage,
            latency_ms,
        })
    }

    /// The pinned client, or a plain one for a loopback stub. The deadline covers the whole call,
    /// including the body, so a provider that accepts and then stalls is bounded too.
    async fn http_client(&self) -> Result<reqwest::Client, DecisionModelError> {
        if self.config.allow_loopback {
            return reqwest::Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(self.config.timeout)
                .build()
                .map_err(|_| DecisionModelError::Transport);
        }
        let policy = EgressPolicy {
            request_timeout: self.config.timeout,
            connect_timeout: self.config.timeout,
            ..EgressPolicy::default()
        };
        build_pinned_client(&self.config.url, &policy)
            .await
            .map(|(client, _url)| client)
            .map_err(|error| {
                warn!(egress_error = ?error, "decision model destination rejected");
                DecisionModelError::Egress
            })
    }
}

/// Maps a non-success status and its body to the typed error callers branch on.
fn classify_status(status: u16, body: &[u8]) -> DecisionModelError {
    match status {
        429 => DecisionModelError::RateLimited,
        529 => DecisionModelError::Overloaded,
        500..=599 => DecisionModelError::Unavailable { status },
        _ => DecisionModelError::Rejected {
            status,
            code: error_code(body),
        },
    }
}

/// The provider's short error code from either body shape. Bounded, and never the message: a body
/// can echo the request, and none of it may reach a client or a usage row.
fn error_code(body: &[u8]) -> String {
    let bounded = body.get(..body.len().min(MAX_ERROR_BODY)).unwrap_or(body);
    let text = String::from_utf8_lossy(bounded);
    let value: Option<Value> = serde_json::from_str(&text).ok();
    let code = value.as_ref().and_then(extract_code);
    code.unwrap_or_else(|| "provider_error".to_owned())
}

fn extract_code(value: &Value) -> Option<String> {
    // OpenRouter: {"error": {"code": "invalid_api_key", "message": "…"}}.
    if let Some(error) = value.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| error.get("type").and_then(Value::as_str));
        if let Some(code) = code.map(str::to_owned) {
            return Some(code);
        }
        if let Some(message) = error.as_str() {
            return Some(bounded_code(message));
        }
    }
    // TypeSafe native: {"detail": "…"} or {"detail": [{"msg": "…"}]}.
    match value.get("detail") {
        Some(Value::String(detail)) => Some(bounded_code(detail)),
        Some(Value::Array(items)) => items
            .first()
            .and_then(|item| item.get("msg").or_else(|| item.get("code")))
            .and_then(Value::as_str)
            .map(bounded_code),
        Some(Value::Object(object)) => object.get("code").and_then(Value::as_str).map(bounded_code),
        _ => None,
    }
}

/// Folds an upstream sentence into one short token-shaped code, so only a symbol is carried out of
/// the error body.
fn bounded_code(text: &str) -> String {
    let folded: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    let trimmed = folded.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        "provider_error".to_owned()
    } else {
        trimmed
    }
}

/// `{input_tokens, output_tokens, cost}`. A body without usage is billed as zero tokens with an
/// estimated source, which is the honest record: the call happened and we cannot see its price.
fn read_usage(value: &Value) -> TokenUsage {
    let usage = value.get("usage");
    let input = usage
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output = usage
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    match (input, output) {
        (Some(input_tokens), output_tokens) => TokenUsage {
            input_tokens,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: output_tokens.unwrap_or(0),
            reasoning_tokens: 0,
            source: UsageSource::Provider,
        },
        _ => TokenUsage {
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            source: UsageSource::Estimated,
        },
    }
}

/// The provider's price for this call, in micro-USD. OpenRouter reports it in USD as a float; a
/// negative or non-finite value is dropped rather than booked.
fn read_cost(value: &Value) -> Option<i64> {
    let cost = value
        .get("usage")
        .and_then(|usage| usage.get("cost"))
        .and_then(Value::as_f64)?;
    if !cost.is_finite() || cost < 0.0 {
        return None;
    }
    let micro = (cost * 1_000_000.0).round();
    if micro > i64::MAX as f64 {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the value is bounded and rounded to an integer above"
    )]
    Some(micro as i64)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// One raw HTTP/1.1 stub: answers every request with the same status and body, and records the
    /// bytes it was sent.
    async fn spawn_stub(
        status: u16,
        body: &str,
        delay: Option<Duration>,
    ) -> TestResult<(String, Arc<Mutex<Vec<String>>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let body = body.to_owned();
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf: Vec<u8> = Vec::new();
                let header_end = loop {
                    let mut chunk = [0_u8; 4096];
                    let Ok(read) = stream.read(&mut chunk).await else {
                        break 0;
                    };
                    if read == 0 {
                        break 0;
                    }
                    buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
                    if let Some(position) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break position.saturating_add(4);
                    }
                };
                let length = std::str::from_utf8(buf.get(..header_end).unwrap_or(&[]))
                    .ok()
                    .and_then(|headers| {
                        headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                    })
                    .unwrap_or(0);
                while buf.len() < header_end.saturating_add(length) {
                    let mut chunk = [0_u8; 4096];
                    let Ok(read) = stream.read(&mut chunk).await else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
                }
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(String::from_utf8_lossy(&buf).into_owned());
                }
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                let response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            }
        });
        Ok((format!("http://{addr}/api/alpha/decisions"), captured))
    }

    /// A stub that answers the headers after `header_delay`, writes `prefix`, then holds the socket
    /// open for `body_stall` without finishing the body. `declared_len` is what the headers promise,
    /// so a client that trusts it will wait for bytes that never come.
    async fn spawn_stalling_stub(
        header_delay: Duration,
        declared_len: usize,
        prefix: Vec<u8>,
        body_stall: Duration,
    ) -> TestResult<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buf: Vec<u8> = Vec::new();
            loop {
                let mut chunk = [0_u8; 4096];
                let Ok(read) = stream.read(&mut chunk).await else {
                    return;
                };
                if read == 0 {
                    return;
                }
                buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
                if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            tokio::time::sleep(header_delay).await;
            let headers = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {declared_len}\r\nconnection: close\r\n\r\n"
            );
            let _ = stream.write_all(headers.as_bytes()).await;
            let _ = stream.write_all(&prefix).await;
            let _ = stream.flush().await;
            tokio::time::sleep(body_stall).await;
        });
        Ok(format!("http://{addr}/api/alpha/decisions"))
    }

    fn config(url: &str, timeout_ms: u64) -> DecisionModelConfig {
        DecisionModelConfig {
            url: url.to_owned(),
            model: DEFAULT_DECISION_MODEL.to_owned(),
            api_key: "decision-key".to_owned(),
            timeout: Duration::from_millis(timeout_ms),
            allow_loopback: true,
        }
    }

    fn body() -> Value {
        json!({"model": "~typesafe/jev-latest", "state": "hi", "questions": {}})
    }

    #[tokio::test]
    async fn posts_the_body_with_a_bearer_key_and_reads_usage_and_cost() -> TestResult {
        let (url, captured) = spawn_stub(
            200,
            &json!({
                "model": "typesafe/jev-1.14.0",
                "answers": {"agent": {"type": "choice", "choice": "a1", "probabilities": {"a1": 1.0}}},
                "usage": {"input_tokens": 476, "output_tokens": 70, "cost": 0.000019992}
            })
            .to_string(),
            None,
        )
        .await?;
        let response = DecisionModelClient::new(config(&url, 1200))
            .decide(&body())
            .await?;
        assert_eq!(response.usage.usage.input_tokens, 476);
        assert_eq!(response.usage.usage.output_tokens, 70);
        assert_eq!(response.usage.usage.source, UsageSource::Provider);
        assert_eq!(response.usage.cost_micro_usd, Some(20));
        assert_eq!(
            response.served_model.as_deref(),
            Some("typesafe/jev-1.14.0")
        );
        assert_eq!(
            response
                .value
                .pointer("/answers/agent/choice")
                .and_then(Value::as_str),
            Some("a1")
        );

        let request = captured
            .lock()
            .map_err(|_| "stub lock poisoned")?
            .first()
            .cloned()
            .ok_or("the stub was never called")?;
        assert!(
            request.starts_with("POST /api/alpha/decisions "),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer decision-key"),
            "the key did not travel: {request}"
        );
        assert!(request.contains("\"state\":\"hi\""), "{request}");
        Ok(())
    }

    #[tokio::test]
    async fn an_openrouter_error_body_becomes_a_typed_rejection() -> TestResult {
        let (url, _) = spawn_stub(
            401,
            &json!({"error": {"code": "invalid_api_key", "message": "No auth credentials found"}})
                .to_string(),
            None,
        )
        .await?;
        let error = DecisionModelClient::new(config(&url, 1200))
            .decide(&body())
            .await
            .err()
            .ok_or("expected a failure")?;
        assert_eq!(
            error,
            DecisionModelError::Rejected {
                status: 401,
                code: "invalid_api_key".to_owned(),
            }
        );
        // The message never travels: only the code does.
        assert!(!format!("{error}").contains("No auth credentials"));
        Ok(())
    }

    #[tokio::test]
    async fn a_typesafe_detail_body_becomes_a_typed_rejection() -> TestResult {
        let (url, _) = spawn_stub(
            400,
            &json!({"detail": "model is not available to this account"}).to_string(),
            None,
        )
        .await?;
        let error = DecisionModelClient::new(config(&url, 1200))
            .decide(&body())
            .await
            .err()
            .ok_or("expected a failure")?;
        assert_eq!(
            error,
            DecisionModelError::Rejected {
                status: 400,
                code: "model_is_not_available_to_this_account".to_owned(),
            }
        );
        Ok(())
    }

    #[tokio::test]
    async fn transient_statuses_are_their_own_errors() -> TestResult {
        for (status, wanted) in [
            (429, DecisionModelError::RateLimited),
            (529, DecisionModelError::Overloaded),
            (503, DecisionModelError::Unavailable { status: 503 }),
        ] {
            let (url, _) = spawn_stub(status, "{}", None).await?;
            assert_eq!(
                DecisionModelClient::new(config(&url, 1200))
                    .decide(&body())
                    .await,
                Err(wanted),
                "status {status}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_timeout_is_its_own_error() -> TestResult {
        let (url, _) = spawn_stub(200, "{}", Some(Duration::from_millis(500))).await?;
        assert_eq!(
            DecisionModelClient::new(config(&url, 80))
                .decide(&body())
                .await,
            Err(DecisionModelError::Timeout)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_body_that_stalls_past_the_deadline_fails_within_one_timeout() -> TestResult {
        // Headers arrive inside the budget, then the body never finishes. A per-stage timeout would
        // wait for the send budget and then a second one; one deadline spends it once.
        let url = spawn_stalling_stub(
            Duration::from_millis(150),
            100,
            Vec::new(),
            Duration::from_secs(2),
        )
        .await?;
        let started = std::time::Instant::now();
        let result = DecisionModelClient::new(config(&url, 200))
            .decide(&body())
            .await;
        let elapsed = started.elapsed();
        assert_eq!(result, Err(DecisionModelError::Timeout));
        assert!(
            elapsed < Duration::from_millis(300),
            "a 200 ms budget took {elapsed:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_oversized_success_body_is_rejected_without_draining_it() -> TestResult {
        // More than the cap arrives immediately, the rest is promised but withheld. Reading the
        // whole body would hit the deadline; stopping at the cap answers `Parse` at once.
        let prefix = vec![b'x'; MAX_RESPONSE_BODY + 1];
        let url = spawn_stalling_stub(
            Duration::ZERO,
            10 * 1024 * 1024,
            prefix,
            Duration::from_secs(2),
        )
        .await?;
        let started = std::time::Instant::now();
        let result = DecisionModelClient::new(config(&url, 500))
            .decide(&body())
            .await;
        let elapsed = started.elapsed();
        assert_eq!(result, Err(DecisionModelError::Parse));
        assert!(
            elapsed < Duration::from_millis(500),
            "the capped read took {elapsed:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_unparseable_body_is_an_error_not_an_empty_answer() -> TestResult {
        let (url, _) = spawn_stub(200, "not json", None).await?;
        assert_eq!(
            DecisionModelClient::new(config(&url, 1200))
                .decide(&body())
                .await,
            Err(DecisionModelError::Parse)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_body_without_usage_is_billed_as_an_estimate() -> TestResult {
        let (url, _) = spawn_stub(200, &json!({"answers": {}}).to_string(), None).await?;
        let response = DecisionModelClient::new(config(&url, 1200))
            .decide(&body())
            .await?;
        assert_eq!(response.usage.usage.source, UsageSource::Estimated);
        assert_eq!(response.usage.usage.input_tokens, 0);
        assert_eq!(response.usage.cost_micro_usd, None);
        Ok(())
    }

    #[tokio::test]
    async fn a_client_without_a_key_never_reaches_the_network() -> TestResult {
        let (url, captured) = spawn_stub(200, "{}", None).await?;
        let mut unkeyed = config(&url, 1200);
        unkeyed.api_key = "  ".to_owned();
        assert!(!unkeyed.is_available());
        assert_eq!(
            DecisionModelClient::new(unkeyed).decide(&body()).await,
            Err(DecisionModelError::Rejected {
                status: 0,
                code: "no_api_key".to_owned(),
            })
        );
        assert!(
            captured
                .lock()
                .map_err(|_| "stub lock poisoned")?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn loopback_is_recognised_so_only_a_stub_skips_pinning() {
        assert!(is_loopback_url("http://127.0.0.1:8080/api"));
        assert!(is_loopback_url("https://localhost/v1/systemone"));
        assert!(is_loopback_url("http://[::1]:9/x"));
        assert!(!is_loopback_url(
            "https://openrouter.ai/api/alpha/decisions"
        ));
        assert!(!is_loopback_url("https://api.typesafe.ai/v1/systemone"));
    }

    #[test]
    fn a_negative_or_missing_cost_is_not_booked() {
        assert_eq!(read_cost(&json!({"usage": {"cost": -1.0}})), None);
        assert_eq!(read_cost(&json!({"usage": {}})), None);
        assert_eq!(read_cost(&json!({})), None);
        assert_eq!(read_cost(&json!({"usage": {"cost": 0.0000015}})), Some(2));
    }
}
