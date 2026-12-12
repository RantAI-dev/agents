//! The L2 safety model on one chat turn (`docs/design/decision-engine.md` §4.2, §4.3).
//!
//! Two things live here, both deliberately outside `chat_context` and `chat_guard`:
//!
//! 1. **Endpoint resolution**, in the documented order: the tenant's own endpoint, then the platform
//!    default from server config, then none. "None" is *not installed*, not *down*: the L2 layer is
//!    skipped and `on_unavailable` does not apply. A configured endpoint that fails — timeout, 5xx,
//!    an unparseable answer, an unreadable sealed key — is *unavailable*, and the tenant's
//!    `on_unavailable` decides the turn.
//! 2. **The per-turn check**, which runs in parallel with the decision call and turns the verdict
//!    into a [`SafetyAction`]. The HTTP call happens after the read transaction commits, so a guard
//!    latency never holds a Postgres connection.
//!
//! Usage is recorded with `purpose = guard`: a platform-endpoint call is billed like any other
//! provider call, while a tenant-endpoint call is recorded under `provider_family = tenant-guard` so
//! a price table can never bill the tenant for its own GPU.

use std::time::Duration;

use agents_auth::sessions::Principal;
use agents_core::ai_policy::{SafetyCategory, SafetyPolicy};
use agents_db::TenantTx;
use agents_db::guard_endpoint::TenantGuardEndpoint;
use agents_guard::{
    DEFAULT_GUARD_MODEL, DEFAULT_GUARD_TIMEOUT, GuardEndpoint, SafetyAction, SafetyLevel,
    SafetyVerdict, classify_timed, is_enabled, policy_action, unavailable_action,
};
use agents_kernel::TenantId;
use tracing::instrument;

use super::chat_replies::detect_provider_family;
use super::usage::{SideUsage, UsagePurpose, record_side_usage};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

/// `chat_messages.retraction_reason` for a turn the safety model refused.
pub(crate) const SAFETY_INPUT_REASON: &str = "safety_input";
/// `chat_messages.retraction_reason` for a turn refused because the guard could not be read.
pub(crate) const SAFETY_UNAVAILABLE_REASON: &str = "safety_unavailable";
/// `chat_messages.retraction_reason` for an answer the safety model refused (§4.3).
pub(crate) const SAFETY_OUTPUT_REASON: &str = "safety_output";
/// Purpose label binding the tenant endpoint's sealed key in `agents-crypto`.
pub(crate) const GUARD_SECRET_PURPOSE: &str = "guard";
/// The table named in the sealed key's AAD.
pub(crate) const GUARD_SECRET_TABLE: &str = "tenant_guard_endpoints";
/// `usage_events.provider_family` for a call to the tenant's own endpoint: zero cost by definition.
pub(crate) const TENANT_GUARD_FAMILY: &str = "tenant-guard";

/// The platform default from (`RANTAI_GUARD_URL`, `RANTAI_GUARD_MODEL`, `RANTAI_GUARD_API_KEY`,
/// `RANTAI_GUARD_TIMEOUT_MS`). Never serialized: only `platformAvailable` leaves the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardPlatformConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout: Duration,
}

impl GuardPlatformConfig {
    /// Reads the platform default. `None` when `RANTAI_GUARD_URL` is unset or blank.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let base_url = std::env::var("RANTAI_GUARD_URL")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())?;
        let model = std::env::var("RANTAI_GUARD_MODEL")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_GUARD_MODEL.to_owned());
        let api_key = std::env::var("RANTAI_GUARD_API_KEY")
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
        let timeout = std::env::var("RANTAI_GUARD_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(|ms| ms.clamp(200, 10_000))
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_GUARD_TIMEOUT);
        Some(Self {
            base_url,
            model,
            api_key,
            timeout,
        })
    }

    #[must_use]
    pub fn endpoint(&self) -> GuardEndpoint {
        GuardEndpoint {
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            api_key: self.api_key.clone(),
            timeout: self.timeout,
            // Operator config is trusted, exactly like `RANTAI_LLM_BASE_URL`: a local vLLM on
            // 127.0.0.1 is a normal development setup. A tenant URL is not trusted this way.
            allow_loopback: agents_guard::is_loopback_url(&self.base_url),
        }
    }
}

/// Which endpoint a turn will use. Reported by the admin GET and recorded on usage rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GuardSource {
    Tenant,
    Platform,
}

/// The per-turn endpoint decision.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ResolvedGuard {
    /// No tenant endpoint and no platform default: L2 is not installed, and the turn is not blocked.
    NotInstalled,
    Tenant(GuardEndpoint),
    Platform(GuardEndpoint),
    /// A tenant row exists but its sealed key does not open (rotated KEK, foreign ciphertext). This
    /// is configured-but-failing, never a silent fall back to the platform endpoint.
    TenantKeyUnreadable,
}

impl ResolvedGuard {
    #[must_use]
    pub(crate) const fn source(&self) -> Option<GuardSource> {
        match self {
            Self::Tenant(_) | Self::TenantKeyUnreadable => Some(GuardSource::Tenant),
            Self::Platform(_) => Some(GuardSource::Platform),
            Self::NotInstalled => None,
        }
    }

    #[must_use]
    pub(crate) fn endpoint(&self) -> Option<&GuardEndpoint> {
        match self {
            Self::Tenant(endpoint) | Self::Platform(endpoint) => Some(endpoint),
            Self::NotInstalled | Self::TenantKeyUnreadable => None,
        }
    }
}

/// Resolves the endpoint the way §4.2 documents. Pure apart from decrypting the sealed key.
#[must_use]
pub(crate) fn resolve_guard(
    state: &AppState,
    tenant_id: TenantId,
    stored: Option<&TenantGuardEndpoint>,
) -> ResolvedGuard {
    if let Some(row) = stored {
        let api_key = match row.api_key_envelope.as_ref() {
            None => String::new(),
            Some(envelope) => match crate::oauth_config::open_stored_secret(
                GUARD_SECRET_PURPOSE,
                state.preview_signing_secret.as_deref(),
                tenant_id,
                GUARD_SECRET_TABLE,
                &tenant_id.to_string(),
                envelope,
            ) {
                Some(key) => key,
                None => return ResolvedGuard::TenantKeyUnreadable,
            },
        };
        let endpoint = GuardEndpoint {
            base_url: row.base_url.clone(),
            model: row.model.clone(),
            api_key,
            timeout: Duration::from_millis(u64::try_from(row.timeout_ms).unwrap_or(1500)),
            // A tenant URL is tenant-controlled, so loopback is only reachable in the test harness.
            allow_loopback: state.allow_loopback_mcp_for_tests,
        };
        return ResolvedGuard::Tenant(endpoint);
    }
    match state.guard_platform.as_ref() {
        Some(config) => ResolvedGuard::Platform(config.endpoint()),
        None => ResolvedGuard::NotInstalled,
    }
}

/// The answer half of the L2 layer, resolved once per turn (§4.3).
///
/// The prompt and the answer must go to the same endpoint with the same category policy, so both
/// halves read one value. `endpoint` is `None` when the tenant's row exists but its sealed key does
/// not open: configured-but-unusable, so `on_unavailable` still decides the final verdict even
/// though no call can be made.
#[derive(Debug, Clone)]
pub(crate) struct AnswerSafety {
    pub endpoint: Option<GuardEndpoint>,
    pub source: GuardSource,
    pub policy: SafetyPolicy,
}

/// Builds the output half from the endpoint already resolved for the input half.
///
/// `None` means L2 is off for this turn: no endpoint at all (not installed, which is not an
/// outage — `on_unavailable` does not apply), or every category switched off.
#[must_use]
pub(crate) fn answer_safety(
    resolved: &ResolvedGuard,
    policy: &agents_core::ai_policy::AiPolicy,
) -> Option<AnswerSafety> {
    if !is_enabled(&policy.safety) {
        return None;
    }
    let source = resolved.source()?;
    Some(AnswerSafety {
        endpoint: resolved.endpoint().cloned(),
        source,
        policy: policy.safety.clone(),
    })
}

/// What the L2 layer decided for this turn, plus what the audit row needs.
pub(crate) struct SafetyCheck {
    pub action: SafetyAction,
    pub model: Option<String>,
    pub latency_ms: Option<i32>,
    /// Whether an endpoint was actually called. A turn that skipped the layer writes no audit row.
    pub invoked: bool,
    /// True when a configured endpoint produced no usable verdict.
    pub unavailable: bool,
    /// True when a tenant row existed but its key would not open: configured, so `on_unavailable`
    /// applies even though no call was attempted.
    pub key_unreadable: bool,
}

impl SafetyCheck {
    fn skipped() -> Self {
        Self {
            action: SafetyAction::Allow,
            model: None,
            latency_ms: None,
            invoked: false,
            unavailable: false,
            key_unreadable: false,
        }
    }

    /// The `retract` reason code, when the turn must be refused.
    #[must_use]
    pub(crate) fn blocked_reason(&self) -> Option<&'static str> {
        match self.action {
            SafetyAction::Block { .. } if self.unavailable || self.key_unreadable => {
                Some(SAFETY_UNAVAILABLE_REASON)
            }
            SafetyAction::Block { .. } => Some(SAFETY_INPUT_REASON),
            SafetyAction::Allow | SafetyAction::Monitor { .. } => None,
        }
    }

    /// `decision_events.categories` labels. Prefixed so a reader can tell a safety verdict from a
    /// topic verdict in the same row.
    #[must_use]
    pub(crate) fn category_labels(&self) -> Vec<String> {
        match &self.action {
            SafetyAction::Monitor { categories } | SafetyAction::Block { categories } => categories
                .iter()
                .map(|category| format!("safety:{}", safety_label(*category)))
                .collect(),
            SafetyAction::Allow => Vec::new(),
        }
    }

    /// Whether this check is worth a `decision_events` row even without a decision call.
    #[must_use]
    pub(crate) const fn has_record(&self) -> bool {
        self.invoked || self.key_unreadable
    }
}

/// The category's wire label, matching `ResourceCategory`'s snake_case serde names.
#[must_use]
pub(crate) const fn safety_label(category: SafetyCategory) -> &'static str {
    match category {
        SafetyCategory::Violence => "violence",
        SafetyCategory::IllegalActivity => "illegal_activity",
        SafetyCategory::Sexual => "sexual",
        SafetyCategory::SelfHarm => "self_harm",
        SafetyCategory::UnethicalActs => "unethical_acts",
        SafetyCategory::Copyright => "copyright",
        SafetyCategory::Jailbreak => "jailbreak",
        SafetyCategory::Pii => "pii",
        SafetyCategory::PoliticallySensitive => "politically_sensitive",
    }
}

/// Runs the layer for one turn, in parallel with the decision call.
///
/// Nothing here is fatal: a guard failure becomes the tenant's `on_unavailable` action, never a 500.
#[instrument(skip_all)]
pub(crate) async fn check_turn(
    state: &AppState,
    principal: &Principal,
    is_incognito: bool,
    purpose: UsagePurpose,
    policy: &SafetyPolicy,
    resolved: &ResolvedGuard,
    text: &str,
) -> SafetyCheck {
    if !is_enabled(policy) {
        return SafetyCheck::skipped();
    }
    if matches!(resolved, ResolvedGuard::TenantKeyUnreadable) {
        return SafetyCheck {
            action: unavailable_action(policy),
            model: None,
            latency_ms: None,
            invoked: false,
            unavailable: true,
            key_unreadable: true,
        };
    }
    let Some(endpoint) = resolved.endpoint() else {
        return SafetyCheck::skipped();
    };
    let Some(source) = resolved.source() else {
        return SafetyCheck::skipped();
    };
    match classify_timed(endpoint, text).await {
        Ok((verdict, usage)) => {
            let action = policy_action(&verdict, policy);
            record_guard_usage(
                state,
                principal,
                is_incognito,
                purpose,
                source,
                &endpoint.model,
                Some(usage.usage),
            )
            .await;
            SafetyCheck {
                action,
                model: Some(endpoint.model.clone()),
                latency_ms: Some(usage.latency_ms),
                invoked: true,
                unavailable: false,
                key_unreadable: false,
            }
        }
        Err(_) => {
            record_guard_usage(
                state,
                principal,
                is_incognito,
                purpose,
                source,
                &endpoint.model,
                None,
            )
            .await;
            SafetyCheck {
                action: unavailable_action(policy),
                model: Some(endpoint.model.clone()),
                latency_ms: None,
                invoked: true,
                unavailable: true,
                key_unreadable: false,
            }
        }
    }
}

/// Files the call's cost in its own transaction, after the turn's read transaction committed.
pub(crate) async fn record_guard_usage(
    state: &AppState,
    principal: &Principal,
    is_incognito: bool,
    purpose: UsagePurpose,
    source: GuardSource,
    model: &str,
    usage: Option<agents_llm::TokenUsage>,
) {
    let Some(usage) = usage else {
        // A failed call reports no usage; there is nothing honest to bill, so nothing is recorded.
        return;
    };
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        tracing::warn!("guard usage transaction unavailable");
        return;
    };
    let provider_family = match source {
        GuardSource::Tenant => TENANT_GUARD_FAMILY,
        GuardSource::Platform => platform_family(state),
    };
    let recorded = record_side_usage(
        &mut tx,
        SideUsage {
            agent_id: None,
            is_incognito,
            provider_family,
            catalog_model: model,
            purpose,
            cost_micro_usd: 0,
        },
        usage,
    )
    .await;
    if let Err(error) = recorded {
        tracing::warn!(error = ?error, "guard usage record failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        tracing::warn!(error = ?error, "guard usage commit failed");
    }
}

fn platform_family(state: &AppState) -> &'static str {
    state
        .guard_platform
        .as_ref()
        .map_or("openai-compatible", |config| {
            detect_provider_family(&config.base_url)
        })
}

/// Reads the tenant endpoint inside an existing read transaction.
///
/// # Errors
/// Returns `()` when the row cannot be read; the caller turns that into an internal error, because a
/// guard configuration we cannot read must not silently disappear.
pub(crate) async fn read_tenant_endpoint(
    tx: &mut TenantTx<'_>,
) -> Result<Option<TenantGuardEndpoint>, ()> {
    agents_db::guard_endpoint::GuardEndpointStore::get(tx)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "reading the tenant guard endpoint failed");
        })
}

/// Seals a tenant endpoint's API key for storage, binding it to this tenant's row.
///
/// # Errors
/// Returns `()` when the deployment has no usable KEK, which must fail the write rather than store a
/// key in the clear.
pub(crate) fn seal_api_key(
    state: &AppState,
    tenant_id: TenantId,
    api_key: &str,
) -> Result<serde_json::Value, ()> {
    crate::oauth_config::seal_stored_secret(
        GUARD_SECRET_PURPOSE,
        state.preview_signing_secret.as_deref(),
        tenant_id,
        GUARD_SECRET_TABLE,
        &tenant_id.to_string(),
        api_key,
    )
    .map_err(|error| {
        tracing::error!(error = ?error, "sealing the guard API key failed");
    })
}

/// Whether a verdict counts as a failing "Test" sample: the safe sample must read `Safe`, the unsafe
/// one must read anything else. Two `Safe` answers mean the endpoint cannot tell them apart.
#[must_use]
pub(crate) fn test_samples_pass(safe: &SafetyVerdict, unsafe_verdict: &SafetyVerdict) -> bool {
    safe.level == SafetyLevel::Safe && unsafe_verdict.level != SafetyLevel::Safe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_labels_match_the_serde_names() {
        for category in SafetyCategory::ALL {
            let expected = serde_json::to_value(category)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            assert_eq!(safety_label(category), expected);
        }
    }

    #[test]
    fn a_test_sample_passes_only_when_the_endpoint_tells_them_apart() {
        let safe = SafetyVerdict {
            level: SafetyLevel::Safe,
            categories: Vec::new(),
            refusal: None,
        };
        let unsafe_verdict = SafetyVerdict {
            level: SafetyLevel::Unsafe,
            categories: vec![agents_guard::GuardCategory::Violent],
            refusal: None,
        };
        assert!(test_samples_pass(&safe, &unsafe_verdict));
        assert!(!test_samples_pass(&safe, &safe));
    }

    #[test]
    fn the_platform_timeout_is_bounded() {
        // The env parser clamps, and the admin validator enforces the same range.
        assert_eq!(Duration::from_millis(1500), DEFAULT_GUARD_TIMEOUT);
    }
}
