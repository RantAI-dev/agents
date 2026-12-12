//! RBAC sharing & Group Project grants (`user`, `org_unit`, `tenant`) for Projects.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::common::{ApiResult, internal};
use super::grant_principals::{list_resource_grants, resolve_grant_principal};
use super::project_access::require_project_access;
use super::project_dto::{
    ProjectGrantDto, ProjectGrantsResponse, ProjectShareDirectoryEntryDto,
    ProjectShareDirectoryResponse, UpsertProjectGrantRequest,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

fn parse_level(value: &str) -> Option<AccessLevel> {
    match value {
        "view" => Some(AccessLevel::View),
        "edit" => Some(AccessLevel::Edit),
        "admin" => Some(AccessLevel::Admin),
        _ => None,
    }
}

fn parse_principal_kind(value: &str) -> Option<PrincipalKind> {
    match value {
        "user" => Some(PrincipalKind::User),
        "org_unit" => Some(PrincipalKind::OrgUnit),
        "tenant" => Some(PrincipalKind::Tenant),
        _ => None,
    }
}

#[utoipa::path(
    get, path = "/v1/projects/{id}/share-directory", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ProjectShareDirectoryResponse), (status = 401), (status = 404))
)]
async fn list_project_share_directory(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        let tenant_uuid = principal.tenant_id.as_uuid();
        let users: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT u.id, u.display_name, u.email FROM users u \
             JOIN tenant_memberships tm ON tm.user_id = u.id \
             WHERE tm.tenant_id = $1 AND tm.status = 'active' \
             ORDER BY u.display_name ASC, u.email ASC LIMIT 200",
        )
        .bind(tenant_uuid)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let units: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM org_units WHERE tenant_id = $1 ORDER BY name ASC LIMIT 200",
        )
        .bind(tenant_uuid)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        let mut data = Vec::with_capacity(users.len() + units.len());
        for (uid, display_name, email) in users {
            let label = if display_name.trim().is_empty() {
                email.clone()
            } else {
                display_name
            };
            data.push(ProjectShareDirectoryEntryDto {
                kind: "user".to_owned(),
                id: uid,
                label,
                secondary: Some(email),
            });
        }
        for (unit_id, name) in units {
            data.push(ProjectShareDirectoryEntryDto {
                kind: "org_unit".to_owned(),
                id: unit_id,
                label: name,
                secondary: Some("Group".to_owned()),
            });
        }
        Ok(Json(ProjectShareDirectoryResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/projects/{id}/grants", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ProjectGrantsResponse), (status = 401), (status = 404))
)]
async fn list_project_grants(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access =
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let tenant_uuid = principal.tenant_id.as_uuid();
        let data = list_resource_grants(&mut tx, "project", id, Some(access.owner_user_id))
            .await?
            .into_iter()
            .map(|grant| ProjectGrantDto {
                principal_kind: grant.kind,
                principal_id: grant.principal.id,
                access_level: grant.access_level,
                label: grant.principal.label,
                email: grant.principal.email,
                is_owner: grant.is_owner,
            })
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ProjectGrantsResponse {
            owner_user_id: access.owner_user_id,
            tenant_id: tenant_uuid,
            data,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/projects/{id}/grants", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertProjectGrantRequest,
    responses((status = 200, body = ProjectGrantDto), (status = 400), (status = 401), (status = 404))
)]
async fn upsert_project_grant(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertProjectGrantRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let Some(kind) = parse_principal_kind(&body.principal_kind) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let Some(level) = parse_level(&body.access_level) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let access =
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        let target =
            resolve_grant_principal(&mut tx, kind, body.principal_id, body.email.as_deref())
                .await?;

        RbacStore::upsert_resource_grant(&mut tx, "project", id, kind, target.id, level)
            .await
            .map_err(|_| internal())?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "project.grant.upserted".to_owned(),
                resource_kind: "project".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: serde_json::json!({
                    "principalKind": body.principal_kind,
                    "principalId": target.id,
                    "accessLevel": body.access_level,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(Json(ProjectGrantDto {
            principal_kind: body.principal_kind,
            principal_id: target.id,
            access_level: body.access_level,
            label: target.label,
            email: target.email,
            is_owner: matches!(kind, PrincipalKind::User) && target.id == access.owner_user_id,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/projects/{id}/grants/{principal_id}", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("principal_id" = Uuid, Path)),
    responses((status = 204), (status = 400), (status = 401), (status = 404))
)]
async fn delete_project_grant(
    State(state): State<AppState>,
    Path((id, principal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access =
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        if principal_id == access.owner_user_id {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let deleted = sqlx::query(
            "DELETE FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'project' \
               AND resource_id = $2 AND principal_id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if deleted == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "project.grant.deleted".to_owned(),
                resource_kind: "project".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: serde_json::json!({ "principalId": principal_id }),
            },
        )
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
        .routes(routes!(list_project_share_directory))
        .routes(routes!(list_project_grants, upsert_project_grant))
        .routes(routes!(delete_project_grant))
}
