//! CRUD for agent resource grants, guarded by the real five-layer RBAC evaluator.

use agents_db::rbac::{AccessLevel, AuthzRequest, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{AgentGrantDto, AgentGrantsResponse, UpsertAgentGrantRequest};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

fn level(value: &str) -> Option<AccessLevel> {
    match value {
        "view" => Some(AccessLevel::View),
        "edit" => Some(AccessLevel::Edit),
        "admin" => Some(AccessLevel::Admin),
        _ => None,
    }
}

fn principal_kind(value: &str) -> Option<PrincipalKind> {
    match value {
        "user" => Some(PrincipalKind::User),
        "org_unit" => Some(PrincipalKind::OrgUnit),
        "tenant" => Some(PrincipalKind::Tenant),
        _ => None,
    }
}

fn request(user: UserId, id: Uuid, permission: &str, level: AccessLevel) -> AuthzRequest {
    AuthzRequest {
        user_id: user,
        feature_key: "agents".to_owned(),
        permission: format!("agent.{permission}"),
        resource_kind: "agent".to_owned(),
        resource_id: id,
        required_level: level,
        target_org_unit_id: None,
    }
}

async fn grant_label(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    kind: &str,
    principal_id: Uuid,
) -> Result<String, ApiError> {
    let label: Option<String> = match kind {
        "user" => sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
            .bind(principal_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?,
        "org_unit" => {
            sqlx::query_scalar("SELECT name FROM org_units WHERE id = $1 AND tenant_id = $2")
                .bind(principal_id)
                .bind(tenant)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?
        }
        "tenant" => sqlx::query_scalar("SELECT name FROM tenants WHERE id = $1")
            .bind(principal_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?,
        _ => return Ok(principal_id.to_string()),
    };
    Ok(label.unwrap_or_else(|| principal_id.to_string()))
}

#[utoipa::path(
    get, path = "/v1/agents/{id}/grants", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = AgentGrantsResponse), (status = 401), (status = 404))
)]
async fn list_grants(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &request(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        type Row = (String, Uuid, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT principal_kind, principal_id, access_level FROM resource_grants \
             WHERE resource_kind = 'agent' AND resource_id = $1 \
             ORDER BY principal_kind, principal_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let mut data = Vec::with_capacity(rows.len());
        for (kind, principal_id, access_level) in rows {
            data.push(AgentGrantDto {
                label: grant_label(&mut tx, principal.tenant_id.as_uuid(), &kind, principal_id)
                    .await?,
                principal_kind: kind,
                principal_id,
                access_level,
            });
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AgentGrantsResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/agents/{id}/grants", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertAgentGrantRequest,
    responses(
        (status = 200, body = AgentGrantDto),
        (status = 400, description = "Invalid principal kind or access level"),
        (status = 401),
        (status = 404)
    )
)]
async fn upsert_grant(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertAgentGrantRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (Some(kind), Some(level)) = (
            principal_kind(&body.principal_kind),
            level(&body.access_level),
        ) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &request(principal.user_id, id, "edit", AccessLevel::Admin),
            ErrorCode::NotFound,
        )
        .await?;
        RbacStore::upsert_resource_grant(&mut tx, "agent", id, kind, body.principal_id, level)
            .await
            .map_err(|_| internal())?;
        let label = grant_label(
            &mut tx,
            principal.tenant_id.as_uuid(),
            &body.principal_kind,
            body.principal_id,
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AgentGrantDto {
            principal_kind: body.principal_kind,
            principal_id: body.principal_id,
            access_level: body.access_level,
            label,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/agents/{id}/grants/{principalId}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("principalId" = Uuid, Path)),
    responses((status = 204), (status = 400), (status = 401), (status = 404))
)]
async fn delete_grant(
    State(state): State<AppState>,
    Path((id, principal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &request(principal.user_id, id, "edit", AccessLevel::Admin),
            ErrorCode::NotFound,
        )
        .await?;
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT owner_user_id FROM agents WHERE id = $1")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        if owner == Some(principal_id) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let deleted = sqlx::query(
            "DELETE FROM resource_grants WHERE resource_kind = 'agent' AND resource_id = $1 \
             AND principal_id = $2",
        )
        .bind(id)
        .bind(principal_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_grants, upsert_grant))
        .routes(routes!(delete_grant))
}
