//! OpenAI-compatible streaming provider client.
//!
//! Retries happen only before the first token; once content has been emitted the stream is never
//! replayed. Four independent deadlines bound every phase, and usage is always reported with a
//! source so a cancelled or usage-less stream cannot look like a free successful run.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agents_egress::{EgressError, EgressPolicy, build_pinned_client};
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use thiserror::Error;
use tracing::{instrument, warn};
use url::Url;

use crate::TokenUsage;
use crate::anthropic::{self, AnthropicEvent, StopReason};
use crate::circuit_breaker::{CircuitBreaker, ProviderModel};
use crate::deadlines::StreamDeadlines;
use crate::json_call::{JSON_CALL_ATTEMPTS, degrade_response_format};
use crate::json_repair::parse_json_response;
use crate::sse::{SseEvent, SseParser};
use crate::wire::{chat_completions_url, drain_error_body, estimated_usage_for, parse_usage};

pub use crate::anthropic::WireFormat;

pub use crate::json_call::{
    DEFAULT_JSON_FIRST_TOKEN_TIMEOUT, DEFAULT_JSON_TOTAL_DEADLINE, JsonCallError, JsonCallLimits,
    JsonCompletion, JsonResponseFormat, TextCompletion,
};

pub const DEFAULT_MAX_RETRIES: u32 = 2;
pub const DEFAULT_RETRY_BASE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallDelta {
    pub index: usize,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments_delta: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmDelta {
    Text(String),
    ToolCallDelta(ToolCallDelta),
    Usage(TokenUsage),
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LlmError {
    #[error("circuit breaker is open")]
    CircuitOpen,
    #[error("provider rate limited the request")]
    RateLimited,
    #[error("provider returned status {0}")]
    UpstreamStatus(u16),
    #[error("provider transport failure")]
    Transport,
    #[error("egress policy rejected the destination")]
    Egress,
    #[error("invalid provider response")]
    InvalidResponse,
    #[error("connection deadline exceeded")]
    ConnectionDeadline,
    #[error("first-token deadline exceeded")]
    FirstTokenDeadline,
    #[error("inter-chunk idle deadline exceeded")]
    IdleDeadline,
    #[error("overall run deadline exceeded")]
    OverallDeadline,
    #[error("stream ended before the done sentinel")]
    StreamTruncated,
    /// The model declined to answer. Not a provider failure, so it never trips the breaker.
    #[error("model refused the request")]
    Refused,
    /// The model stopped at its output limit; the answer is incomplete.
    #[error("model stopped at the output token limit")]
    MaxTokens,
    /// The provider reported an error frame inside an otherwise successful stream.
    #[error("provider reported an error mid-stream")]
    ProviderError,
    #[error("stream was cancelled")]
    Cancelled,
}

impl From<EgressError> for LlmError {
    fn from(error: EgressError) -> Self {
        warn!(egress_error = ?error, "provider destination rejected");
        Self::Egress
    }
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub provider: String,
    pub model: String,
    pub api_key: String,
    /// OpenAI-compatible base URL, with or without a trailing `/v1`.
    pub base_url: String,
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub extra_headers: BTreeMap<String, String>,
    /// Omitted from the body when `None`, so existing streaming requests are unchanged.
    pub response_format: Option<JsonResponseFormat>,
    /// Which provider protocol the request speaks. Resolved from the base URL unless overridden.
    pub wire_format: WireFormat,
    /// Anthropic requires an explicit cap; OpenAI-compatible providers ignore it when absent.
    pub max_tokens: u32,
    /// Whether a caller chose `max_tokens` with [`Self::with_max_tokens`]. Only then is the cap
    /// sent to an OpenAI-compatible provider: the Anthropic default above is not a limit any
    /// OpenAI-style model was configured with, and inventing one could exceed a model's own cap.
    pub(crate) max_tokens_explicit: bool,
    /// Ask for the answer without a reasoning pass (`LlmRequest::without_thinking`).
    pub(crate) skip_thinking: bool,
}

impl LlmRequest {
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        let base_url = base_url.into();
        let wire_format = WireFormat::resolve(&base_url);
        Self {
            provider: provider.into(),
            model: model.into(),
            api_key: api_key.into(),
            base_url,
            messages: Vec::new(),
            tools: Vec::new(),
            extra_headers: BTreeMap::new(),
            response_format: None,
            wire_format,
            max_tokens: anthropic::DEFAULT_MAX_TOKENS,
            max_tokens_explicit: false,
            skip_thinking: false,
        }
    }

    #[must_use]
    pub fn with_response_format(mut self, format: JsonResponseFormat) -> Self {
        self.response_format = Some(format);
        self
    }

    /// Forces a wire protocol, bypassing the environment and host detection.
    #[must_use]
    pub const fn with_wire_format(mut self, wire_format: WireFormat) -> Self {
        self.wire_format = wire_format;
        self
    }

    #[must_use]
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
        self.max_tokens_explicit = true;
        self
    }

    pub(crate) fn body(&self) -> Value {
        match self.wire_format {
            WireFormat::OpenAiChat => self.openai_body(),
            WireFormat::AnthropicMessages => anthropic::build_body(self),
        }
    }

    fn openai_body(&self) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": self.messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if let Some(object) = body.as_object_mut() {
            if !self.tools.is_empty() {
                object.insert("tools".to_owned(), Value::Array(self.tools.clone()));
            }
            if let Some(format) = &self.response_format {
                object.insert("response_format".to_owned(), format.to_body_value());
            }
            if self.skip_thinking {
                object.insert("thinking".to_owned(), json!({"type": "disabled"}));
            }
            if self.max_tokens_explicit {
                object.insert("max_tokens".to_owned(), json!(self.max_tokens));
            }
        }
        body
    }
}

pub use crate::cancel::{Cancel, CancelHandle};

#[derive(Debug, Clone)]
pub struct LlmClient {
    deadlines: StreamDeadlines,
    breaker: Arc<CircuitBreaker>,
    egress_policy: EgressPolicy,
    max_retries: u32,
    retry_base: Duration,
    allow_loopback_for_tests: bool,
}

#[derive(Debug, Clone)]
pub struct LlmClientBuilder {
    deadlines: StreamDeadlines,
    breaker: Arc<CircuitBreaker>,
    egress_policy: EgressPolicy,
    max_retries: u32,
    retry_base: Duration,
    allow_loopback_for_tests: bool,
}

impl Default for LlmClientBuilder {
    fn default() -> Self {
        Self {
            deadlines: StreamDeadlines::default(),
            breaker: Arc::new(CircuitBreaker::default()),
            egress_policy: EgressPolicy::default(),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base: DEFAULT_RETRY_BASE,
            allow_loopback_for_tests: false,
        }
    }
}

impl LlmClientBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn deadlines(mut self, deadlines: StreamDeadlines) -> Self {
        self.deadlines = deadlines;
        self
    }

    #[must_use]
    pub fn circuit_breaker(mut self, breaker: Arc<CircuitBreaker>) -> Self {
        self.breaker = breaker;
        self
    }

    #[must_use]
    pub const fn egress_policy(mut self, policy: EgressPolicy) -> Self {
        self.egress_policy = policy;
        self
    }

    #[must_use]
    pub const fn max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    #[must_use]
    pub const fn retry_base(mut self, retry_base: Duration) -> Self {
        self.retry_base = retry_base;
        self
    }

    /// Bypasses DNS pinning and private-address refusal for in-process stub tests only.
    /// Production callers must never enable this.
    #[must_use]
    pub const fn allow_loopback_for_tests(mut self) -> Self {
        self.allow_loopback_for_tests = true;
        self
    }

    #[must_use]
    pub fn build(self) -> LlmClient {
        LlmClient {
            deadlines: self.deadlines,
            breaker: self.breaker,
            egress_policy: self.egress_policy,
            max_retries: self.max_retries,
            retry_base: self.retry_base,
            allow_loopback_for_tests: self.allow_loopback_for_tests,
        }
    }
}

impl LlmClient {
    #[must_use]
    pub fn builder() -> LlmClientBuilder {
        LlmClientBuilder::new()
    }

    #[must_use]
    pub fn circuit_breaker(&self) -> Arc<CircuitBreaker> {
        Arc::clone(&self.breaker)
    }

    /// Runs one bounded, non-interactive completion and returns the parsed JSON plus token usage.
    ///
    /// The stream is drained, never surfaced: side calls only need the verdict. When the provider
    /// rejects the requested `response_format` with a 4xx, the call degrades once to
    /// `json_object` and once to prompt-only JSON, all inside the same total deadline. Parsing is
    /// strict first and then the shared extract-and-repair path.
    ///
    /// # Errors
    /// Returns [`JsonCallError::Timeout`] when a deadline expires, [`JsonCallError::Http`] for a
    /// provider status, [`JsonCallError::Transport`] for a network or policy failure,
    /// [`JsonCallError::Parse`] when no JSON can be recovered, and [`JsonCallError::Cancelled`]
    /// when cancellation wins.
    #[instrument(skip_all, fields(provider = %request.provider, model = %request.model))]
    pub async fn complete_json(
        &self,
        request: &LlmRequest,
        limits: JsonCallLimits,
    ) -> Result<JsonCompletion, JsonCallError> {
        let started = Instant::now();
        let mut format = request.response_format.clone();
        let mut attempts: u8 = 0;
        loop {
            attempts = attempts.saturating_add(1);
            let remaining = limits.overall_deadline.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(JsonCallError::Timeout);
            }
            let deadline = StreamDeadlines {
                first_token_timeout: limits.first_token_timeout.min(remaining),
                inter_chunk_idle_timeout: self.deadlines.inter_chunk_idle_timeout.min(remaining),
                overall_run_deadline: remaining,
                ..self.deadlines
            };
            let mut attempt_request = request.clone();
            attempt_request.response_format = format.clone();
            let mut stream = LlmClient {
                deadlines: deadline,
                ..self.clone()
            }
            .stream(attempt_request, Cancel::never());

            let mut text = String::new();
            let mut usage = None;
            let mut failure = None;
            while let Some(delta) = stream.next_delta().await {
                match delta {
                    Ok(LlmDelta::Text(part)) => text.push_str(&part),
                    Ok(LlmDelta::Usage(reported)) => usage = Some(reported),
                    Ok(LlmDelta::Done) => break,
                    Ok(LlmDelta::ToolCallDelta(_)) => {}
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }

            if let Some(error) = failure {
                let mapped = JsonCallError::from_stream(error);
                let rejected_format =
                    mapped.is_format_rejection() && stream.rejection_mentions_response_format();
                if rejected_format
                    && attempts < JSON_CALL_ATTEMPTS
                    && let Some(degraded) = degrade_response_format(&format)
                {
                    warn!(
                        attempts,
                        "provider rejected the response format; retrying a simpler JSON mode"
                    );
                    // Anthropic has no `json_object` mode, so the schema degrades straight to
                    // prompt-only JSON instead of sending an empty middle attempt.
                    let anthropic_object_mode = request.wire_format
                        == WireFormat::AnthropicMessages
                        && matches!(degraded, Some(JsonResponseFormat::JsonObject));
                    format = if anthropic_object_mode {
                        None
                    } else {
                        degraded
                    };
                    continue;
                }
                warn!(error = ?mapped, attempts, "side JSON call failed");
                return Err(mapped);
            }

            let Some(value) = parse_json_response(&text) else {
                warn!(
                    attempts,
                    bytes = text.len(),
                    "side JSON call returned no parseable JSON"
                );
                return Err(JsonCallError::Parse);
            };
            let usage = usage.unwrap_or_else(|| estimated_usage_for(&request.messages, &text, ""));
            return Ok(JsonCompletion { value, usage });
        }
    }

    /// Runs one bounded completion and returns its text plus token usage.
    ///
    /// This is the non-JSON sibling of [`Self::complete_json`], for side calls whose contract is a
    /// short piece of text rather than a document (a safety model's `Safety: …` verdict). It makes
    /// exactly one attempt: there is no response-format fallback to degrade through.
    ///
    /// # Errors
    /// Returns [`JsonCallError::Timeout`] when either deadline expires, [`JsonCallError::Http`] for
    /// a provider status, [`JsonCallError::Transport`] for a network or egress failure,
    /// [`JsonCallError::Parse`] when the stream ends without its done sentinel, and
    /// [`JsonCallError::Cancelled`] when cancellation wins.
    #[instrument(skip_all, fields(provider = %request.provider, model = %request.model))]
    pub async fn complete_text(
        &self,
        request: &LlmRequest,
        limits: JsonCallLimits,
    ) -> Result<TextCompletion, JsonCallError> {
        let remaining = limits.overall_deadline;
        if remaining.is_zero() {
            return Err(JsonCallError::Timeout);
        }
        let deadline = StreamDeadlines {
            first_token_timeout: limits.first_token_timeout.min(remaining),
            inter_chunk_idle_timeout: self.deadlines.inter_chunk_idle_timeout.min(remaining),
            overall_run_deadline: remaining,
            ..self.deadlines
        };
        let mut stream = LlmClient {
            deadlines: deadline,
            ..self.clone()
        }
        .stream(request.clone(), Cancel::never());

        let mut text = String::new();
        let mut usage = None;
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => text.push_str(&part),
                Ok(LlmDelta::Usage(reported)) => usage = Some(reported),
                Ok(LlmDelta::Done) => break,
                Ok(LlmDelta::ToolCallDelta(_)) => {}
                Err(error) => {
                    let mapped = JsonCallError::from_stream(error);
                    warn!(error = ?mapped, "side text call failed");
                    return Err(mapped);
                }
            }
        }
        let usage = usage.unwrap_or_else(|| estimated_usage_for(&request.messages, &text, ""));
        Ok(TextCompletion { text, usage })
    }

    /// Starts a stream. The returned value borrows neither the client nor the request.
    #[must_use]
    pub fn stream(&self, request: LlmRequest, cancel: Cancel) -> LlmStream {
        let overall_deadline = Instant::now()
            .checked_add(self.deadlines.overall_run_deadline)
            .unwrap_or_else(Instant::now);
        LlmStream {
            client: self.clone(),
            request,
            cancel,
            parser: SseParser::new(),
            pending: VecDeque::new(),
            state: StreamPhase::NeedConnect,
            response: None,
            overall_deadline,
            first_token_at: overall_deadline,
            attempts: 0,
            admitted: false,
            failure_recorded: false,
            seen_token: false,
            text: String::new(),
            tool_args: String::new(),
            provider_usage: None,
            rejection: None,
            anthropic: anthropic::StreamState::default(),
            stop_reason: None,
            finished: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamPhase {
    NeedConnect,
    Reading,
    Finished,
}

enum ChunkOutcome {
    Chunk(Result<Option<Vec<u8>>, reqwest::Error>),
    Idle,
    FirstTokenDeadline,
    OverallDeadline,
    Cancelled,
}

enum EventOutcome {
    Continue,
    Done,
    Failed,
}

enum PayloadOutcome {
    Continue,
    Done,
    Failed,
}

#[derive(Debug)]
pub struct LlmStream {
    client: LlmClient,
    request: LlmRequest,
    cancel: Cancel,
    parser: SseParser,
    pending: VecDeque<Result<LlmDelta, LlmError>>,
    state: StreamPhase,
    response: Option<reqwest::Response>,
    overall_deadline: Instant,
    first_token_at: Instant,
    attempts: u32,
    admitted: bool,
    failure_recorded: bool,
    seen_token: bool,
    text: String,
    tool_args: String,
    provider_usage: Option<TokenUsage>,
    /// Bounded excerpt of the last non-success response, kept only to classify the rejection.
    rejection: Option<String>,
    anthropic: anthropic::StreamState,
    stop_reason: Option<StopReason>,
    finished: bool,
}

impl LlmStream {
    /// Yields the next delta, or `None` once `Done`/an error has been delivered.
    pub async fn next_delta(&mut self) -> Option<Result<LlmDelta, LlmError>> {
        loop {
            if let Some(delta) = self.pending.pop_front() {
                return Some(delta);
            }
            if self.finished {
                return None;
            }
            if self.cancel.is_cancelled() {
                self.fail(LlmError::Cancelled);
                continue;
            }
            if Instant::now() >= self.overall_deadline {
                self.fail(LlmError::OverallDeadline);
                continue;
            }
            match self.state {
                StreamPhase::NeedConnect => match self.connect_unless_cancelled().await {
                    Ok(response) => {
                        let now = Instant::now();
                        self.first_token_at = now
                            .checked_add(self.client.deadlines.first_token_timeout)
                            .unwrap_or(now)
                            .min(self.overall_deadline);
                        self.response = Some(response);
                        self.state = StreamPhase::Reading;
                    }
                    Err(error) => self.fail(error),
                },
                StreamPhase::Reading => self.read_chunk().await,
                StreamPhase::Finished => {
                    self.finished = true;
                }
            }
        }
    }

    /// Whether the provider blamed the requested `response_format` in its rejection body.
    ///
    /// Best-effort on purpose: the excerpt is bounded and the phrase differs per provider, so the
    /// fallback is only taken when the text says so. A wrong negative costs one failed side call,
    /// never a wrong result.
    #[must_use]
    pub fn rejection_mentions_response_format(&self) -> bool {
        self.rejection.as_deref().is_some_and(|detail| {
            let lower = detail.to_ascii_lowercase();
            lower.contains("response_format")
                || lower.contains("response format")
                || lower.contains("output_config")
        })
    }

    /// A model may think for a long time before its response headers arrive, so waiting for them
    /// has to stop on a cancellation just like reading the stream does.
    async fn connect_unless_cancelled(&mut self) -> Result<reqwest::Response, LlmError> {
        let cancel = self.cancel.clone();
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(LlmError::Cancelled),
            connected = self.connect() => connected,
        }
    }

    async fn connect(&mut self) -> Result<reqwest::Response, LlmError> {
        let key = ProviderModel::new(self.request.provider.clone(), self.request.model.clone());
        loop {
            if Instant::now() >= self.overall_deadline {
                return Err(LlmError::OverallDeadline);
            }
            if self.client.breaker.check(&key).is_err() {
                return Err(LlmError::CircuitOpen);
            }
            self.admitted = true;
            self.failure_recorded = false;
            let (http, url) = self.build_http_client().await?;
            let mut builder = http
                .post(match self.request.wire_format {
                    WireFormat::OpenAiChat => chat_completions_url(&url)?,
                    WireFormat::AnthropicMessages => anthropic::messages_url(&url)?,
                })
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(reqwest::header::ACCEPT, "text/event-stream");
            builder = match self.request.wire_format {
                WireFormat::OpenAiChat => builder.header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", self.request.api_key),
                ),
                WireFormat::AnthropicMessages => builder
                    .header("x-api-key", self.request.api_key.as_str())
                    .header("anthropic-version", anthropic::ANTHROPIC_VERSION),
            };
            for (name, value) in &self.request.extra_headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let body = self.request.body();
            let budget = self.client.deadlines.first_token_timeout.min(
                self.overall_deadline
                    .saturating_duration_since(Instant::now()),
            );
            let sent = tokio::time::timeout(budget, builder.json(&body).send()).await;
            let response = match sent {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    warn!(error = ?error, "provider transport failed before first token");
                    if !self.backoff_for_retry(&key).await? {
                        return Err(LlmError::Transport);
                    }
                    continue;
                }
                Err(_) => {
                    if Instant::now() >= self.overall_deadline {
                        return Err(LlmError::OverallDeadline);
                    }
                    return Err(LlmError::FirstTokenDeadline);
                }
            };
            let status = response.status();
            if !status.is_success() {
                let code = status.as_u16();
                let detail = drain_error_body(response, 1024).await;
                warn!(status = code, detail = %detail, "provider rejected the request");
                self.rejection = Some(detail);
                if code != 429 && !(500..600).contains(&code) {
                    self.client.breaker.record_failure(&key);
                    self.failure_recorded = true;
                    return Err(LlmError::UpstreamStatus(code));
                }
                let error = if code == 429 {
                    LlmError::RateLimited
                } else {
                    LlmError::UpstreamStatus(code)
                };
                if !self.backoff_for_retry(&key).await? {
                    return Err(error);
                }
                continue;
            }
            self.client.breaker.record_success(&key);
            return Ok(response);
        }
    }

    /// Retries only before any token has been emitted; `max_retries` counts extra attempts.
    /// Returns `true` when the caller should reconnect.
    async fn backoff_for_retry(&mut self, key: &ProviderModel) -> Result<bool, LlmError> {
        self.client.breaker.record_failure(key);
        self.failure_recorded = true;
        if self.attempts >= self.client.max_retries {
            return Ok(false);
        }
        self.attempts = self.attempts.saturating_add(1);
        let exponent = self.attempts.min(4);
        let backoff = self.client.retry_base.saturating_mul(1_u32 << exponent);
        if backoff
            > self
                .overall_deadline
                .saturating_duration_since(Instant::now())
        {
            return Err(LlmError::OverallDeadline);
        }
        tokio::time::sleep(backoff).await;
        Ok(true)
    }

    async fn build_http_client(&self) -> Result<(reqwest::Client, Url), LlmError> {
        if self.client.allow_loopback_for_tests {
            let http = reqwest::Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(self.client.deadlines.connect_timeout)
                .build()
                .map_err(|_| LlmError::Transport)?;
            let url = Url::parse(&self.request.base_url).map_err(|_| LlmError::InvalidResponse)?;
            return Ok((http, url));
        }
        let mut policy = self.client.egress_policy.clone();
        policy.connect_timeout = self.client.deadlines.connect_timeout;
        policy.request_timeout = self.client.deadlines.overall_run_deadline;
        Ok(build_pinned_client(&self.request.base_url, &policy).await?)
    }

    async fn read_chunk(&mut self) {
        let Some(response) = self.response.as_mut() else {
            self.fail(LlmError::InvalidResponse);
            return;
        };
        let idle = self.client.deadlines.inter_chunk_idle_timeout;
        let first_token_at = self.first_token_at;
        let overall_deadline = self.overall_deadline;
        let cancel = self.cancel.clone();
        let seen_token = self.seen_token;
        let outcome = tokio::select! {
            result = response.chunk() => {
                ChunkOutcome::Chunk(result.map(|maybe| maybe.map(|bytes| bytes.to_vec())))
            }
            () = tokio::time::sleep(idle) => ChunkOutcome::Idle,
            () = tokio::time::sleep_until(first_token_at.into()), if !seen_token => {
                ChunkOutcome::FirstTokenDeadline
            }
            () = tokio::time::sleep_until(overall_deadline.into()) => ChunkOutcome::OverallDeadline,
            () = cancel.cancelled() => ChunkOutcome::Cancelled,
        };
        match outcome {
            ChunkOutcome::Chunk(Ok(Some(bytes))) => {
                let events = match self.parser.push(&bytes) {
                    Ok(events) => events,
                    Err(_) => {
                        self.fail(LlmError::InvalidResponse);
                        return;
                    }
                };
                match self.handle_events(events) {
                    EventOutcome::Done => self.finalize(true),
                    EventOutcome::Failed | EventOutcome::Continue => {}
                }
            }
            ChunkOutcome::Chunk(Ok(None)) => {
                let events = match self.parser.finish() {
                    Ok(events) => events,
                    Err(_) => {
                        self.fail(LlmError::InvalidResponse);
                        return;
                    }
                };
                match self.handle_events(events) {
                    EventOutcome::Done => self.finalize(true),
                    EventOutcome::Failed => {}
                    EventOutcome::Continue => self.finalize(false),
                }
            }
            ChunkOutcome::Chunk(Err(error)) => {
                warn!(error = ?error, "provider stream failed");
                if !self.seen_token {
                    let key = ProviderModel::new(
                        self.request.provider.clone(),
                        self.request.model.clone(),
                    );
                    match self.backoff_for_retry(&key).await {
                        Ok(true) => {
                            self.response = None;
                            self.state = StreamPhase::NeedConnect;
                            return;
                        }
                        Ok(false) => self.fail(LlmError::Transport),
                        Err(retry_error) => self.fail(retry_error),
                    }
                    return;
                }
                self.fail(LlmError::Transport);
            }
            ChunkOutcome::Idle => self.fail(LlmError::IdleDeadline),
            ChunkOutcome::FirstTokenDeadline => self.fail(LlmError::FirstTokenDeadline),
            ChunkOutcome::OverallDeadline => self.fail(LlmError::OverallDeadline),
            ChunkOutcome::Cancelled => self.fail(LlmError::Cancelled),
        }
    }

    fn handle_events(&mut self, events: Vec<SseEvent>) -> EventOutcome {
        for event in events {
            match event {
                SseEvent::Data(payload) => match self.handle_payload(&payload) {
                    PayloadOutcome::Continue => {}
                    PayloadOutcome::Done => return EventOutcome::Done,
                    PayloadOutcome::Failed => return EventOutcome::Failed,
                },
                SseEvent::Done => return EventOutcome::Done,
            }
        }
        EventOutcome::Continue
    }

    fn handle_payload(&mut self, payload: &str) -> PayloadOutcome {
        match self.request.wire_format {
            WireFormat::OpenAiChat => self.handle_openai_payload(payload),
            WireFormat::AnthropicMessages => self.handle_anthropic_payload(payload),
        }
    }

    fn handle_openai_payload(&mut self, payload: &str) -> PayloadOutcome {
        let value: Value = match serde_json::from_str(payload) {
            Ok(value) => value,
            Err(_) => {
                warn!("provider sent an invalid event payload");
                self.fail(LlmError::InvalidResponse);
                return PayloadOutcome::Failed;
            }
        };
        if value.get("error").is_some() {
            warn!("provider reported an error frame");
            self.fail(LlmError::InvalidResponse);
            return PayloadOutcome::Failed;
        }
        if let Some(usage) = value.get("usage") {
            self.provider_usage = Some(parse_usage(usage));
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return PayloadOutcome::Continue;
        };
        let Some(choice) = choices.first() else {
            return PayloadOutcome::Continue;
        };
        let Some(delta) = choice.get("delta") else {
            return PayloadOutcome::Continue;
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            self.text.push_str(text);
            self.seen_token = true;
            self.pending.push_back(Ok(LlmDelta::Text(text.to_owned())));
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                self.handle_tool_delta(call);
            }
        }
        // The OpenAI equivalents of Anthropic's `max_tokens` / `refusal` stops: the text above
        // stays delivered, but the answer is typed incomplete/refused, never a clean finish.
        match choice.get("finish_reason").and_then(Value::as_str) {
            Some("length") => {
                self.finish_with(LlmError::MaxTokens, false);
                PayloadOutcome::Failed
            }
            Some("content_filter") => {
                self.finish_with(LlmError::Refused, false);
                PayloadOutcome::Failed
            }
            _ => PayloadOutcome::Continue,
        }
    }

    fn handle_anthropic_payload(&mut self, payload: &str) -> PayloadOutcome {
        let events = match self.anthropic.handle(payload) {
            Ok(events) => events,
            Err(()) => {
                warn!("provider reported an error frame");
                self.fail(LlmError::ProviderError);
                return PayloadOutcome::Failed;
            }
        };
        for event in events {
            match event {
                AnthropicEvent::Text(text) => {
                    self.text.push_str(&text);
                    self.seen_token = true;
                    self.pending.push_back(Ok(LlmDelta::Text(text)));
                }
                AnthropicEvent::ToolStart { index, id, name } => {
                    self.pending
                        .push_back(Ok(LlmDelta::ToolCallDelta(ToolCallDelta {
                            index,
                            id: Some(id),
                            name: Some(name),
                            arguments_delta: String::new(),
                        })));
                }
                AnthropicEvent::ToolArgs { index, delta } => {
                    self.tool_args.push_str(&delta);
                    self.seen_token = true;
                    self.pending
                        .push_back(Ok(LlmDelta::ToolCallDelta(ToolCallDelta {
                            index,
                            id: None,
                            name: None,
                            arguments_delta: delta,
                        })));
                }
                AnthropicEvent::Stop(reason) => self.stop_reason = Some(reason),
                AnthropicEvent::MessageStop => match self.stop_reason {
                    Some(StopReason::Refusal) => {
                        self.finish_with(LlmError::Refused, false);
                        return PayloadOutcome::Failed;
                    }
                    Some(StopReason::MaxTokens) => {
                        self.finish_with(LlmError::MaxTokens, false);
                        return PayloadOutcome::Failed;
                    }
                    _ => return PayloadOutcome::Done,
                },
            }
        }
        PayloadOutcome::Continue
    }

    fn handle_tool_delta(&mut self, call: &Value) {
        let raw_index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
        let index = usize::try_from(raw_index).unwrap_or(usize::MAX);
        let id = call.get("id").and_then(Value::as_str).map(str::to_owned);
        let function = call.get("function");
        let name = function
            .and_then(|value| value.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let arguments = function
            .and_then(|value| value.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if arguments.is_empty() && id.is_none() && name.is_none() {
            return;
        }
        if !arguments.is_empty() {
            self.tool_args.push_str(arguments);
            self.seen_token = true;
        }
        self.pending
            .push_back(Ok(LlmDelta::ToolCallDelta(ToolCallDelta {
                index,
                id,
                name,
                arguments_delta: arguments.to_owned(),
            })));
    }

    fn estimated_usage(&self) -> TokenUsage {
        estimated_usage_for(&self.request.messages, &self.text, &self.tool_args)
    }

    fn finalize(&mut self, completed: bool) {
        if !completed {
            self.fail(LlmError::StreamTruncated);
            return;
        }
        let usage = self
            .provider_usage
            .take()
            .or_else(|| self.anthropic.usage())
            .unwrap_or_else(|| self.estimated_usage());
        self.pending.push_back(Ok(LlmDelta::Usage(usage)));
        self.pending.push_back(Ok(LlmDelta::Done));
        self.state = StreamPhase::Finished;
        self.finished = true;
    }

    fn fail(&mut self, error: LlmError) {
        self.finish_with(error, true);
    }

    fn finish_with(&mut self, error: LlmError, record_breaker_failure: bool) {
        // A cancelled half-open probe must not leave the breaker stuck open forever.
        if record_breaker_failure
            && self.admitted
            && !self.failure_recorded
            && error != LlmError::CircuitOpen
        {
            let key = ProviderModel::new(self.request.provider.clone(), self.request.model.clone());
            self.client.breaker.record_failure(&key);
            self.failure_recorded = true;
        }
        // Cancelled before any request left: nothing was consumed, so nothing is reported.
        if self.admitted || error != LlmError::Cancelled {
            let usage = self
                .provider_usage
                .take()
                .or_else(|| self.anthropic.usage())
                .unwrap_or_else(|| self.estimated_usage());
            self.pending.push_back(Ok(LlmDelta::Usage(usage)));
        }
        self.pending.push_back(Err(error));
        self.state = StreamPhase::Finished;
        self.finished = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> LlmRequest {
        let mut request = LlmRequest::new("p", "m", "http://127.0.0.1:1/v1", "k");
        request.messages = vec![json!({"role": "user", "content": "hi"})];
        request
    }

    #[test]
    fn body_without_response_format_is_unchanged() {
        let expected = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        assert_eq!(request().body(), expected);
    }

    #[test]
    fn body_carries_json_schema_and_json_object_formats() {
        let schema = json!({
            "type": "object",
            "properties": {"verdict": {"type": "string"}},
            "required": ["verdict"],
            "additionalProperties": false,
        });
        let strict = request()
            .with_response_format(JsonResponseFormat::schema("decision", schema.clone()))
            .body();
        assert_eq!(
            strict.get("response_format"),
            Some(&json!({
                "type": "json_schema",
                "json_schema": {"name": "decision", "schema": schema, "strict": true},
            }))
        );
        let object = request()
            .with_response_format(JsonResponseFormat::JsonObject)
            .body();
        assert_eq!(
            object.get("response_format"),
            Some(&json!({"type": "json_object"}))
        );
    }

    #[test]
    fn openai_body_sends_max_tokens_only_when_a_caller_chose_one() {
        assert!(request().body().get("max_tokens").is_none());
        let chosen = request().with_max_tokens(4096).body();
        assert_eq!(chosen.get("max_tokens"), Some(&json!(4096)));
    }

    fn openai_stream() -> LlmStream {
        LlmClient::builder()
            .allow_loopback_for_tests()
            .build()
            .stream(request(), Cancel::never())
    }

    #[test]
    fn openai_length_finish_is_a_typed_truncation_after_the_partial_text() {
        let mut stream = openai_stream();
        let payload = json!({
            "choices": [{
                "delta": {"content": "half an ans"},
                "finish_reason": "length"
            }]
        })
        .to_string();
        assert!(matches!(
            stream.handle_openai_payload(&payload),
            PayloadOutcome::Failed
        ));
        let pending: Vec<Result<LlmDelta, LlmError>> = stream.pending.drain(..).collect();
        assert_eq!(
            pending.first(),
            Some(&Ok(LlmDelta::Text("half an ans".to_owned())))
        );
        assert!(matches!(pending.last(), Some(Err(LlmError::MaxTokens))));
    }

    #[test]
    fn openai_content_filter_finish_is_a_typed_refusal() {
        let mut stream = openai_stream();
        let payload = json!({
            "choices": [{"delta": {"content": ""}, "finish_reason": "content_filter"}]
        })
        .to_string();
        assert!(matches!(
            stream.handle_openai_payload(&payload),
            PayloadOutcome::Failed
        ));
        assert!(
            stream
                .pending
                .iter()
                .any(|delta| matches!(delta, Err(LlmError::Refused)))
        );
    }

    #[test]
    fn openai_stop_tool_calls_and_missing_finish_reasons_stay_normal() {
        for payload in [
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "stop"}]}),
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [{"delta": {"content": "x"}}]}),
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": null}]}),
        ] {
            let mut stream = openai_stream();
            assert!(
                matches!(
                    stream.handle_openai_payload(&payload.to_string()),
                    PayloadOutcome::Continue
                ),
                "payload {payload} must stay a normal stream"
            );
            assert!(
                stream.pending.iter().all(|delta| delta.is_ok()),
                "payload {payload} must not carry a typed failure"
            );
        }
    }
}
