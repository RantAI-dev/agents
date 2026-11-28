use std::net::SocketAddr;
use std::time::Duration;

use agents_server::{AppState, Edition, build_router_and_openapi};
use agents_telemetry::{TelemetryConfig, TelemetryGuard};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|a| a == "--emit-openapi") {
        let (_, openapi) = build_router_and_openapi(AppState::default());
        println!("{}", serde_json::to_string_pretty(&openapi)?);
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();

    let telemetry = TelemetryGuard::init(&TelemetryConfig {
        service_name: "agents-server".to_owned(),
        otlp_endpoint: std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")
            .ok()
            .filter(|s| !s.is_empty()),
        ..TelemetryConfig::default()
    })?;

    let edition = match std::env::var("RANTAI_EDITION").as_deref() {
        Ok("cloud") => Edition::Cloud,
        _ => Edition::Onprem,
    };
    let bind: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_owned())
        .parse()?;

    let (router, _) = build_router_and_openapi(AppState {
        edition,
        ..AppState::default()
    });
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(addr = %bind, "agents-server listening");

    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;

    telemetry.shutdown_bounded(Duration::from_secs(2)).await;
    Ok(())
}
