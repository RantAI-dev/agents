use std::net::SocketAddr;
use std::time::Duration;

use agents_server::{AppState, Edition, build_router_and_openapi};
use agents_telemetry::{TelemetryConfig, TelemetryGuard};

/// Resolves on SIGINT or SIGTERM (the signals container runtimes actually send).
async fn shutdown_on_signal() {
    #[cfg(unix)]
    {
        let sigterm = async {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(mut signal) => signal.recv().await,
                Err(_) => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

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

    let secret = std::env::var("RANTAI_PREVIEW_SIGNING_SECRET").map_err(
        |_| "RANTAI_PREVIEW_SIGNING_SECRET must be set (>= 32 bytes) before starting agents-server",
    )?;
    if secret.len() < 32 {
        return Err("RANTAI_PREVIEW_SIGNING_SECRET must be at least 32 bytes".into());
    }
    let db = match std::env::var("DATABASE_URL").ok().filter(|s| !s.is_empty()) {
        Some(url) => Some(agents_db::DbPool::connect(&url, 16).await?),
        None => None,
    };

    let midtrans_server_key = std::env::var("RANTAI_MIDTRANS_SERVER_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::sync::Arc::<str>::from);
    let image_proxy_prefix = std::env::var("RANTAI_IMAGE_PROXY_PREFIX")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| AppState::default().image_proxy_prefix);
    let llm_api_key = std::env::var("RANTAI_LLM_API_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("TENCENT_KEY").ok().filter(|s| !s.is_empty()))
        .map(std::sync::Arc::<str>::from);
    let llm_base_url = std::env::var("RANTAI_LLM_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            // Auto-wire Tencent Cloud TokenHub International when TENCENT_KEY is supplied.
            std::env::var("TENCENT_KEY")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|_| "https://tokenhub-intl.tencentcloudmaas.com/v1".to_owned())
        })
        .map(std::sync::Arc::<str>::from);
    let llm_default_model = std::env::var("RANTAI_LLM_DEFAULT_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::sync::Arc::<str>::from)
        .unwrap_or_else(|| {
            if llm_base_url.is_some() {
                std::sync::Arc::from("hy4-flash")
            } else {
                AppState::default().llm_default_model
            }
        });
    let redis_url = std::env::var("REDIS_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::sync::Arc::<str>::from);
    // The guard's address stays here: the admin surface only reports whether one exists.
    let guard_platform =
        agents_server::routes_workspace::safety_guard::GuardPlatformConfig::from_env();
    let safety_model_configured = guard_platform.is_some();
    // The decision model's URL and key stay here, like the guard's: an admin picks a model id and
    // learns only whether the capability exists.
    let decision_model =
        agents_server::routes_workspace::decision_engine::DecisionModelPlatform::from_env();
    if let Some(platform) = decision_model.as_ref() {
        tracing::info!(
            model = %platform.model,
            catalog = platform.catalog_url.is_some(),
            "decision-model backend wired"
        );
    }
    let mut allowed_origins = vec![
        "http://localhost:5173".to_owned(),
        "https://app.rantai.ai".to_owned(),
    ];
    if let Ok(extra) = std::env::var("RANTAI_ALLOWED_ORIGINS") {
        for origin in extra.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            allowed_origins.push(origin.to_owned());
        }
    }
    let dev_insecure_cookie = std::env::var("RANTAI_DEV_INSECURE_COOKIE")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    let storage = agents_server::storage::ObjectStore::from_env()?;
    let rantai_kb = match (
        std::env::var("RANTAI_KB_URL")
            .ok()
            .filter(|s| !s.trim().is_empty()),
        std::env::var("RANTAI_KB_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty()),
    ) {
        (Some(url), Some(api_key)) => {
            let allow_private = std::env::var("RANTAI_KB_ALLOW_PRIVATE")
                .ok()
                .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
            let svc = if allow_private {
                agents_kb::RantaiKbService::with_pinned_origin(&url, api_key)?
            } else {
                agents_kb::RantaiKbService::new(
                    &url,
                    api_key,
                    agents_egress::EgressPolicy::default(),
                )
                .await?
            };
            tracing::info!(origin = %svc.origin(), allow_private, "rantai-kb service wired");
            Some(std::sync::Arc::new(svc))
        }
        _ => None,
    };

    let content_origin_base = std::env::var("RANTAI_CONTENT_ORIGIN_BASE")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| AppState::default().content_origin_base);
    let federation =
        agents_server::oauth_config::FederationConfig::from_env(edition, dev_insecure_cookie)?;

    let eval_judge_model = std::env::var("RANTAI_EVAL_JUDGE_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(std::sync::Arc::<str>::from);
    let eval_max_concurrent_runs = std::env::var("RANTAI_EVAL_MAX_CONCURRENT_RUNS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(2);
    let state = AppState {
        edition,
        db,
        csrf_policy: agents_auth::csrf::CsrfPolicy::new(allowed_origins),
        content_origin_base,
        preview_signing_secret: Some(std::sync::Arc::from(secret.into_bytes())),
        midtrans_server_key,
        image_proxy_prefix,
        llm_base_url,
        llm_api_key,
        llm_default_model,
        eval_judge_model,
        eval_max_concurrent_runs,
        redis_url,
        safety_model_configured,
        guard_platform: guard_platform.map(std::sync::Arc::new),
        decision_model: decision_model.map(std::sync::Arc::new),
        dev_insecure_cookie,
        storage,
        rantai_kb,
        federation,
        ..AppState::default()
    };
    let (router, _) = build_router_and_openapi(state.clone());
    let object_store_pool = state.db.clone();
    let object_store = state.storage.clone();
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(addr = %bind, "agents-server listening");

    // The eval consumer runs beside the HTTP server (the agent loop and tools live here, not
    // in agents-worker). Shutdown cancels it via the same token the signal handler trips, so
    // in-flight runs stop and record themselves interrupted instead of being killed mid-write.
    let shutdown = tokio_util::sync::CancellationToken::new();
    let consumer = tokio::spawn(agents_server::routes_prisms_billing::run_consumer(
        state,
        shutdown.clone(),
    ));

    // Until this succeeds the worker deletes no stored file, so it is retried, and the server does
    // not wait for it: uploads and downloads do not need it.
    if let Some(pool) = object_store_pool {
        tokio::spawn(async move {
            while let Err(err) = agents_worker::files::register_store(&pool, &object_store).await {
                tracing::error!(error = %err, "object storage is not registered; retrying");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_on_signal().await;
        shutdown.cancel();
    })
    .await?;
    let _ = consumer.await;

    telemetry.shutdown_bounded(Duration::from_secs(2)).await;
    Ok(())
}
