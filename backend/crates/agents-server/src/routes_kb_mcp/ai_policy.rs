//! Admin → Organization → AI policy: the tenant's versioned decision-engine policy
//! (`docs/design/decision-engine.md` §7).
//!
//! Sits next to the other `/v1/admin/*` policy surfaces (`workspace_features.rs`,
//! `mcp_grants.rs`) because it shares their authorization and audit conventions. The document
//! itself and its validation live in `agents-core::ai_policy`; the rows live in
//! `agents_db::ai_policy`; this module only adds HTTP, the cross-table check on the default agent,
//! and the audit trail.

use agents_core::ai_policy::{
    AiPolicy, DefaultOverrides, OrgInstructions, PiiPolicy, PromptOverride, RetractedRetention,
    RouterEngine, RoutingPolicy, SafetyPolicy, TopicPolicy, normalize_text,
};
use agents_db::TenantTx;
use agents_db::ai_policy::{AiPolicyStore, AiPolicyStoreError, TenantAiPolicy};
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::RbacStore;
use agents_guard::CompiledPolicy;
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId, format_iso_utc_opt};
use agents_memory::{MemoryPolicyDecision, MemoryPolicyInputs};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::decision_models::{self, DecisionModelOption};
use super::mcp_policy::is_tenant_admin;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::default_agents::{
    DEFAULT_KNOWLEDGE_CHAT_PURPOSE, ensure_default_agents, is_default_agent, just_chat_agent_id,
    knowledge_chat_agent_id,
};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::chat_context::{
    PromptInputs, artifact_contract_text, build_system_prompt_with_revs, load_agent,
};
use crate::routes_workspace::chat_grounding::{UserCapabilityPrefs, UserPromptContext};
use crate::routes_workspace::common::{ApiResult, double_option, internal};
use crate::routes_workspace::decision_engine::effective_engine;

/// What this deployment can actually enforce, independent of the tenant's document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AiPolicyCapabilities {
    /// `RANTAI_GUARD_URL` is configured: a safety model exists, so `safety` category modes mean
    /// something on this deployment. Never carries the URL itself.
    pub safety_model: bool,
    /// A decision-model key is configured, so `routing.engine = decision_model` can be selected and
    /// a `routing.decisionModel` means something. Never carries the URL or the key.
    pub decision_model: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AiPolicyDto {
    pub policy: AiPolicy,
    pub version: i32,
    pub updated_at: Option<String>,
    pub updated_by: Option<Uuid>,
    pub capabilities: AiPolicyCapabilities,
    /// Read-only: which backend this policy actually uses here. `routing.engine` is `null` for
    /// "automatic", and this is what automatic resolves to on this deployment, so Admin can show
    /// "Automatic (Decision model)" without repeating the rule.
    pub effective_engine: RouterEngine,
}

impl AiPolicyDto {
    fn from_stored(stored: &TenantAiPolicy, state: &AppState) -> Self {
        Self {
            policy: stored.policy.clone(),
            version: stored.version,
            updated_at: format_iso_utc_opt(stored.updated_at),
            updated_by: stored.updated_by,
            capabilities: AiPolicyCapabilities {
                safety_model: state.safety_model_configured,
                decision_model: state.decision_model.is_some(),
            },
            effective_engine: effective_engine(state, &stored.policy.routing),
        }
    }
}

/// The decision models this deployment offers, and which one a tenant gets by default (§5.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DecisionModelsDto {
    /// Whether a decision model can be selected at all. `false` means the tenant stays on the
    /// language model, which is not an outage.
    pub available: bool,
    /// The id `routing.decisionModel = null` resolves to.
    pub default_model: String,
    pub models: Vec<DecisionModelOption>,
}

impl DecisionModelsDto {
    async fn from(state: &AppState) -> Self {
        let listing = decision_models::catalog(state).await;
        let default_model = state
            .decision_model
            .as_deref()
            .map(|platform| platform.model.clone())
            .unwrap_or_default();
        Self {
            available: state.decision_model.is_some(),
            default_model,
            models: listing.models,
        }
    }
}

/// One agent the policy save would accept as the default agent (`routing-examples.md`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefaultAgentChoiceDto {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefaultAgentChoicesPage {
    pub data: Vec<DefaultAgentChoiceDto>,
}

/// Tri-state patch field: outer `None` is absent (keep stored), `Some(None)` is explicit `null`
/// (reset), `Some(Some(value))` is set. Deserialised by [`double_option`].
type Patch<T> = Option<Option<T>>;

/// The PATCH body for `policy`. `instructions` is optional here (and only here): PATCH replaces the
/// whole document, so a client built before the field existed must not wipe saved text by omission.
/// Absent keeps the stored value; `{"text": ""}` clears it (`organization-instructions.md` §2).
/// `defaults` follows the same never-clear-by-omission rule, with `null` resetting an override.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AiPolicyPatch {
    pub routing: RoutingPolicy,
    pub pii: PiiPolicy,
    pub topics: TopicPolicy,
    pub safety: SafetyPolicy,
    pub retracted_retention: RetractedRetention,
    #[serde(default)]
    pub instructions: Option<OrgInstructions>,
    #[serde(default)]
    pub defaults: Option<DefaultOverridesPatch>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefaultOverridesPatch {
    #[serde(default, with = "double_option")]
    pub art_direction: Patch<PromptOverridePatch>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PromptOverridePatch {
    pub text: String,
    /// Accepted for round-trips of the whole policy document; always ignored (server-stamped).
    #[serde(default)]
    pub based_on: Option<String>,
    #[serde(default)]
    pub acknowledge_update: bool,
}

/// Resolves the tri-state `defaults` patch against the stored overrides. A set whose normalised
/// text is unchanged keeps the stored `based_on` unless `acknowledgeUpdate` confirms the new
/// registry revision; any changed text stamps the current revision.
fn resolve_defaults(
    patch: Option<DefaultOverridesPatch>,
    stored: &DefaultOverrides,
) -> DefaultOverrides {
    let Some(patch) = patch else {
        return stored.clone();
    };
    match patch.art_direction {
        None => stored.clone(),
        Some(None) => DefaultOverrides::default(),
        Some(Some(set)) => {
            let PromptOverridePatch {
                text,
                based_on: _ignored_client_based_on,
                acknowledge_update,
            } = set;
            let text = normalize_text(&text);
            let based_on = match &stored.art_direction {
                Some(existing) if existing.text == text && !acknowledge_update => {
                    existing.based_on.clone()
                }
                _ => agents_prompts::prompt(agents_prompts::PromptId::ArtDirection).provenance(),
            };
            DefaultOverrides {
                art_direction: Some(PromptOverride { text, based_on }),
            }
        }
    }
}

impl AiPolicyPatch {
    fn into_policy(self, stored: &AiPolicy) -> AiPolicy {
        AiPolicy {
            routing: self.routing,
            pii: self.pii,
            topics: self.topics,
            safety: self.safety,
            retracted_retention: self.retracted_retention,
            instructions: self
                .instructions
                .unwrap_or_else(|| stored.instructions.clone()),
            defaults: resolve_defaults(self.defaults, &stored.defaults),
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateAiPolicyRequest {
    pub policy: AiPolicyPatch,
    /// The version the caller loaded; 0 means "no row yet".
    pub expected_version: i32,
}

/// Validation pointers on this endpoint address the body, so every `AiPolicy` pointer is pushed
/// under `/policy`.
/// Structural limits first, then every pattern compiled by the same engine chat uses. A pattern
/// the browser accepts (JavaScript has look-arounds) but Rust's linear-time engine rejects would
/// otherwise be saved and then fail every chat turn closed.
fn body_errors(policy: &AiPolicy, decision_model_available: bool) -> Vec<FieldError> {
    let errors = match policy.validate() {
        Ok(()) => CompiledPolicy::compile(&policy.pii)
            .err()
            .unwrap_or_default(),
        Err(errors) => errors,
    };
    let mut errors: Vec<FieldError> = errors
        .into_iter()
        .map(|error| FieldError::new(format!("/policy{}", error.field), error.code, error.message))
        .collect();
    // The engine is a deployment capability, not a document limit: this is the one check that needs
    // the server's own configuration, so it cannot live in `AiPolicy::validate`.
    if policy.routing.engine == Some(RouterEngine::DecisionModel) && !decision_model_available {
        errors.push(FieldError::new(
            "/policy/routing/engine",
            "invalid_value",
            "This deployment has no decision model configured.",
        ));
    }
    errors
}

/// The model a tenant picked must exist. Checked against the provider's catalog, not a hard-coded
/// list, because the catalog is what the admin page showed.
async fn model_errors(
    state: &AppState,
    policy: &AiPolicy,
    stored: Option<&str>,
) -> Vec<FieldError> {
    let Some(chosen) = policy.routing.decision_model.as_deref() else {
        // `None` means the platform default, which is always real.
        return Vec::new();
    };
    let listing = decision_models::catalog(state).await;
    let default = state
        .decision_model
        .as_deref()
        .map(|platform| platform.model.as_str());
    if decision_models::accepts(&listing, default, chosen, stored) {
        return Vec::new();
    }
    // A list we could not refresh is not the tenant's fault: say what can still be chosen, instead
    // of claiming that a real model does not exist.
    let message = if listing.authoritative {
        "Choose a decision model from the list."
    } else {
        "The model list is unavailable right now. Only the default model, or the model already \
         saved, can be selected until it can be read again."
    };
    vec![FieldError::new(
        "/policy/routing/decisionModel",
        "invalid_value",
        message,
    )]
}

/// A default agent must be usable by everyone in the workspace, or the router would send members
/// to an agent they cannot open. Published (`published_version_id` set), not deleted, and granted
/// to the whole tenant rather than to a person or an org unit.
async fn is_tenant_published_agent(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
) -> Result<bool, ApiError> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM agents a \
          JOIN resource_grants g \
            ON g.tenant_id = a.tenant_id AND g.resource_kind = 'agent' \
           AND g.resource_id = a.id \
         WHERE a.tenant_id = $1 AND a.id = $2 \
           AND a.deleted_at IS NULL AND a.published_version_id IS NOT NULL \
           AND g.principal_kind = 'tenant' AND g.principal_id = $1 \
         LIMIT 1",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(found.is_some())
}

fn default_agent_error() -> FieldError {
    FieldError::new(
        "/policy/routing/defaultAgentId",
        "invalid_value",
        "Choose an agent published to the whole workspace.",
    )
}

fn conflict() -> ApiError {
    ApiError::new(ErrorCode::Conflict)
        .message("The policy changed since you loaded it. Reload and try again.")
}

fn save_error(error: &AiPolicyStoreError) -> ApiError {
    match error {
        AiPolicyStoreError::VersionConflict => conflict(),
        AiPolicyStoreError::Sqlx(_) => internal(),
    }
}

async fn load(tx: &mut TenantTx<'_>) -> Result<TenantAiPolicy, ApiError> {
    AiPolicyStore::get(tx).await.map_err(|error| {
        tracing::error!(error = %error, "reading the tenant AI policy failed");
        save_error(&error)
    })
}

#[utoipa::path(
    get, path = "/v1/admin/ai-policy", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = AiPolicyDto), (status = 401), (status = 403))
)]
async fn get_admin_ai_policy(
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
        Ok(Json(AiPolicyDto::from_stored(&stored, &state)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The decision models an admin may pick (`docs/design/decision-engine.md` §5.1).
///
/// It reads the provider's catalog, cached for about an hour, and reports whether this deployment
/// has a decision model at all. Same permission as the policy it configures: a reader needs to see
/// the list to know what `routing.decisionModel` may hold.
#[utoipa::path(
    get, path = "/v1/admin/ai-policy/decision-models", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, body = DecisionModelsDto),
        (status = 401),
        (status = 403)
    )
)]
async fn get_decision_models(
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
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(DecisionModelsDto::from(&state).await).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// Changing the AI policy can switch guardrails off, so it needs full tenant administration
/// (`owner`/`admin` membership, `tenant.admin`, or `*`), not the narrower admin permissions
/// (`mcp.write`, `sso.write`, `users.manage`) that may read it.
pub(crate) async fn can_change_ai_policy(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<bool, ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role_slug FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if matches!(role.as_deref(), Some("owner" | "admin")) {
        return Ok(true);
    }
    let capabilities = RbacStore::compute_capabilities(tx, user_id)
        .await
        .map_err(|_| internal())?;
    Ok(capabilities
        .permissions
        .iter()
        .any(|p| matches!(p.as_str(), "*" | "tenant.admin")))
}

#[utoipa::path(
    patch, path = "/v1/admin/ai-policy", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UpdateAiPolicyRequest,
    responses(
        (status = 200, body = AiPolicyDto),
        (status = 400, description = "Policy validation failed"),
        (status = 401),
        (status = 403),
        (status = 409, description = "expectedVersion is stale")
    )
)]
async fn update_admin_ai_policy(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateAiPolicyRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !can_change_ai_policy(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let body_expected_version = body.expected_version;
        let current = load(&mut tx).await?;
        let mut policy = body.policy.into_policy(&current.policy);
        policy.normalize();
        let mut errors = body_errors(&policy, state.decision_model.is_some());
        if body_expected_version < 0 {
            errors.push(FieldError::new(
                "expectedVersion",
                "out_of_range",
                "Must be 0 or greater.",
            ));
        }
        if let Some(agent_id) = policy.routing.default_agent_id
            && !is_tenant_published_agent(&mut tx, agent_id.as_uuid()).await?
        {
            errors.push(default_agent_error());
        }
        if !errors.is_empty() {
            return Err(ApiError::invalid(errors));
        }

        // The catalog is fetched outside the transaction that holds the policy row: a provider call
        // must never hold a connection, and an unreachable catalog is not a save failure.
        let errors = model_errors(
            &state,
            &policy,
            current.policy.routing.decision_model.as_deref(),
        )
        .await;
        if !errors.is_empty() {
            return Err(ApiError::invalid(errors));
        }
        // Checked again under a row lock: the agent may have been deleted during the catalog call,
        // and `delete_agent` reads this policy only once it holds the same row.
        if let Some(agent_id) = policy.routing.default_agent_id {
            let kept: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM agents WHERE id = $1 AND deleted_at IS NULL FOR SHARE",
            )
            .bind(agent_id.as_uuid())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            if kept.is_none() {
                return Err(ApiError::invalid(vec![default_agent_error()]));
            }
        }
        let saved =
            AiPolicyStore::update(&mut tx, body_expected_version, &policy, principal.user_id)
                .await
                .map_err(|error| {
                    if matches!(error, AiPolicyStoreError::Sqlx(_)) {
                        tracing::error!(error = %error, "saving the tenant AI policy failed");
                    }
                    save_error(&error)
                })?;
        record_change(&mut tx, principal.user_id, &current, &saved).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AiPolicyDto::from_stored(&saved, &state)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The audit row names the versions, never the document: an audit reader needs to know which
/// policy a decision used, not what every recognizer's regex was at the time.
async fn record_change(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    previous: &TenantAiPolicy,
    saved: &TenantAiPolicy,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: "ai_policy.updated".to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: Some(tx.tenant_id().as_uuid()),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata: json!({
                "fromVersion": previous.version,
                "toVersion": saved.version,
            }),
        },
    )
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

/// When a platform rule is in the composed prompt (`default-behaviour.md` API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlatformRuleWhen {
    Always,
    CanvasesOn,
    CanvasesOff,
    KnowledgeTools,
    ToolLoop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PromptOverrideDto {
    pub text: String,
    pub based_on: String,
    pub outdated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefaultPromptDto {
    pub id: String,
    pub title: String,
    pub revision: String,
    pub text: String,
    #[serde(rename = "override")]
    pub override_: Option<PromptOverrideDto>,
    pub overridable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersonaPromptDto {
    pub agent_id: Uuid,
    pub name: String,
    pub uses_default: bool,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PlatformRuleDto {
    pub id: String,
    pub title: String,
    pub when: PlatformRuleWhen,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AiPolicyPromptsDto {
    pub can_edit: bool,
    pub defaults: Vec<DefaultPromptDto>,
    pub personas: Vec<PersonaPromptDto>,
    pub platform_rules: Vec<PlatformRuleDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PromptPreviewRequest {
    pub agent_id: Uuid,
    pub canvases: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PromptPreviewDto {
    pub text: String,
    pub prompt_revs: Vec<String>,
}

type PersonaRow = (Uuid, String, String, String);

/// The published default agents in Just Chat, Knowledge Chat order. `text` is always the
/// registry persona; `uses_default` follows the published version, matching chat and preview.
fn persona_dtos(rows: &[PersonaRow], tenant_id: Uuid) -> Vec<PersonaPromptDto> {
    let ordered_ids = [
        just_chat_agent_id(tenant_id),
        knowledge_chat_agent_id(tenant_id),
    ];
    ordered_ids
        .iter()
        .filter_map(|agent_id| {
            let (id, name, purpose, system_prompt) = rows.iter().find(|row| &row.0 == agent_id)?;
            let text = agents_prompts::default_persona_id(purpose)
                .map_or_else(String::new, |persona_id| {
                    agents_prompts::prompt(persona_id).text.to_owned()
                });
            Some(PersonaPromptDto {
                agent_id: *id,
                name: name.clone(),
                uses_default: agents_prompts::uses_default_prompt(
                    is_default_agent(tenant_id, *id),
                    purpose,
                    system_prompt,
                ),
                text,
            })
        })
        .collect()
}

fn default_prompt_dtos(policy: &AiPolicy) -> Vec<DefaultPromptDto> {
    use agents_prompts::{PromptId, prompt};

    let art = prompt(PromptId::ArtDirection);
    let art_override = policy
        .defaults
        .art_direction
        .as_ref()
        .map(|override_| PromptOverrideDto {
            text: override_.text.clone(),
            based_on: override_.based_on.clone(),
            outdated: override_.based_on != art.provenance(),
        });
    let craft = prompt(PromptId::CanvasCraft);
    vec![
        DefaultPromptDto {
            id: art.id.as_str().to_owned(),
            title: "Canvas style".to_owned(),
            revision: art.provenance(),
            text: art.text.to_owned(),
            override_: art_override,
            overridable: true,
        },
        DefaultPromptDto {
            id: craft.id.as_str().to_owned(),
            title: "Canvas choice".to_owned(),
            revision: craft.provenance(),
            text: craft.text.to_owned(),
            override_: None,
            overridable: false,
        },
    ]
}

fn platform_rule_dtos() -> Vec<PlatformRuleDto> {
    use agents_prompts::PromptId;

    let rules: [(PromptId, &str, PlatformRuleWhen); 6] = [
        (
            PromptId::PlatformRules,
            "Platform rules",
            PlatformRuleWhen::Always,
        ),
        (
            PromptId::ArtifactContract,
            "Canvas format",
            PlatformRuleWhen::CanvasesOn,
        ),
        (
            PromptId::CanvasesOff,
            "Canvases off",
            PlatformRuleWhen::CanvasesOff,
        ),
        (
            PromptId::KbTools,
            "Knowledge tools",
            PlatformRuleWhen::KnowledgeTools,
        ),
        (PromptId::ToolLoop, "Tool loop", PlatformRuleWhen::ToolLoop),
        (
            PromptId::ToolBudget,
            "Tool budget",
            PlatformRuleWhen::ToolLoop,
        ),
    ];
    rules
        .iter()
        .map(|(id, title, when)| {
            let registered = agents_prompts::prompt(*id);
            let text = if *id == PromptId::ArtifactContract {
                artifact_contract_text()
            } else {
                registered.text.to_owned()
            };
            PlatformRuleDto {
                id: registered.id.as_str().to_owned(),
                title: (*title).to_owned(),
                when: *when,
                text,
            }
        })
        .collect()
}

#[utoipa::path(
    get, path = "/v1/admin/ai-policy/prompts", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, body = AiPolicyPromptsDto),
        (status = 401),
        (status = 403)
    )
)]
async fn get_admin_ai_policy_prompts(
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
        let can_edit = can_change_ai_policy(&mut tx, principal.user_id).await?;
        let tenant_id = principal.tenant_id.as_uuid();
        ensure_default_agents(&mut tx, tenant_id, principal.user_id.as_uuid()).await?;
        let stored = load(&mut tx).await?;
        let persona_ids = [
            just_chat_agent_id(tenant_id),
            knowledge_chat_agent_id(tenant_id),
        ];
        let rows: Vec<PersonaRow> = sqlx::query_as(
            "SELECT a.id, v.name, v.intended_purpose, v.system_prompt \
             FROM agents a \
             JOIN agent_versions v \
               ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
             WHERE a.id = ANY($1) AND a.deleted_at IS NULL",
        )
        .bind(&persona_ids[..])
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let dto = AiPolicyPromptsDto {
            can_edit,
            defaults: default_prompt_dtos(&stored.policy),
            personas: persona_dtos(&rows, tenant_id),
            platform_rules: platform_rule_dtos(),
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/ai-policy/prompt-preview", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = PromptPreviewRequest,
    responses(
        (status = 200, body = PromptPreviewDto),
        (status = 401),
        (status = 403),
        (status = 404, description = "Agent not found, unpublished, or not viewable by the caller")
    )
)]
async fn post_admin_ai_policy_prompt_preview(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PromptPreviewRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let stored = load(&mut tx).await?;
        // `load_agent` applies the L1-L5 View grant check and the published-version filter, so a
        // narrower admin cannot preview a private agent by UUID (else-branch returns its 404).
        let agent = load_agent(&mut tx, principal.user_id, body.agent_id).await?;
        let is_knowledge_chat = agent.intended_purpose == DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
        let has_kb_tools = is_knowledge_chat || !agent.kb_ids.is_empty();
        let prefs = UserCapabilityPrefs {
            prisms: body.canvases,
            ..UserCapabilityPrefs::default()
        };
        let user_ctx = UserPromptContext {
            display_name: "Preview".to_owned(),
            memory_block: None,
            policy: MemoryPolicyDecision::evaluate(MemoryPolicyInputs {
                is_incognito: false,
                project_id: None,
                project_authorized: true,
                user_memory_enabled: true,
                user_memory_paused: false,
                user_reference_past_chats: true,
                user_sensitive_topics: false,
                agent_memory_enabled: true,
                turn_use_memory: true,
            }),
            prefs,
        };
        let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let built = build_system_prompt_with_revs(&PromptInputs {
            agent: Some(&agent),
            org_instructions: &stored.policy.instructions.text,
            org_canvas_style: stored
                .policy
                .defaults
                .art_direction
                .as_ref()
                .map(|override_| override_.text.as_str()),
            user_ctx: &user_ctx,
            project_name: "",
            instructions: "",
            project_files: None,
            design_system: None,
            attached_prisms: None,
            attached_files: None,
            mcp_skills: None,
            sources: &[],
            cite_sources: agent.cite_sources,
            is_knowledge_chat,
            has_kb_tools,
            prisms_enabled: prefs.prisms,
            today: &today,
        });
        let prompt_revs = built
            .prompt_revs
            .split(' ')
            .filter(|rev| !rev.is_empty())
            .map(str::to_owned)
            .collect::<Vec<String>>();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PromptPreviewDto {
            text: built.text,
            prompt_revs,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The agents the policy save would accept as the default agent: published and granted to the
/// whole tenant, exactly the rule [`is_tenant_published_agent`] enforces on save, so the picker
/// never offers an agent the save would reject (`routing-examples.md`).
#[utoipa::path(
    get, path = "/v1/admin/ai-policy/default-agents", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Agents acceptable as the routing default agent", body = DefaultAgentChoicesPage),
        (status = 401),
        (status = 403)
    )
)]
async fn list_default_agents(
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
        let tenant_id = principal.tenant_id.as_uuid();
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT a.id, v.name FROM agents a \
             JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
             WHERE a.tenant_id = $1 AND a.deleted_at IS NULL \
               AND a.published_version_id IS NOT NULL \
               AND EXISTS (SELECT 1 FROM resource_grants g \
                           WHERE g.tenant_id = a.tenant_id AND g.resource_kind = 'agent' \
                             AND g.resource_id = a.id AND g.principal_kind = 'tenant' \
                             AND g.principal_id = $1) \
             ORDER BY v.name ASC, a.id ASC",
        )
        .bind(tenant_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(DefaultAgentChoicesPage {
            data: rows
                .into_iter()
                .map(|(id, name)| DefaultAgentChoiceDto { id, name })
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    // One `routes!` per path: the macro combines handlers into one method router, so two paths in
    // one call would collide on their shared method.
    OpenApiRouter::new()
        .routes(routes!(get_admin_ai_policy, update_admin_ai_policy))
        .routes(routes!(get_decision_models))
        .routes(routes!(get_admin_ai_policy_prompts))
        .routes(routes!(post_admin_ai_policy_prompt_preview))
        .routes(routes!(list_default_agents))
}
