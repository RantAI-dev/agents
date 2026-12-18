//! HTTP composition root for RantAI Agents v2.
//!
//! Merges vertical `OpenApiRouter`s, serves static SPA assets + `/s/{token}` escaped OG shell,
//! and emits the canonical OpenAPI 3.1 contract via `--emit-openapi`.

pub mod http;
pub mod oauth_config;
pub mod routes;
pub mod routes_assets;
pub mod routes_auth_admin;
pub mod routes_federation;
pub mod routes_image_generation;
mod routes_kb_mcp;
pub mod routes_me;
pub mod routes_parity;
pub mod routes_prisms_billing;
pub mod routes_telemetry;
pub mod routes_workspace;

use std::sync::Arc;

use agents_auth::csrf::CsrfPolicy;
use agents_db::DbPool;
use agents_kernel::{ApiError, ErrorCode, Money, format_iso_utc};
use agents_sandbox::{HostSandboxCapabilities, probe_host};
pub use agents_storage as storage;
use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::{Json, Router, middleware};
use chrono::Utc;
pub use routes_kb_mcp::kb_key_check::check_knowledge_key;
use serde::{Deserialize, Serialize};
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Edition {
    Cloud,
    Onprem,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HealthResponse {
    pub status: String,
    pub edition: Edition,
    pub version: String,
    pub checked_at: String,
    pub sandbox: HostSandboxCapabilities,
}

/// Bounded LRU entries of prepared Motion films keyed by version build key.
pub type MotionFilmCache = Vec<(String, Arc<agents_motion::Film>)>;

#[derive(Clone)]
pub struct AppState {
    pub edition: Edition,
    pub trusted_proxies: Arc<[agents_egress::net::Cidr]>,
    pub db: Option<DbPool>,
    pub csrf_policy: CsrfPolicy,
    pub content_origin_base: String,
    /// Must be loaded from `RANTAI_PREVIEW_SIGNING_SECRET` (>= 32 bytes) in production.
    /// `None` fails closed on preview-URL signing so no hard-coded secret ships in binaries.
    pub preview_signing_secret: Option<Arc<[u8]>>,
    /// Midtrans webhook signing key (`RANTAI_MIDTRANS_SERVER_KEY`); `None` fails closed (503).
    pub midtrans_server_key: Option<Arc<str>>,
    /// Allowed image proxy URL prefix for markdown image sanitization.
    pub image_proxy_prefix: String,
    /// Optional OpenAI-compatible LLM base URL (`RANTAI_LLM_BASE_URL`); `None` uses deterministic local echo.
    pub llm_base_url: Option<Arc<str>>,
    /// Optional LLM bearer API key (`RANTAI_LLM_API_KEY`).
    pub llm_api_key: Option<Arc<str>>,
    /// Default model identifier (`RANTAI_LLM_DEFAULT_MODEL`).
    pub llm_default_model: Arc<str>,
    /// Eval rubric judge model (`RANTAI_EVAL_JUDGE_MODEL`); `None` falls back to
    /// `llm_default_model` at grading time.
    pub eval_judge_model: Option<Arc<str>>,
    /// Max eval runs this replica executes at once (`RANTAI_EVAL_MAX_CONCURRENT_RUNS`).
    pub eval_max_concurrent_runs: usize,
    /// 4-part streaming deadlines for live LLM calls.
    pub llm_deadlines: agents_llm::deadlines::StreamDeadlines,
    /// Optional Redis URL (`REDIS_URL`, e.g. `redis://127.0.0.1:56379`) for cross-pod SSE stream replay.
    pub redis_url: Option<Arc<str>>,
    /// The frames of this process's own chat runs, for a reconnect when there is no Redis.
    pub run_logs: Arc<routes_workspace::run_log::RunLogs>,
    /// Whether a safety model is configured (`RANTAI_GUARD_URL` set and non-empty). Only the
    /// boolean leaves the composition root — the guard's address is never served or logged.
    pub safety_model_configured: bool,
    /// The platform safety-model endpoint (`RANTAI_GUARD_*`). In-process only: the admin surface
    /// reports `platformAvailable`, never the URL or its key.
    pub guard_platform: Option<Arc<routes_workspace::safety_guard::GuardPlatformConfig>>,
    /// The platform decision-model endpoint (`RANTAI_DECISION_MODEL_*`, `OPENROUTER_API_KEY`).
    /// In-process only, like the guard: a tenant picks a *model id*, never an endpoint or a key.
    pub decision_model: Option<Arc<routes_workspace::decision_engine::DecisionModelPlatform>>,
    /// The decision-model catalog cache (about one hour). Empty until the admin surface asks.
    pub decision_model_catalog: Arc<routes_kb_mcp::decision_models::DecisionModelCatalog>,
    /// Explicit plain-HTTP LAN dev opt-in (`RANTAI_DEV_INSECURE_COOKIE=true`). Always `false` in production.
    pub dev_insecure_cookie: bool,
    /// S3-compatible object store (RustFS / MinIO / R2 / AWS S3) or local fallback for chat attachments.
    pub storage: storage::ObjectStore,
    /// Reads the text and pages of uploaded files, a few at a time for the whole process.
    pub file_extractor: Arc<routes_workspace::file_extract::FileExtractor>,
    /// Optional external `rantai-kb` v1.0.2 service client (`RANTAI_KB_URL` + `RANTAI_KB_API_KEY`).
    /// When `None`, KB endpoints transparently use the built-in PG18 FTS fallback.
    pub rantai_kb: Option<Arc<agents_kb::RantaiKbService>>,
    /// What the service last said about our API key. In-process, for a minute.
    pub kb_key_check: Arc<routes_kb_mcp::kb_key_check::KbKeyCheck>,
    /// Hardened ephemeral Docker sandbox executor for React/Mermaid builds, code runs & deck audits.
    pub sandbox: Arc<agents_sandbox::DockerSandboxExecutor>,
    /// Bounded SHA-256 cache of compiled offline Prism preview HTML bundles (max 64 entries).
    pub prism_bundle_cache: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
    /// Bounded LRU cache of prepared Motion films keyed by version build key (max 32 entries).
    pub motion_film_cache: Arc<std::sync::Mutex<MotionFilmCache>>,
    /// Compiled tenant L0 policies, keyed by `(tenant id, policy version)`; bounded, see
    /// `routes_workspace::chat_guard::AiPolicyCache`.
    pub ai_policy_cache: Arc<std::sync::Mutex<routes_workspace::chat_guard::AiPolicyCache>>,
    /// Test-only opt-in allowing loopback (`127.0.0.1`) MCP stub endpoints in integration tests.
    /// Always `false` in production so `agents-egress` blocks all private/loopback MCP targets.
    pub allow_loopback_mcp_for_tests: bool,
    /// Test-only gate held before a Prism version check claims work. Always `None` in production.
    pub prism_check_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Browser federation configuration (social providers, pinned auth origin, SSO helpers).
    pub federation: oauth_config::FederationConfig,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            edition: Edition::Onprem,
            trusted_proxies: Arc::from([]),
            db: None,
            csrf_policy: CsrfPolicy::new(["http://localhost:5173", "https://app.rantai.ai"]),
            content_origin_base: "https://rantaiusercontent.com".to_owned(),
            preview_signing_secret: None,
            midtrans_server_key: None,
            image_proxy_prefix: "https://img-proxy.rantaiusercontent.com/".to_owned(),
            llm_base_url: None,
            llm_api_key: None,
            llm_default_model: Arc::from("local-echo"),
            eval_judge_model: None,
            eval_max_concurrent_runs: 2,
            llm_deadlines: agents_llm::deadlines::StreamDeadlines::default(),
            redis_url: None,
            run_logs: Arc::default(),
            safety_model_configured: false,
            guard_platform: None,
            decision_model: None,
            decision_model_catalog: Arc::new(
                routes_kb_mcp::decision_models::DecisionModelCatalog::default(),
            ),
            dev_insecure_cookie: false,
            storage: storage::ObjectStore::default(),
            file_extractor: Arc::default(),
            rantai_kb: None,
            kb_key_check: Arc::default(),
            sandbox: Arc::new(agents_sandbox::DockerSandboxExecutor::default()),
            prism_bundle_cache: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            motion_film_cache: Arc::new(std::sync::Mutex::new(Vec::new())),
            ai_policy_cache: Arc::new(std::sync::Mutex::new(
                routes_workspace::chat_guard::AiPolicyCache::default(),
            )),
            allow_loopback_mcp_for_tests: false,
            prism_check_gate: None,
            federation: oauth_config::FederationConfig::default(),
        }
    }
}

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "cookieAuth",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("__Host-rantai_session"))),
        );
        components.add_security_scheme(
            "bearerAuth",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("rsa_access_token")
                    .build(),
            ),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "RantAI Agents v2 API",
        version = "2.0.0",
        description = "Multi-tenant AI workspace API (Cloud & On-Premise)."
    ),
    modifiers(&SecurityAddon),
    components(schemas(
        Edition,
        HealthResponse,
        HostSandboxCapabilities,
        Money,
        agents_kernel::Currency,
        agents_kernel::api_error::ApiErrorEnvelope,
        agents_kernel::api_error::ApiErrorBody,
        agents_kernel::FieldError,
        agents_auth::AuthTransport,
        agents_prism::PrismKind,
    ))
)]
pub struct ApiDoc;

#[utoipa::path(
    get,
    path = "/v1/health",
    tag = "system",
    responses(
        (status = 200, description = "Service liveness and host capabilities", body = HealthResponse)
    )
)]
async fn health(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        edition: state.edition,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        checked_at: format_iso_utc(Utc::now()),
        sandbox: probe_host(),
    })
}

/// Escapes HTML entities so `/s/{token}` Open Graph shells can never inject markup/XSS.
#[must_use]
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

async fn public_share_shell(
    axum::extract::State(state): axum::extract::State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let valid = (1..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !valid {
        return ApiError::new(ErrorCode::NotFound).into_response(&http::request_id::current());
    }
    if state.db.is_some() {
        return routes_parity::render_public_prism(&state, &token).await;
    }
    let safe_token = escape_html(&token);
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta property=\"og:title\" content=\"RantAI Shared Prism\">\
         <meta name=\"rantai:share-token\" content=\"{safe_token}\">\
         <title>RantAI Shared Prism</title></head><body>\
         <div id=\"root\"></div></body></html>"
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        Html(html),
    )
        .into_response()
}

async fn public_invite_shell(
    axum::extract::State(state): axum::extract::State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let valid = (1..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !valid {
        return ApiError::new(ErrorCode::NotFound).into_response(&http::request_id::current());
    }
    routes_parity::render_prism_email_invite(&state, &token).await
}

/// Builds the full axum router and its synchronized OpenAPI 3.1 document.
pub fn build_router_and_openapi(state: AppState) -> (Router, utoipa::openapi::OpenApi) {
    let (router, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health))
        .merge(routes::v1_router())
        .merge(routes_auth_admin::router())
        .merge(routes_federation::router())
        .merge(routes_kb_mcp::router())
        .merge(routes_workspace::router())
        .merge(routes_prisms_billing::router())
        .merge(routes_assets::router())
        .merge(routes_image_generation::router())
        .merge(routes_me::router())
        .merge(routes_telemetry::router())
        .merge(routes_parity::router())
        .route("/s/{token}", axum::routing::get(public_share_shell))
        .route("/s/invite/{token}", axum::routing::get(public_invite_shell))
        .route(
            "/s/invite/{token}/comments",
            axum::routing::get(routes_prisms_billing::prism_comments::list_invite_comments)
                .post(routes_prisms_billing::prism_comments::create_invite_comment)
                .layer(axum::extract::DefaultBodyLimit::max(
                    routes_prisms_billing::motion_body::MOTION_JSON_BODY_LIMIT,
                )),
        )
        .route(
            "/s/invite/{token}/motion/stills/{assetId}",
            axum::routing::get(routes_prisms_billing::prism_motion_media::invite_motion_still),
        )
        .route(
            "/s/invite/{token}/motion",
            axum::routing::get(routes_prisms_billing::prism_invite_motion::invite_motion_scene),
        )
        .route(
            "/s/invite/{token}/motion/poster",
            axum::routing::get(routes_prisms_billing::prism_motion_media::invite_motion_poster),
        )
        .route(
            "/s/invite/{token}/motion/frames/{frame}",
            axum::routing::get(routes_prisms_billing::prism_motion_media::invite_motion_frame),
        )
        .with_state(state)
        .split_for_parts();
    let mut api = api;
    if let Some(item) = api.paths.paths.remove("/v1/admin/image-models/{*key}") {
        api.paths
            .paths
            .insert("/v1/admin/image-models/{key}".to_owned(), item);
    }
    let router = router.layer(middleware::from_fn(http::request_id::middleware));
    (router, api)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn health_endpoint_echoes_request_id_and_matches_openapi()
    -> Result<(), Box<dyn std::error::Error>> {
        let (app, openapi) = build_router_and_openapi(AppState::default());
        assert!(openapi.paths.paths.contains_key("/v1/health"));

        let req = Request::builder()
            .uri("/v1/health")
            .header("x-request-id", "req_m0_test_1")
            .body(Body::empty())?;
        let res = app.oneshot(req).await?;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok()),
            Some("req_m0_test_1")
        );
        let bytes = res.into_body().collect().await?.to_bytes();
        let body: HealthResponse = serde_json::from_slice(&bytes)?;
        assert_eq!(body.status, "ok");
        Ok(())
    }

    #[tokio::test]
    async fn share_shell_escapes_and_rejects_bad_tokens() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(
            escape_html("<script>\"&'"),
            "&lt;script&gt;&quot;&amp;&#39;"
        );
        let (app, _) = build_router_and_openapi(AppState::default());
        let bad = Request::builder()
            .uri("/s/bad%20token")
            .body(Body::empty())?;
        let res = app.oneshot(bad).await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        Ok(())
    }
}
