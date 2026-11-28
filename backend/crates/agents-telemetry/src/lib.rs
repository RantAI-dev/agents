//! Nonblocking OTel-native GenAI observability isolated to composition roots only.
//!
//! Domain crates depend ONLY on `tracing`. This crate enforces:
//! - Strict attribute allowlist + Incognito suppression (zero prompts/tool args/PII).
//! - Bounded drop-on-full batch queue with `<= 2s` shutdown flush (never blocks requests).
//! - Pinned `gen_ai.*` Semantic Convention constants and low-cardinality metric labels.

use std::time::Duration;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry::{Context, KeyValue, Value};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{
    BatchConfigBuilder, BatchSpanProcessor, SdkTracerProvider, Span, SpanData, SpanProcessor,
};
use thiserror::Error;

/// Pinned OTel GenAI Semantic Convention attribute names & schema URL.
pub mod genai {
    pub const SCHEMA_URL: &str = "https://opentelemetry.io/schemas/1.30.0";
    pub const OPERATION_NAME: &str = "gen_ai.operation.name";
    pub const SYSTEM: &str = "gen_ai.system";
    pub const REQUEST_MODEL: &str = "gen_ai.request.model";
    pub const USAGE_INPUT_TOKENS: &str = "gen_ai.usage.input_tokens";
    pub const USAGE_OUTPUT_TOKENS: &str = "gen_ai.usage.output_tokens";
    pub const ERROR_TYPE: &str = "error.type";
    pub const HTTP_ROUTE: &str = "http.route";
    pub const TENANT_ID: &str = "rantai.tenant_id";
    pub const RUN_ID: &str = "rantai.run_id";
    pub const SESSION_ID: &str = "rantai.session_id";
    pub const INCOGNITO: &str = "rantai.incognito";
}

/// Only these attribute keys may ever leave the process on telemetry spans.
pub const ALLOWED_SPAN_ATTRIBUTES: &[&str] = &[
    genai::OPERATION_NAME,
    genai::SYSTEM,
    genai::REQUEST_MODEL,
    genai::USAGE_INPUT_TOKENS,
    genai::USAGE_OUTPUT_TOKENS,
    genai::ERROR_TYPE,
    genai::HTTP_ROUTE,
    genai::TENANT_ID,
    genai::RUN_ID,
    genai::SESSION_ID,
    genai::INCOGNITO,
    "rantai.edition",
    "rantai.plan_tier",
];

#[derive(Debug, Error)]
pub enum TelemetryError {
    #[error("failed to initialize OTLP exporter")]
    Init,
}

#[derive(Debug, Clone)]
pub struct TelemetryConfig {
    pub service_name: String,
    pub otlp_endpoint: Option<String>,
    pub export_timeout: Duration,
    pub max_queue_size: usize,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            service_name: "agents-server".to_owned(),
            otlp_endpoint: None,
            export_timeout: Duration::from_secs(2),
            max_queue_size: 2048,
        }
    }
}

#[must_use]
fn is_allowed_attribute(key: &str, is_incognito: bool) -> bool {
    ALLOWED_SPAN_ATTRIBUTES.contains(&key)
        && (!is_incognito || !matches!(key, genai::SESSION_ID | genai::RUN_ID))
}

/// Filters span attributes through the strict allowlist and strips session/run identifiers in
/// Incognito mode so prompts, tool arguments, and sensitive errors can never leak.
#[must_use]
pub fn sanitize_attributes(attrs: &[(&str, String)], is_incognito: bool) -> Vec<(String, String)> {
    attrs
        .iter()
        .filter(|(k, _)| is_allowed_attribute(k, is_incognito))
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

/// OTel `SpanProcessor` wrapper that enforces [`ALLOWED_SPAN_ATTRIBUTES`] and Incognito ID
/// suppression on every span and span event before delegating to the inner exporter processor.
#[derive(Debug)]
pub struct SanitizingSpanProcessor<P: SpanProcessor> {
    inner: P,
}

impl<P: SpanProcessor> SanitizingSpanProcessor<P> {
    #[must_use]
    pub const fn new(inner: P) -> Self {
        Self { inner }
    }
}

impl<P: SpanProcessor> SpanProcessor for SanitizingSpanProcessor<P> {
    fn on_start(&self, span: &mut Span, cx: &Context) {
        self.inner.on_start(span, cx);
    }

    fn on_end(&self, mut span: SpanData) {
        let is_incognito = span.attributes.iter().any(|kv| {
            kv.key.as_str() == genai::INCOGNITO
                && (matches!(&kv.value, Value::Bool(true))
                    || matches!(&kv.value, Value::String(s) if s.as_str().eq_ignore_ascii_case("true")))
        });
        span.attributes
            .retain(|kv| is_allowed_attribute(kv.key.as_str(), is_incognito));
        // L1 hardening: scrub free-text error status descriptions, span event names, and link attrs.
        if let opentelemetry::trace::Status::Error { .. } = span.status {
            span.status = opentelemetry::trace::Status::error("redacted");
        }
        for event in &mut span.events.events {
            event.name = std::borrow::Cow::Borrowed("event");
            event
                .attributes
                .retain(|kv| is_allowed_attribute(kv.key.as_str(), is_incognito));
        }
        for link in &mut span.links.links {
            link.attributes
                .retain(|kv| is_allowed_attribute(kv.key.as_str(), is_incognito));
        }
        self.inner.on_end(span);
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.inner.shutdown()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

/// Handle owning the OTel tracer provider so SIGTERM flushes with a hard 2-second cap.
pub struct TelemetryGuard {
    provider: Option<SdkTracerProvider>,
}

impl TelemetryGuard {
    /// Initializes a nonblocking OTLP HTTP/protobuf tracer provider when `otlp_endpoint` is set.
    ///
    /// # Errors
    /// Returns `TelemetryError::Init` if exporter configuration is invalid.
    pub fn init(config: &TelemetryConfig) -> Result<Self, TelemetryError> {
        let Some(endpoint) = &config.otlp_endpoint else {
            return Ok(Self { provider: None });
        };

        let exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .with_endpoint(endpoint.clone())
            .with_timeout(config.export_timeout)
            .build()
            .map_err(|_| TelemetryError::Init)?;

        let batch_cfg = BatchConfigBuilder::default()
            .with_max_queue_size(config.max_queue_size)
            .with_scheduled_delay(Duration::from_millis(500))
            .build();
        let batch_processor = BatchSpanProcessor::builder(exporter)
            .with_batch_config(batch_cfg)
            .build();
        let processor = SanitizingSpanProcessor::new(batch_processor);

        let provider = SdkTracerProvider::builder()
            .with_resource(
                Resource::builder()
                    .with_service_name(config.service_name.clone())
                    .with_attribute(KeyValue::new("telemetry.schema_url", genai::SCHEMA_URL))
                    .build(),
            )
            .with_span_processor(processor)
            .build();

        let _tracer = provider.tracer("agents-telemetry");
        Ok(Self {
            provider: Some(provider),
        })
    }

    /// Best-effort bounded flush on shutdown; never blocks longer than `max_wait`.
    pub async fn shutdown_bounded(self, max_wait: Duration) {
        if let Some(provider) = self.provider {
            let _ = tokio::time::timeout(
                max_wait,
                tokio::task::spawn_blocking(move || {
                    let _ = provider.shutdown();
                }),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use opentelemetry::trace::Tracer;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn canary_leak_test_blocks_prompts_args_and_incognito_ids() {
        let canary = "CANARY_SECRET_PROMPT_9f8e7d6c";
        let raw = vec![
            (genai::OPERATION_NAME, "chat".to_owned()),
            (genai::SESSION_ID, "sess-123".to_owned()),
            (genai::RUN_ID, "run-456".to_owned()),
            ("gen_ai.prompt", canary.to_owned()),
            ("tool.arguments", canary.to_owned()),
            ("raw.error", canary.to_owned()),
        ];

        let normal = sanitize_attributes(&raw, false);
        assert!(normal.iter().all(|(_, v)| !v.contains(canary)));
        assert!(normal.iter().any(|(k, _)| k == genai::SESSION_ID));

        let incognito = sanitize_attributes(&raw, true);
        assert!(incognito.iter().all(|(_, v)| !v.contains(canary)));
        assert!(
            incognito
                .iter()
                .all(|(k, _)| k != genai::SESSION_ID && k != genai::RUN_ID)
        );
    }

    #[test]
    fn sanitizing_span_processor_strips_pii_and_incognito_ids_on_export() {
        use opentelemetry::trace::Span as _;
        use std::sync::{Arc, Mutex};

        #[derive(Debug, Default, Clone)]
        struct RecordingProcessor {
            spans: Arc<Mutex<Vec<SpanData>>>,
        }

        impl SpanProcessor for RecordingProcessor {
            fn on_start(&self, _span: &mut Span, _cx: &Context) {}
            fn on_end(&self, span: SpanData) {
                if let Ok(mut guard) = self.spans.lock() {
                    guard.push(span);
                }
            }
            fn force_flush(&self) -> OTelSdkResult {
                Ok(())
            }
            fn shutdown(&self) -> OTelSdkResult {
                Ok(())
            }
        }

        let recorder = RecordingProcessor::default();
        let captured = Arc::clone(&recorder.spans);
        let provider = SdkTracerProvider::builder()
            .with_span_processor(SanitizingSpanProcessor::new(recorder))
            .build();

        let tracer = provider.tracer("sanitizer-test");
        let canary = "CANARY_LIVE_SPAN_SECRET_42";
        let mut span = tracer.start("chat.turn");
        span.set_attribute(KeyValue::new(genai::REQUEST_MODEL, "claude-sonnet"));
        span.set_attribute(KeyValue::new(genai::INCOGNITO, true));
        span.set_attribute(KeyValue::new(genai::SESSION_ID, "sess-incog-1"));
        span.set_attribute(KeyValue::new(genai::RUN_ID, "run-incog-1"));
        span.set_attribute(KeyValue::new("gen_ai.prompt", canary));
        span.add_event(
            "tool.call",
            vec![
                KeyValue::new("tool.arguments", canary),
                KeyValue::new(genai::OPERATION_NAME, "tool"),
            ],
        );
        span.end();

        let spans = captured.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(spans.len(), 1);
        let Some(recorded) = spans.first() else {
            return;
        };
        let keys: Vec<&str> = recorded
            .attributes
            .iter()
            .map(|kv| kv.key.as_str())
            .collect();
        assert!(keys.contains(&genai::REQUEST_MODEL));
        assert!(keys.contains(&genai::INCOGNITO));
        assert!(!keys.contains(&"gen_ai.prompt"));
        assert!(!keys.contains(&genai::SESSION_ID));
        assert!(!keys.contains(&genai::RUN_ID));
        for event in &recorded.events.events {
            assert!(event.attributes.iter().all(
                |kv| kv.key.as_str() != "tool.arguments" && !kv.value.as_str().contains(canary)
            ));
            assert!(
                event
                    .attributes
                    .iter()
                    .any(|kv| kv.key.as_str() == genai::OPERATION_NAME)
            );
        }
    }

    #[tokio::test]
    async fn black_hole_collector_does_not_block_callers_or_shutdown()
    -> Result<(), Box<dyn std::error::Error>> {
        // Bind a TCP socket that accepts connections and never replies (black-hole collector).
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let _sink = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });

        let guard = TelemetryGuard::init(&TelemetryConfig {
            service_name: "blackhole-test".to_owned(),
            otlp_endpoint: Some(format!("http://{addr}/v1/traces")),
            export_timeout: Duration::from_millis(200),
            max_queue_size: 16,
        })?;

        let started = Instant::now();
        if let Some(provider) = &guard.provider {
            let tracer = provider.tracer("test");
            for _ in 0..64 {
                let _span = tracer.start("chat.turn");
            }
        }
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "emitting spans against a black-hole collector must stay nonblocking"
        );

        let shutdown_start = Instant::now();
        guard.shutdown_bounded(Duration::from_millis(400)).await;
        assert!(
            shutdown_start.elapsed() < Duration::from_secs(1),
            "bounded shutdown must finish promptly even against a black-hole collector"
        );
        Ok(())
    }
}
