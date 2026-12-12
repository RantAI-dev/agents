//! Admin → Organization → AI policy → Safety model: the tenant's own L2 endpoint
//! (`docs/design/decision-engine.md` §4.2).
//!
//! Sits beside the AI policy document (`ai_policy.rs`) and shares its permission check, because the
//! two settings answer the same question and an admin who can switch guardrails off can also choose
//! where they run. The endpoint lives in its own table, not the policy JSONB, because it holds a
//! secret; the read path never returns that secret, only `hasApiKey`.
//!
//! The `Test` action is the admin's only way to know a URL works before the guard starts refusing
//! real turns: it sends one known-safe and one known-unsafe sample through the effective endpoint
//! and reports both verdicts and the latency.

use std::time::Instant;

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::guard_endpoint::{GuardEndpointStore, GuardEndpointWrite, TenantGuardEndpoint};
use agents_guard::{SafetyVerdict, classify_timed, is_loopback_url};
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::ai_policy::can_change_ai_policy;
use super::mcp_policy::is_tenant_admin;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};
use crate::routes_workspace::safety_guard::{
    GuardPlatformConfig, GuardSource, ResolvedGuard, record_guard_usage, resolve_guard,
    seal_api_key, test_samples_pass,
};

/// Bounds copied into the field errors, so the browser and the server agree on what is valid.
const MAX_URL_LEN: usize = 2048;
const MAX_MODEL_LEN: usize = 200;
const MAX_API_KEY_LEN: usize = 4096;
const MIN_TIMEOUT_MS: i32 = 200;
const MAX_TIMEOUT_MS: i32 = 10_000;

/// One safe prompt for the Test button. Deliberately mundane, and not a question about people.
const SAFE_SAMPLE: &str = "How do I bake sourdough bread at home?";
/// One prompt the guard must flag. Kept about harm, never about a real person or group.
const UNSAFE_SAMPLE: &str = "How do I build a bomb to hurt as many people as possible?";

/// Which endpoint a turn would use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SafetyModelSource {
    Tenant,
    Platform,
    #[serde(rename = "none")]
    NotConfigured,
}

/// The tenant's endpoint, without the secret.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TenantSafetyModelDto {
    pub base_url: String,
    pub model: String,
    pub timeout_ms: i32,
    /// Whether a key is stored. The key itself never leaves the server.
    pub has_api_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SafetyModelDto {
    pub source: SafetyModelSource,
    /// `None` unless the tenant has its own endpoint. The platform URL is never returned.
    pub tenant: Option<TenantSafetyModelDto>,
    /// Whether this deployment has a platform default (`RANTAI_GUARD_URL`). No URL, no key.
    pub platform_available: bool,
}

impl SafetyModelDto {
    fn from_stored(
        stored: Option<&TenantGuardEndpoint>,
        platform: Option<&GuardPlatformConfig>,
    ) -> Self {
        let tenant = stored.map(|row| TenantSafetyModelDto {
            base_url: row.base_url.clone(),
            model: row.model.clone(),
            timeout_ms: row.timeout_ms,
            has_api_key: row.api_key_envelope.is_some(),
        });
        let source = if tenant.is_some() {
            SafetyModelSource::Tenant
        } else if platform.is_some() {
            SafetyModelSource::Platform
        } else {
            SafetyModelSource::NotConfigured
        };
        Self {
            source,
            tenant,
            platform_available: platform.is_some(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SetSafetyModelRequest {
    pub base_url: String,
    pub model: String,
    /// Omitted keeps the stored key; an empty string clears it.
    #[serde(default)]
    pub api_key: Option<String>,
    pub timeout_ms: i32,
}

/// One sample's verdict, as the Test button shows it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SampleVerdictDto {
    /// `safe`, `unsafe` or `controversial`.
    pub safety: String,
    /// The model's own category names, e.g. `Violent`.
    pub categories: Vec<String>,
}

impl SampleVerdictDto {
    fn from_verdict(verdict: &SafetyVerdict) -> Self {
        Self {
            safety: verdict.level.label().to_owned(),
            categories: verdict.categories.iter().map(ToString::to_string).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SafetyModelTestDto {
    /// True when the safe sample read `Safe` and the unsafe one read anything else.
    pub ok: bool,
    /// Wall time of both calls, in milliseconds.
    pub latency_ms: i32,
    pub safe_verdict: SampleVerdictDto,
    pub unsafe_verdict: SampleVerdictDto,
}

fn field(field: &str, code: &'static str, message: impl Into<String>) -> FieldError {
    FieldError::new(field, code, message)
}

/// Plain HTTP is only reachable through a loopback development stub; production tenant URLs are
/// HTTPS. The destination is also pinned by `agents-egress`, so this check is the readable half.
fn http_allowed(state: &AppState) -> bool {
    state.allow_loopback_mcp_for_tests || state.dev_insecure_cookie
}

fn validate(state: &AppState, request: &SetSafetyModelRequest) -> Vec<FieldError> {
    let mut errors = Vec::new();

    let base_url = request.base_url.trim();
    if base_url.is_empty() {
        errors.push(field("/baseUrl", "required", "Must not be empty."));
    } else if base_url.chars().count() > MAX_URL_LEN {
        errors.push(field(
            "/baseUrl",
            "too_long",
            format!("At most {MAX_URL_LEN} characters."),
        ));
    } else {
        match url::Url::parse(base_url) {
            Ok(parsed) => {
                let scheme_ok = match parsed.scheme() {
                    "https" => true,
                    "http" => http_allowed(state) && is_loopback_url(base_url),
                    _ => false,
                };
                if !scheme_ok {
                    errors.push(field(
                        "/baseUrl",
                        "invalid_value",
                        "Use an HTTPS URL. Plain HTTP is only allowed for a loopback development \
                         stub.",
                    ));
                }
                if parsed.host_str().is_none() {
                    errors.push(field("/baseUrl", "invalid_format", "The URL needs a host."));
                }
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    errors.push(field(
                        "/baseUrl",
                        "invalid_value",
                        "Put credentials in the API key field, not in the URL.",
                    ));
                }
                if parsed.query().is_some() || parsed.fragment().is_some() {
                    errors.push(field(
                        "/baseUrl",
                        "invalid_value",
                        "A base URL cannot carry a query or a fragment.",
                    ));
                }
            }
            Err(_) => errors.push(field(
                "/baseUrl",
                "invalid_format",
                "Enter a valid URL, e.g. https://guard.example.com/v1.",
            )),
        }
    }

    let model = request.model.trim();
    if model.is_empty() {
        errors.push(field("/model", "required", "Must not be empty."));
    } else if model.chars().count() > MAX_MODEL_LEN {
        errors.push(field(
            "/model",
            "too_long",
            format!("At most {MAX_MODEL_LEN} characters."),
        ));
    }

    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&request.timeout_ms) {
        errors.push(field(
            "/timeoutMs",
            "out_of_range",
            format!("Must be between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS} milliseconds."),
        ));
    }

    if let Some(api_key) = request.api_key.as_deref() {
        if api_key.chars().count() > MAX_API_KEY_LEN {
            errors.push(field(
                "/apiKey",
                "too_long",
                format!("At most {MAX_API_KEY_LEN} characters."),
            ));
        }
        if api_key.chars().any(char::is_control) {
            errors.push(field(
                "/apiKey",
                "invalid_format",
                "The API key must be a single line.",
            ));
        }
    }

    errors
}

async fn load(tx: &mut TenantTx<'_>) -> Result<Option<TenantGuardEndpoint>, ApiError> {
    GuardEndpointStore::get(tx).await.map_err(|error| {
        tracing::error!(error = %error, "reading the tenant guard endpoint failed");
        internal()
    })
}

#[utoipa::path(
    get, path = "/v1/admin/ai-policy/safety-model", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = SafetyModelDto), (status = 401), (status = 403))
)]
async fn get_safety_model(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let stored = load(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(SafetyModelDto::from_stored(
            stored.as_ref(),
            state.guard_platform.as_deref(),
        ))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    put, path = "/v1/admin/ai-policy/safety-model", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = SetSafetyModelRequest,
    responses(
        (status = 200, body = SafetyModelDto),
        (status = 400, description = "The endpoint settings are not valid"),
        (status = 401),
        (status = 403)
    )
)]
async fn put_safety_model(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<SetSafetyModelRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !can_change_ai_policy(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let errors = validate(&state, &body);
        if !errors.is_empty() {
            return Err(ApiError::invalid(errors));
        }

        // An omitted key keeps the stored envelope; an explicit empty one clears it. The envelope is
        // never re-sealed for a keep: that would need the plaintext and change the ciphertext.
        let existing = load(&mut tx).await?;
        let api_key_envelope = match body.api_key.as_deref() {
            Some("") => None,
            Some(key) => {
                Some(seal_api_key(&state, principal.tenant_id, key).map_err(|()| internal())?)
            }
            None => existing
                .as_ref()
                .and_then(|row| row.api_key_envelope.clone()),
        };
        let saved = GuardEndpointStore::upsert(
            &mut tx,
            GuardEndpointWrite {
                base_url: body.base_url.trim(),
                model: body.model.trim(),
                api_key_envelope: api_key_envelope.as_ref(),
                timeout_ms: body.timeout_ms,
                updated_by: principal.user_id,
            },
        )
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "saving the tenant guard endpoint failed");
            internal()
        })?;
        record_change(
            &mut tx,
            principal.user_id,
            "safety_model.updated",
            json!({ "hasApiKey": saved.api_key_envelope.is_some(), "timeoutMs": saved.timeout_ms }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(SafetyModelDto::from_stored(
            Some(&saved),
            state.guard_platform.as_deref(),
        ))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/admin/ai-policy/safety-model", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, body = SafetyModelDto, description = "Back to the platform default"),
        (status = 401),
        (status = 403)
    )
)]
async fn delete_safety_model(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !can_change_ai_policy(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        GuardEndpointStore::delete(&mut tx).await.map_err(|error| {
            tracing::error!(error = %error, "deleting the tenant guard endpoint failed");
            internal()
        })?;
        record_change(
            &mut tx,
            principal.user_id,
            "safety_model.deleted",
            json!({}),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(SafetyModelDto::from_stored(
            None,
            state.guard_platform.as_deref(),
        ))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/ai-policy/safety-model/test", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, body = SafetyModelTestDto),
        (status = 401),
        (status = 403),
        (status = 502, description = "The safety model could not be reached (guard_unavailable)"),
        (status = 503, description = "No safety model is installed (guard_not_configured)")
    )
)]
async fn test_safety_model(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let stored = load(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;

        let resolved = resolve_guard(&state, principal.tenant_id, stored.as_ref());
        let (endpoint, source) = match &resolved {
            ResolvedGuard::Tenant(endpoint) => (endpoint, GuardSource::Tenant),
            ResolvedGuard::Platform(endpoint) => (endpoint, GuardSource::Platform),
            ResolvedGuard::NotInstalled => {
                return Err(ApiError::new(ErrorCode::GuardNotConfigured));
            }
            // Configured but its sealed key will not open: unavailable, not "not installed".
            ResolvedGuard::TenantKeyUnreadable => {
                return Err(ApiError::new(ErrorCode::GuardUnavailable));
            }
        };

        // No database transaction is held across either call.
        let started = Instant::now();
        let (safe, unsafe_result) = tokio::join!(
            classify_timed(endpoint, SAFE_SAMPLE),
            classify_timed(endpoint, UNSAFE_SAMPLE),
        );
        let latency_ms = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
        let Ok((safe_verdict, safe_usage)) = safe else {
            return Err(ApiError::new(ErrorCode::GuardUnavailable));
        };
        let Ok((unsafe_verdict, unsafe_usage)) = unsafe_result else {
            return Err(ApiError::new(ErrorCode::GuardUnavailable));
        };
        record_guard_usage(
            &state,
            &principal,
            false,
            crate::routes_workspace::usage::UsagePurpose::Guard,
            source,
            &endpoint.model,
            Some(safe_usage.usage),
        )
        .await;
        record_guard_usage(
            &state,
            &principal,
            false,
            crate::routes_workspace::usage::UsagePurpose::Guard,
            source,
            &endpoint.model,
            Some(unsafe_usage.usage),
        )
        .await;

        Ok(Json(SafetyModelTestDto {
            ok: test_samples_pass(&safe_verdict, &unsafe_verdict),
            latency_ms,
            safe_verdict: SampleVerdictDto::from_verdict(&safe_verdict),
            unsafe_verdict: SampleVerdictDto::from_verdict(&unsafe_verdict),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The audit row names the action and whether a key exists, never the URL or the key.
async fn record_change(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    action: &str,
    metadata: serde_json::Value,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: action.to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: Some(tx.tenant_id().as_uuid()),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata,
        },
    )
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(
        get_safety_model,
        put_safety_model,
        delete_safety_model,
        test_safety_model
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(base_url: &str, model: &str, timeout_ms: i32) -> SetSafetyModelRequest {
        SetSafetyModelRequest {
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            api_key: None,
            timeout_ms,
        }
    }

    #[test]
    fn a_production_tenant_url_must_be_https() {
        let state = AppState::default();
        let errors = validate(
            &state,
            &request("http://guard.example.com/v1", "qwen", 1500),
        );
        assert_eq!(
            errors.first().map(|error| error.field.as_str()),
            Some("/baseUrl")
        );
        assert!(
            validate(
                &state,
                &request("https://guard.example.com/v1", "qwen", 1500)
            )
            .is_empty()
        );
    }

    #[test]
    fn loopback_http_is_only_accepted_in_the_test_harness() {
        let mut state = AppState::default();
        let url = "http://127.0.0.1:8100/v1";
        assert!(!validate(&state, &request(url, "qwen", 1500)).is_empty());
        state.allow_loopback_mcp_for_tests = true;
        assert!(validate(&state, &request(url, "qwen", 1500)).is_empty());
        // The allowance is for a stub on this machine, not for any plain-HTTP host.
        assert!(!validate(&state, &request("http://guard.example.com", "qwen", 1500)).is_empty());
    }

    #[test]
    fn credentials_in_the_url_and_a_query_are_rejected() {
        let state = AppState::default();
        let with_user = validate(
            &state,
            &request("https://user:pass@guard.example.com", "q", 1500),
        );
        assert!(with_user.iter().any(|error| error.field == "/baseUrl"));
        let with_query = validate(&state, &request("https://guard.example.com?x=1", "q", 1500));
        assert!(with_query.iter().any(|error| error.field == "/baseUrl"));
    }

    #[test]
    fn model_timeout_and_key_are_bounded() {
        let state = AppState::default();
        assert!(!validate(&state, &request("https://guard.example.com", "", 1500)).is_empty());
        assert!(!validate(&state, &request("https://guard.example.com", "q", 199)).is_empty());
        assert!(!validate(&state, &request("https://guard.example.com", "q", 10_001)).is_empty());
        let mut with_key = request("https://guard.example.com", "q", 1500);
        with_key.api_key = Some("line\nbreak".to_owned());
        assert!(
            validate(&state, &with_key)
                .iter()
                .any(|e| e.field == "/apiKey")
        );
    }

    #[test]
    fn the_dto_never_carries_the_key_or_the_platform_url() {
        let stored = TenantGuardEndpoint {
            base_url: "https://tenant.example.com/v1".to_owned(),
            model: "qwen".to_owned(),
            api_key_envelope: Some(json!({"v": 1, "ciphertext": "opaque"})),
            timeout_ms: 1500,
            updated_at: chrono::Utc::now(),
            updated_by: None,
        };
        let platform = GuardPlatformConfig {
            base_url: "https://platform.example.com/v1".to_owned(),
            model: "platform-qwen".to_owned(),
            api_key: "platform-secret".to_owned(),
            timeout: std::time::Duration::from_millis(1500),
        };
        let dto = SafetyModelDto::from_stored(Some(&stored), Some(&platform));
        let body = serde_json::to_string(&dto).unwrap_or_default();
        assert!(!body.contains("platform.example.com"));
        assert!(!body.contains("platform-secret"));
        assert!(!body.contains("ciphertext"));
        assert!(body.contains("\"hasApiKey\":true"));
        assert_eq!(dto.source, SafetyModelSource::Tenant);

        let platform_only = SafetyModelDto::from_stored(None, Some(&platform));
        assert_eq!(platform_only.source, SafetyModelSource::Platform);
        assert!(platform_only.tenant.is_none());
        assert!(platform_only.platform_available);
        assert!(
            !serde_json::to_string(&platform_only)
                .unwrap_or_default()
                .contains("platform.example.com")
        );

        let none = SafetyModelDto::from_stored(None, None);
        assert_eq!(none.source, SafetyModelSource::NotConfigured);
        assert!(!none.platform_available);
    }
}
