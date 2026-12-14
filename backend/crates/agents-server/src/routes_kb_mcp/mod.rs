//! Tenant-scoped knowledge, MCP configuration, pipeline runs, and deck validation.

pub(crate) mod agent_binding;
pub(crate) mod ai_policy;
pub(crate) mod decision_models;
pub(crate) mod doc_access;
pub(crate) mod dto;
pub(crate) mod hybrid_search;
mod kb;
mod kb_connectors;
mod kb_deletion_queue;
pub(crate) mod kb_evidence;
pub(crate) mod kb_grants;
mod kb_indexing;
pub(crate) mod kb_key_check;
pub(crate) mod kb_local_reader;
mod kb_original_file;
mod kb_reindex;
pub(crate) mod kb_remote;
pub(crate) mod mcp_catalog;
mod mcp_connection_routes;
pub(crate) mod mcp_connections;
pub(crate) mod mcp_delegations;
pub(crate) mod mcp_grants;
pub(crate) mod mcp_invocations;
pub(crate) mod mcp_live_cache;
mod mcp_oauth;
pub(crate) mod mcp_oauth_discovery;
mod mcp_oauth_token;
pub(crate) mod mcp_policy;
pub(crate) mod mcp_preview;
mod mcp_server_preferences;
mod mcp_server_tools;
pub(crate) mod mcp_servers;
pub(crate) mod mcp_skills;
pub(crate) mod pipeline_execution;
pub(crate) mod pipeline_mapping;
pub(crate) mod pipeline_runs;
mod pipeline_runs_api;
pub(crate) mod pipeline_sources;
mod pipeline_store;
mod pipelines_sandbox;
pub(crate) mod retrieval;
pub(crate) mod safety_model;
pub(crate) mod service_notices;
pub(crate) mod workspace_features;

use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use utoipa_axum::router::OpenApiRouter;
use uuid::Uuid;

use crate::AppState;
use crate::routes_prisms_billing::shared::{authorize, resource_request};
use crate::routes_workspace::common::internal;

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(kb::router())
        .merge(kb_connectors::router())
        .merge(kb_deletion_queue::router())
        .merge(kb_evidence::router())
        .merge(kb_reindex::router())
        .merge(kb_grants::router())
        .merge(kb_original_file::router())
        .merge(kb_remote::router())
        .merge(mcp_servers::router())
        .merge(mcp_server_tools::router())
        .merge(mcp_server_preferences::router())
        .merge(mcp_catalog::router())
        .merge(mcp_connection_routes::router())
        .merge(mcp_grants::router())
        .merge(mcp_delegations::router())
        .merge(mcp_invocations::router())
        .merge(mcp_preview::router())
        .merge(mcp_oauth::router())
        .merge(pipeline_runs_api::router())
        .merge(pipelines_sandbox::router())
        .merge(workspace_features::router())
        .merge(ai_policy::router())
        .merge(safety_model::router())
}

async fn grant_creator(
    tx: &mut TenantTx<'_>,
    user: UserId,
    kind: &str,
    id: Uuid,
) -> Result<(), ApiError> {
    RbacStore::upsert_resource_grant(
        tx,
        kind,
        id,
        PrincipalKind::User,
        user.as_uuid(),
        AccessLevel::Admin,
    )
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

pub(crate) async fn visible_resource_ids(
    tx: &mut TenantTx<'_>,
    user: UserId,
    feature: &str,
    kind: &str,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, ApiError> {
    let units = OrgUnitStore::user_org_unit_ancestors(tx, user)
        .await
        .map_err(|_| internal())?;
    let candidates = sqlx::query_scalar(
        "SELECT DISTINCT resource_id FROM resource_grants
         WHERE resource_kind = $1 AND (cardinality($2::uuid[]) = 0 OR resource_id = ANY($2))
         AND ((principal_kind = 'user' AND principal_id = $3) OR (principal_kind = 'tenant' AND principal_id = tenant_id)
              OR (principal_kind = 'org_unit' AND principal_id = ANY($4)))",
    )
    .bind(kind)
    .bind(ids)
    .bind(user.as_uuid())
    .bind(units)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut visible = Vec::with_capacity(candidates.len());
    for id in candidates {
        let req = resource_request(user, feature, kind, id, "view", AccessLevel::View);
        match authorize(tx, &req, ErrorCode::NotFound).await {
            Ok(()) => visible.push(id),
            Err(err) if err.code == ErrorCode::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(visible)
}

fn write_error(err: sqlx::Error) -> ApiError {
    match err.as_database_error() {
        Some(err) if err.is_unique_violation() => ApiError::new(ErrorCode::Conflict),
        Some(err) if err.is_foreign_key_violation() => ApiError::new(ErrorCode::NotFound),
        _ => internal(),
    }
}

fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound)
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn valid_name(value: &str) -> bool {
    !value.trim().is_empty() && value.trim().chars().count() <= 200
}
