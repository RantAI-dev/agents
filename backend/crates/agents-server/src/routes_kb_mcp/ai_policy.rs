//! Admin → Organization → AI policy: the tenant's versioned decision-engine policy
//! (`docs/design/decision-engine.md` §7).
//!
//! Sits next to the other `/v1/admin/*` policy surfaces (`workspace_features.rs`,
//! `mcp_grants.rs`) because it shares their authorization and audit conventions. The document
//! itself and its validation live in `agents-core::ai_policy`; the rows live in
//! `agents_db::ai_policy`; this module only adds HTTP, the cross-table check on the default agent,
//! and the audit trail.

use agents_core::ai_policy::AiPolicy;
use agents_db::TenantTx;
use agents_db::ai_policy::{AiPolicyStore, AiPolicyStoreError, TenantAiPolicy};
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::RbacStore;
use agents_guard::CompiledPolicy;
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId, format_iso_utc_opt};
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

use super::mcp_policy::is_tenant_admin;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

/// What this deployment can actually enforce, independent of the tenant's document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AiPolicyCapabilities {
    /// `RANTAI_GUARD_URL` is configured: a safety model exists, so `safety` category modes mean
    /// something on this deployment. Never carries the URL itself.
    pub safety_model: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AiPolicyDto {
    pub policy: AiPolicy,
    pub version: i32,
    pub updated_at: Option<String>,
    pub updated_by: Option<Uuid>,
    pub capabilities: AiPolicyCapabilities,
}

impl AiPolicyDto {
    fn from_stored(stored: &TenantAiPolicy, safety_model: bool) -> Self {
        Self {
            policy: stored.policy.clone(),
            version: stored.version,
            updated_at: format_iso_utc_opt(stored.updated_at),
            updated_by: stored.updated_by,
            capabilities: AiPolicyCapabilities { safety_model },
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateAiPolicyRequest {
    pub policy: AiPolicy,
    /// The version the caller loaded; 0 means "no row yet".
    pub expected_version: i32,
}

/// Validation pointers on this endpoint address the body, so every `AiPolicy` pointer is pushed
/// under `/policy`.
/// Structural limits first, then every pattern compiled by the same engine chat uses. A pattern
/// the browser accepts (JavaScript has look-arounds) but Rust's linear-time engine rejects would
/// otherwise be saved and then fail every chat turn closed.
fn body_errors(policy: &AiPolicy) -> Vec<FieldError> {
    let errors = match policy.validate() {
        Ok(()) => CompiledPolicy::compile(&policy.pii)
            .err()
            .unwrap_or_default(),
        Err(errors) => errors,
    };
    errors
        .into_iter()
        .map(|error| FieldError::new(format!("/policy{}", error.field), error.code, error.message))
        .collect()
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
        Ok(Json(AiPolicyDto::from_stored(
            &stored,
            state.safety_model_configured,
        ))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// Changing the AI policy can switch guardrails off, so it needs full tenant administration
/// (`owner`/`admin` membership, `tenant.admin`, or `*`), not the narrower admin permissions
/// (`mcp.write`, `sso.write`, `users.manage`) that may read it.
pub(super) async fn can_change_ai_policy(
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
        let mut errors = body_errors(&body.policy);
        if body.expected_version < 0 {
            errors.push(FieldError::new(
                "expectedVersion",
                "out_of_range",
                "Must be 0 or greater.",
            ));
        }
        if let Some(agent_id) = body.policy.routing.default_agent_id
            && !is_tenant_published_agent(&mut tx, agent_id.as_uuid()).await?
        {
            errors.push(FieldError::new(
                "/policy/routing/defaultAgentId",
                "invalid_value",
                "Choose an agent published to the whole workspace.",
            ));
        }
        if !errors.is_empty() {
            return Err(ApiError::invalid(errors));
        }

        let current = load(&mut tx).await?;
        let saved = AiPolicyStore::update(
            &mut tx,
            body.expected_version,
            &body.policy,
            principal.user_id,
        )
        .await
        .map_err(|error| {
            if matches!(error, AiPolicyStoreError::Sqlx(_)) {
                tracing::error!(error = %error, "saving the tenant AI policy failed");
            }
            save_error(&error)
        })?;
        record_change(&mut tx, principal.user_id, &current, &saved).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AiPolicyDto::from_stored(
            &saved,
            state.safety_model_configured,
        ))
        .into_response())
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

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(get_admin_ai_policy, update_admin_ai_policy))
}
