//! Workspace feature gates: which member-facing pages a tenant exposes.
//!
//! The gate is deliberately *page*, not *capability*. A workspace that is "Chat & Creations only"
//! hides the Agents / Tools / Knowledge / Prisms management surfaces from members while keeping
//! everything a conversation needs: selecting a published agent, calling admin-configured tools,
//! approving a HITL prompt, and retrieving from authorized knowledge bases.
//!
//! Tenant admins always pass — a gate that could lock an administrator out of their own workspace
//! is an outage, not a policy.

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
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

/// One member-facing page behind a tenant gate.
#[derive(Debug, Clone, Copy)]
pub(crate) enum WorkspaceFeature {
    Agents,
    Tools,
    Knowledge,
    Prisms,
}

impl WorkspaceFeature {
    fn label(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Tools => "tools",
            Self::Knowledge => "knowledge",
            Self::Prisms => "prisms",
        }
    }
}

fn disabled_pages(policy: &TenantFeaturePolicy) -> Vec<&'static str> {
    [
        (WorkspaceFeature::Agents, policy.allow_member_agents_page),
        (WorkspaceFeature::Tools, policy.allow_member_tools_page),
        (
            WorkspaceFeature::Knowledge,
            policy.allow_member_knowledge_page,
        ),
        (WorkspaceFeature::Prisms, policy.allow_member_prisms_page),
    ]
    .into_iter()
    .filter(|(_, allowed)| !allowed)
    .map(|(feature, _)| feature.label())
    .collect()
}

#[derive(Debug, Clone)]
pub(crate) struct TenantFeaturePolicy {
    pub allow_member_agents_page: bool,
    pub allow_member_tools_page: bool,
    pub allow_member_knowledge_page: bool,
    pub allow_member_prisms_page: bool,
    pub updated_by: Option<Uuid>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl Default for TenantFeaturePolicy {
    fn default() -> Self {
        Self {
            allow_member_agents_page: true,
            allow_member_tools_page: true,
            allow_member_knowledge_page: true,
            allow_member_prisms_page: true,
            updated_by: None,
            updated_at: None,
        }
    }
}

impl TenantFeaturePolicy {
    fn allows(&self, feature: WorkspaceFeature) -> bool {
        match feature {
            WorkspaceFeature::Agents => self.allow_member_agents_page,
            WorkspaceFeature::Tools => self.allow_member_tools_page,
            WorkspaceFeature::Knowledge => self.allow_member_knowledge_page,
            WorkspaceFeature::Prisms => self.allow_member_prisms_page,
        }
    }
}

/// Loads the tenant's gate row. A missing row means the documented default (everything allowed);
/// a database failure is propagated so a broken read can never silently widen access.
pub(crate) async fn load_feature_policy(
    tx: &mut TenantTx<'_>,
) -> Result<TenantFeaturePolicy, ApiError> {
    type Row = (bool, bool, bool, bool, Option<Uuid>, DateTime<Utc>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT allow_member_agents_page, allow_member_tools_page, allow_member_knowledge_page, \
                allow_member_prisms_page, updated_by, updated_at \
         FROM tenant_feature_policies WHERE tenant_id = $1",
    )
    .bind(tx.tenant_id().as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(match row {
        Some((
            allow_member_agents_page,
            allow_member_tools_page,
            allow_member_knowledge_page,
            allow_member_prisms_page,
            updated_by,
            updated_at,
        )) => TenantFeaturePolicy {
            allow_member_agents_page,
            allow_member_tools_page,
            allow_member_knowledge_page,
            allow_member_prisms_page,
            updated_by,
            updated_at: Some(updated_at),
        },
        None => TenantFeaturePolicy::default(),
    })
}

/// `Ok(())` when the caller may use the page: tenant admins always may, a member may when the
/// tenant allows it. Any refusal is `403 PermissionDenied`, never `404`, because the page is a
/// workspace-level switch rather than a hidden resource.
pub(crate) async fn require_member_feature(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    feature: WorkspaceFeature,
) -> Result<(), ApiError> {
    if is_tenant_admin(tx, user_id).await? {
        return Ok(());
    }
    let policy = load_feature_policy(tx).await?;
    if policy.allows(feature) {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::PermissionDenied))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkspaceFeaturesDto {
    pub allow_member_agents_page: bool,
    pub allow_member_tools_page: bool,
    pub allow_member_knowledge_page: bool,
    pub allow_member_prisms_page: bool,
    pub is_admin: bool,
    pub can_access_agents_page: bool,
    pub can_access_tools_page: bool,
    pub can_access_knowledge_page: bool,
    pub can_access_prisms_page: bool,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub updated_by: Option<Uuid>,
}

impl WorkspaceFeaturesDto {
    fn from_policy(policy: &TenantFeaturePolicy, is_admin: bool) -> Self {
        Self {
            allow_member_agents_page: policy.allow_member_agents_page,
            allow_member_tools_page: policy.allow_member_tools_page,
            allow_member_knowledge_page: policy.allow_member_knowledge_page,
            allow_member_prisms_page: policy.allow_member_prisms_page,
            is_admin,
            can_access_agents_page: is_admin || policy.allow_member_agents_page,
            can_access_tools_page: is_admin || policy.allow_member_tools_page,
            can_access_knowledge_page: is_admin || policy.allow_member_knowledge_page,
            can_access_prisms_page: is_admin || policy.allow_member_prisms_page,
            updated_at: policy.updated_at.map(format_iso_utc),
            updated_by: policy.updated_by,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateWorkspaceFeaturesRequest {
    #[serde(default)]
    pub allow_member_agents_page: Option<bool>,
    #[serde(default)]
    pub allow_member_tools_page: Option<bool>,
    #[serde(default)]
    pub allow_member_knowledge_page: Option<bool>,
    #[serde(default)]
    pub allow_member_prisms_page: Option<bool>,
}

#[utoipa::path(
    get, path = "/v1/workspace/features", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = WorkspaceFeaturesDto), (status = 401))
)]
async fn get_workspace_features(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let policy = load_feature_policy(&mut tx).await?;
        let is_admin = is_tenant_admin(&mut tx, principal.user_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(WorkspaceFeaturesDto::from_policy(&policy, is_admin)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/workspace-features", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = WorkspaceFeaturesDto), (status = 401), (status = 403))
)]
async fn get_admin_workspace_features(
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
        let policy = load_feature_policy(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(WorkspaceFeaturesDto::from_policy(&policy, true)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/admin/workspace-features", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UpdateWorkspaceFeaturesRequest,
    responses((status = 200, body = WorkspaceFeaturesDto), (status = 401), (status = 403))
)]
async fn update_admin_workspace_features(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateWorkspaceFeaturesRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let current = load_feature_policy(&mut tx).await?;
        let next = TenantFeaturePolicy {
            allow_member_agents_page: body
                .allow_member_agents_page
                .unwrap_or(current.allow_member_agents_page),
            allow_member_tools_page: body
                .allow_member_tools_page
                .unwrap_or(current.allow_member_tools_page),
            allow_member_knowledge_page: body
                .allow_member_knowledge_page
                .unwrap_or(current.allow_member_knowledge_page),
            allow_member_prisms_page: body
                .allow_member_prisms_page
                .unwrap_or(current.allow_member_prisms_page),
            updated_by: Some(principal.user_id.as_uuid()),
            updated_at: Some(Utc::now()),
        };
        sqlx::query(
            "INSERT INTO tenant_feature_policies \
               (tenant_id, allow_member_agents_page, allow_member_tools_page, \
                allow_member_knowledge_page, allow_member_prisms_page, updated_by, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, now()) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               allow_member_agents_page = EXCLUDED.allow_member_agents_page, \
               allow_member_tools_page = EXCLUDED.allow_member_tools_page, \
               allow_member_knowledge_page = EXCLUDED.allow_member_knowledge_page, \
               allow_member_prisms_page = EXCLUDED.allow_member_prisms_page, \
               updated_by = EXCLUDED.updated_by, \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(next.allow_member_agents_page)
        .bind(next.allow_member_tools_page)
        .bind(next.allow_member_knowledge_page)
        .bind(next.allow_member_prisms_page)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "workspace.features.updated".to_owned(),
                resource_kind: "tenant".to_owned(),
                resource_id: Some(principal.tenant_id.as_uuid()),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({
                    "allowMemberAgentsPage": next.allow_member_agents_page,
                    "allowMemberToolsPage": next.allow_member_tools_page,
                    "allowMemberKnowledgePage": next.allow_member_knowledge_page,
                    "allowMemberPrismsPage": next.allow_member_prisms_page,
                    "disabledPages": disabled_pages(&next),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let saved = load_feature_policy(&mut tx).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(WorkspaceFeaturesDto::from_policy(&saved, true)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_workspace_features))
        .routes(routes!(
            get_admin_workspace_features,
            update_admin_workspace_features
        ))
}
