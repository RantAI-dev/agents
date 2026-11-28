use std::time::Duration;

use agents_telemetry::{TelemetryConfig, TelemetryGuard};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    let telemetry = TelemetryGuard::init(&TelemetryConfig {
        service_name: "agents-worker".to_owned(),
        otlp_endpoint: std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")
            .ok()
            .filter(|s| !s.is_empty()),
        ..TelemetryConfig::default()
    })?;

    tracing::info!("agents-worker ready");
    let _ = tokio::signal::ctrl_c().await;
    telemetry.shutdown_bounded(Duration::from_secs(2)).await;
    Ok(())
}
