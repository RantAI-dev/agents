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
use tokio::sync::watch;
use tracing::{instrument, warn};
use url::Url;

use crate::circuit_breaker::{CircuitBreaker, ProviderModel};
use crate::deadlines::StreamDeadlines;
use crate::json_call::{JSON_CALL_ATTEMPTS, degrade_response_format};
use crate::json_repair::parse_json_response;
use crate::sse::{SseEvent, SseParser};
use crate::{TokenUsage, UsageSource};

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
}

impl LlmRequest {
    #[must_use]
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            api_key: api_key.into(),
            base_url: base_url.into(),
            messages: Vec::new(),
            tools: Vec::new(),
            extra_headers: BTreeMap::new(),
            response_format: None,
        }
    }

    #[must_use]
    pub fn with_response_format(mut self, format: JsonResponseFormat) -> Self {
        self.response_format = Some(format);
        self
    }

    fn body(&self) -> Value {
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
        }
        body
    }
}

#[derive(Debug, Clone)]
pub struct Cancel {
    rx: watch::Receiver<bool>,
    _keepalive: watch::Sender<bool>,
}

#[derive(Debug, Clone)]
pub struct CancelHandle {
    tx: watch::Sender<bool>,
}

impl CancelHandle {
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }
}

impl Cancel {
    #[must_use]
    pub fn never() -> Self {
        let (tx, rx) = watch::channel(false);
        Self { rx, _keepalive: tx }
    }

    #[must_use]
    pub fn channel() -> (CancelHandle, Self) {
        let (tx, rx) = watch::channel(false);
        (CancelHandle { tx: tx.clone() }, Self { rx, _keepalive: tx })
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow_and_update() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow_and_update() {
                return;
            }
        }
    }
}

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
                    format = degraded;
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
                StreamPhase::NeedConnect => match self.connect().await {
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
            lower.contains("response_format") || lower.contains("response format")
        })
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
            let endpoint = chat_completions_url(&url)?;
            let mut builder = http
                .post(endpoint)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", self.request.api_key),
                );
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
                SseEvent::Data(payload) => {
                    if !self.handle_payload(&payload) {
                        self.fail(LlmError::InvalidResponse);
                        return EventOutcome::Failed;
                    }
                }
                SseEvent::Done => return EventOutcome::Done,
            }
        }
        EventOutcome::Continue
    }

    fn handle_payload(&mut self, payload: &str) -> bool {
        let value: Value = match serde_json::from_str(payload) {
            Ok(value) => value,
            Err(_) => {
                warn!("provider sent an invalid event payload");
                return false;
            }
        };
        if value.get("error").is_some() {
            warn!("provider reported an error frame");
            return false;
        }
        if let Some(usage) = value.get("usage") {
            self.provider_usage = Some(parse_usage(usage));
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return true;
        };
        let Some(choice) = choices.first() else {
            return true;
        };
        let Some(delta) = choice.get("delta") else {
            return true;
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
        true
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
            .unwrap_or_else(|| self.estimated_usage());
        self.pending.push_back(Ok(LlmDelta::Usage(usage)));
        self.pending.push_back(Ok(LlmDelta::Done));
        self.state = StreamPhase::Finished;
        self.finished = true;
    }

    fn fail(&mut self, error: LlmError) {
        // A cancelled half-open probe must not leave the breaker stuck open forever.
        if self.admitted && !self.failure_recorded && error != LlmError::CircuitOpen {
            let key = ProviderModel::new(self.request.provider.clone(), self.request.model.clone());
            self.client.breaker.record_failure(&key);
            self.failure_recorded = true;
        }
        let usage = self
            .provider_usage
            .take()
            .unwrap_or_else(|| self.estimated_usage());
        self.pending.push_back(Ok(LlmDelta::Usage(usage)));
        self.pending.push_back(Err(error));
        self.state = StreamPhase::Finished;
        self.finished = true;
    }
}

fn estimated_usage_for(messages: &[Value], text: &str, tool_args: &str) -> TokenUsage {
    let serialized = serde_json::to_string(messages).unwrap_or_default();
    TokenUsage {
        input_tokens: estimate_tokens(&serialized),
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: estimate_tokens(text).saturating_add(estimate_tokens(tool_args)),
        reasoning_tokens: 0,
        source: UsageSource::Estimated,
    }
}

fn chat_completions_url(base: &Url) -> Result<Url, LlmError> {
    let mut url = base.clone();
    let mut path = url.path().to_owned();
    if !path.ends_with('/') {
        path.push('/');
    }
    url.set_path(&path);
    url.join("chat/completions")
        .map_err(|_| LlmError::InvalidResponse)
}

fn as_u64(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

fn parse_usage(value: &Value) -> TokenUsage {
    let input = value
        .get("prompt_tokens")
        .or_else(|| value.get("input_tokens"));
    let output = value
        .get("completion_tokens")
        .or_else(|| value.get("output_tokens"));
    let cached = value
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .or_else(|| value.get("cache_read_input_tokens"));
    let reasoning = value
        .get("completion_tokens_details")
        .and_then(|details| details.get("reasoning_tokens"))
        .or_else(|| value.get("reasoning_tokens"));
    TokenUsage {
        input_tokens: as_u64(input),
        cache_read_tokens: as_u64(cached),
        cache_write_tokens: as_u64(value.get("cache_creation_input_tokens")),
        output_tokens: as_u64(output),
        reasoning_tokens: as_u64(reasoning),
        source: UsageSource::Provider,
    }
}

/// Four characters per token is the standard character-based fallback estimate.
fn estimate_tokens(text: &str) -> u64 {
    let chars = u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
    chars.saturating_add(3) / 4
}

/// Keeps provider error bodies out of user-facing errors; only a bounded excerpt is logged.
async fn drain_error_body(mut response: reqwest::Response, limit: usize) -> String {
    let mut body = Vec::new();
    while body.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let room = limit.saturating_sub(body.len());
                let take = chunk.len().min(room);
                body.extend_from_slice(chunk.get(..take).unwrap_or(&[]));
            }
            Ok(None) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&body).chars().take(512).collect()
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
    fn fallback_chain_degrades_once_per_mode() {
        let schema = Some(JsonResponseFormat::schema("s", json!({})));
        let object = degrade_response_format(&schema).unwrap_or(None);
        assert_eq!(object, Some(JsonResponseFormat::JsonObject));
        assert_eq!(degrade_response_format(&object), Some(None));
        assert_eq!(degrade_response_format(&None), None);
    }
}
