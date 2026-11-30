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
        type GrantJoinRow = (
            String,
            Uuid,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<GrantJoinRow> = sqlx::query_as(
                "SELECT g.principal_kind, g.principal_id, g.access_level, \
                        u.display_name, u.email, ou.name \
                 FROM resource_grants g \
                 LEFT JOIN users u ON g.principal_kind = 'user' AND u.id = g.principal_id \
                 LEFT JOIN org_units ou ON g.principal_kind = 'org_unit' \
                   AND ou.tenant_id = g.tenant_id AND ou.id = g.principal_id \
                 WHERE g.tenant_id = $1 AND g.resource_kind = 'project' AND g.resource_id = $2 \
                 ORDER BY CASE g.principal_kind WHEN 'user' THEN 0 WHEN 'org_unit' THEN 1 ELSE 2 END, \
                          g.created_at ASC",
            )
            .bind(tenant_uuid)
            .bind(id)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
        let mut data = Vec::with_capacity(rows.len() + 1);
        let mut has_owner = false;
        for (kind, pid, level, uname, uemail, unit_name) in rows {
            let is_owner = kind == "user" && pid == access.owner_user_id;
            if is_owner {
                has_owner = true;
            }
            let label = match kind.as_str() {
                "user" => uname
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| uemail.clone())
                    .unwrap_or_else(|| "Workspace member".to_owned()),
                "org_unit" => unit_name.unwrap_or_else(|| "Group".to_owned()),
                "tenant" => "Everyone in workspace".to_owned(),
                _ => pid.to_string(),
            };
            data.push(ProjectGrantDto {
                principal_kind: kind,
                principal_id: pid,
                access_level: level,
                label,
                email: uemail,
                is_owner,
            });
        }
        if !has_owner {
            let owner: Option<(String, String)> =
                sqlx::query_as("SELECT display_name, email FROM users WHERE id = $1")
                    .bind(access.owner_user_id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            if let Some((name, email)) = owner {
                data.insert(
                    0,
                    ProjectGrantDto {
                        principal_kind: "user".to_owned(),
                        principal_id: access.owner_user_id,
                        access_level: "admin".to_owned(),
                        label: if name.trim().is_empty() {
                            email.clone()
                        } else {
                            name
                        },
                        email: Some(email),
                        is_owner: true,
                    },
                );
            }
        }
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
        let tenant_uuid = principal.tenant_id.as_uuid();

        let (target_id, label, email_out) = match kind {
            PrincipalKind::Tenant => (tenant_uuid, "Everyone in workspace".to_owned(), None),
            PrincipalKind::OrgUnit => {
                let unit_id = body
                    .principal_id
                    .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
                let name: Option<String> = sqlx::query_scalar(
                    "SELECT name FROM org_units WHERE tenant_id = $1 AND id = $2",
                )
                .bind(tenant_uuid)
                .bind(unit_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
                let Some(name) = name else {
                    return Err(ApiError::new(ErrorCode::NotFound));
                };
                (unit_id, name, None)
            }
            PrincipalKind::User => {
                let row: Option<(Uuid, String, String)> = if let Some(uid) = body.principal_id {
                    sqlx::query_as(
                        "SELECT u.id, u.display_name, u.email FROM users u \
                         JOIN tenant_memberships tm ON tm.user_id = u.id \
                         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND u.id = $2",
                    )
                    .bind(tenant_uuid)
                    .bind(uid)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?
                } else if let Some(email) = body.email.as_deref().map(str::trim)
                    && !email.is_empty()
                {
                    sqlx::query_as(
                        "SELECT u.id, u.display_name, u.email FROM users u \
                         JOIN tenant_memberships tm ON tm.user_id = u.id \
                         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND lower(u.email) = lower($2)",
                    )
                    .bind(tenant_uuid)
                    .bind(email)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?
                } else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                };
                let Some((uid, name, email)) = row else {
                    return Err(ApiError::new(ErrorCode::NotFound));
                };
                let label = if name.trim().is_empty() {
                    email.clone()
                } else {
                    name
                };
                (uid, label, Some(email))
            }
        };

        RbacStore::upsert_resource_grant(&mut tx, "project", id, kind, target_id, level)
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
                    "principalId": target_id,
                    "accessLevel": body.access_level,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(Json(ProjectGrantDto {
            principal_kind: body.principal_kind,
            principal_id: target_id,
            access_level: body.access_level,
            label,
            email: email_out,
            is_owner: matches!(kind, PrincipalKind::User) && target_id == access.owner_user_id,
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
