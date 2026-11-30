//! RBAC resource grants for Prisms (`user`, `org_unit` group, and `tenant` workspace access),
//! guarded by the five-layer RBAC evaluator and strict tenant membership checks.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{PrismGrantDto, PrismGrantsResponse, UpsertPrismGrantRequest};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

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

fn authz_req(user: UserId, id: Uuid, permission: &str, level: AccessLevel) -> AuthzRequest {
    AuthzRequest {
        user_id: user,
        feature_key: "prisms".to_owned(),
        permission: format!("prism.{permission}"),
        resource_kind: "prism".to_owned(),
        resource_id: id,
        required_level: level,
        target_org_unit_id: None,
    }
}

async fn resolve_principal_info(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    kind: &str,
    principal_id: Uuid,
) -> Result<(String, Option<String>), ApiError> {
    match kind {
        "user" => {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT u.display_name, u.email FROM users u \
                 JOIN tenant_memberships tm ON tm.user_id = u.id \
                 WHERE u.id = $1 AND tm.tenant_id = $2",
            )
            .bind(principal_id)
            .bind(tenant)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            Ok(row.map_or_else(
                || (principal_id.to_string(), None),
                |(name, email)| {
                    let label = if name.trim().is_empty() {
                        email.clone()
                    } else {
                        name
                    };
                    (label, Some(email))
                },
            ))
        }
        "org_unit" => {
            let label: Option<String> =
                sqlx::query_scalar("SELECT name FROM org_units WHERE id = $1 AND tenant_id = $2")
                    .bind(principal_id)
                    .bind(tenant)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            Ok((label.unwrap_or_else(|| principal_id.to_string()), None))
        }
        "tenant" => {
            let label: Option<String> =
                sqlx::query_scalar("SELECT name FROM tenants WHERE id = $1")
                    .bind(principal_id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            Ok((label.unwrap_or_else(|| "Workspace".to_owned()), None))
        }
        _ => Ok((principal_id.to_string(), None)),
    }
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/grants", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PrismGrantsResponse), (status = 401), (status = 404))
)]
async fn list_prism_grants(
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
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        let owner_user_id: Uuid = sqlx::query_scalar(
            "SELECT owner_user_id FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        type Row = (String, Uuid, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT principal_kind, principal_id, access_level FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
             ORDER BY principal_kind, principal_id",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;

        let mut data = Vec::with_capacity(rows.len());
        for (kind, principal_id, access_level) in rows {
            let (label, email) =
                resolve_principal_info(&mut tx, principal.tenant_id.as_uuid(), &kind, principal_id)
                    .await?;
            data.push(PrismGrantDto {
                is_owner: kind == "user" && principal_id == owner_user_id,
                principal_kind: kind,
                principal_id,
                access_level,
                label,
                email,
            });
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PrismGrantsResponse {
            owner_user_id,
            tenant_id: principal.tenant_id.as_uuid(),
            data,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/prisms/{id}/grants", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertPrismGrantRequest,
    responses(
        (status = 200, body = PrismGrantDto),
        (status = 400, description = "Invalid principal, email, or access level"),
        (status = 401),
        (status = 404)
    )
)]
async fn upsert_prism_grant(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertPrismGrantRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (Some(kind), Some(level)) = (
            parse_principal_kind(&body.principal_kind),
            parse_level(&body.access_level),
        ) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "share", AccessLevel::Admin),
            ErrorCode::NotFound,
        )
        .await?;
        let owner_user_id: Uuid = sqlx::query_scalar(
            "SELECT owner_user_id FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let tenant_uuid = principal.tenant_id.as_uuid();
        // Resolve & strictly validate target principal belongs to the caller's tenant.
        let target_id = match kind {
            PrincipalKind::Tenant => {
                if let Some(pid) = body.principal_id
                    && pid != tenant_uuid
                {
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
                tenant_uuid
            }
            PrincipalKind::OrgUnit => {
                let Some(unit_id) = body.principal_id else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                };
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM org_units WHERE id = $1 AND tenant_id = $2)",
                )
                .bind(unit_id)
                .bind(tenant_uuid)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
                if !exists {
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
                unit_id
            }
            PrincipalKind::User => {
                if let Some(uid) = body.principal_id {
                    let member: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
                         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
                    )
                    .bind(tenant_uuid)
                    .bind(uid)
                    .fetch_one(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    if !member {
                        return Err(ApiError::new(ErrorCode::NotFound));
                    }
                    uid
                } else if let Some(email) = body.email.as_deref().map(str::trim)
                    && !email.is_empty()
                {
                    let found: Option<Uuid> = sqlx::query_scalar(
                        "SELECT u.id FROM users u \
                         JOIN tenant_memberships tm ON tm.user_id = u.id \
                         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND lower(u.email) = lower($2) \
                         LIMIT 1",
                    )
                    .bind(tenant_uuid)
                    .bind(email)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    found.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
                } else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
            }
        };

        // Never downgrade the prism's own owner below Admin.
        if kind == PrincipalKind::User && target_id == owner_user_id && level != AccessLevel::Admin
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        RbacStore::upsert_resource_grant(&mut tx, "prism", id, kind, target_id, level)
            .await
            .map_err(|_| internal())?;
        let (label, email) =
            resolve_principal_info(&mut tx, tenant_uuid, &body.principal_kind, target_id).await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "prism.grant.upserted".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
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
        Ok(Json(PrismGrantDto {
            is_owner: kind == PrincipalKind::User && target_id == owner_user_id,
            principal_kind: body.principal_kind,
            principal_id: target_id,
            access_level: body.access_level,
            label,
            email,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}/grants/{principalId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("principalId" = Uuid, Path)),
    responses((status = 204), (status = 400), (status = 401), (status = 404))
)]
async fn delete_prism_grant(
    State(state): State<AppState>,
    Path((id, principal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "share", AccessLevel::Admin),
            ErrorCode::NotFound,
        )
        .await?;
        let owner: Option<Uuid> = sqlx::query_scalar(
            "SELECT owner_user_id FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if owner == Some(principal_id) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let deleted = sqlx::query(
            "DELETE FROM resource_grants WHERE tenant_id = $1 AND resource_kind = 'prism' \
             AND resource_id = $2 AND principal_id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "prism.grant.revoked".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({ "principalId": principal_id }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_prism_grants, upsert_prism_grant))
        .routes(routes!(delete_prism_grant))
}
