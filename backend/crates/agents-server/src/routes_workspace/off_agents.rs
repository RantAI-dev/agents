//! Agents a person turned off for themselves (`/v1/me/off-agents`).
//!
//! A pure narrowing of what one person is offered: Auto skips these agents for them, and their
//! clients leave them out of the agent menu. It is not a permission, so a chat that already runs on
//! such an agent keeps working. Every query is scoped to `principal.user_id` as well as the tenant,
//! so one member's choice never reaches another. Just Chat stays on: it answers when no other does.

use std::collections::HashSet;

use agents_db::TenantTx;
use agents_kernel::{ApiError, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::chat_context::load_agent;
use super::common::{ApiResult, internal, invalid_field};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::default_agents::just_chat_agent_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OffAgentsDto {
    /// Agents the caller turned off for themselves in this workspace.
    pub agent_ids: Vec<Uuid>,
}

/// The agents `user` turned off for themselves.
pub(super) async fn off_agents(
    tx: &mut TenantTx<'_>,
    user: UserId,
) -> Result<HashSet<Uuid>, ApiError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT agent_id FROM user_off_agents WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(ids.into_iter().collect())
}

#[utoipa::path(
    get, path = "/v1/me/off-agents", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = OffAgentsDto), (status = 401))
)]
async fn list_off_agents(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let mut agent_ids: Vec<Uuid> = off_agents(&mut tx, principal.user_id)
            .await?
            .into_iter()
            .collect();
        agent_ids.sort_unstable();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(OffAgentsDto { agent_ids }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    put, path = "/v1/me/off-agents/{id}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 204, description = "Off for the caller; repeating it changes nothing"),
        (status = 400, description = "Just Chat is always on"),
        (status = 401),
        (status = 404, description = "Not an agent the caller can chat with")
    )
)]
async fn turn_agent_off(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if id == just_chat_agent_id(principal.tenant_id.as_uuid()) {
            return Err(invalid_field("/id", "always_on", "Just Chat is always on."));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        load_agent(&mut tx, principal.user_id, id).await?;
        sqlx::query(
            "INSERT INTO user_off_agents (tenant_id, user_id, agent_id) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/me/off-agents/{id}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 204, description = "On for the caller again; repeating it changes nothing"),
        (status = 401)
    )
)]
async fn turn_agent_on(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        // No access check: it only removes the caller's own row, and says nothing about the agent.
        sqlx::query(
            "DELETE FROM user_off_agents WHERE tenant_id = $1 AND user_id = $2 AND agent_id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_off_agents))
        .routes(routes!(turn_agent_off, turn_agent_on))
}
