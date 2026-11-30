//! Unified five-layer RBAC evaluation for Knowledge Bases, plus KB sharing/grants routes.
//!
//! Mirrors `routes_workspace::project_access` exactly so directory listing, document reads,
//! hybrid search, chat grounding, and agent KB tools all agree on who holds `View`, `Edit`, or
//! `Admin` on a knowledge base.

use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    KbGrantDto, KbGrantsResponse, KbShareDirectoryEntryDto, KbShareDirectoryResponse,
    UpsertKbGrantRequest,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

#[derive(Debug, Clone, Copy)]
pub(crate) struct KbAccess {
    pub owner_user_id: Option<Uuid>,
    pub can_view: bool,
    pub can_edit: bool,
    pub can_manage_access: bool,
}

/// Checks L1 (`platform_settings`) and L2 (`tenant_features`) gates for `"kb"`.
pub(crate) async fn kb_feature_enabled(tx: &mut TenantTx<'_>) -> Result<bool, ApiError> {
    let platform_enabled: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT is_enabled FROM platform_settings WHERE feature_key = 'kb'), true)",
    )
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if !platform_enabled {
        return Ok(false);
    }
    let tenant_enabled: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT is_enabled FROM tenant_features \
          WHERE tenant_id = $1 AND feature_key = 'kb'), true)",
    )
    .bind(tx.tenant_id().as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(tenant_enabled)
}

fn kb_authz_req(
    user_id: UserId,
    kb_id: Uuid,
    permission: &str,
    level: AccessLevel,
) -> AuthzRequest {
    AuthzRequest {
        user_id,
        feature_key: "kb".to_owned(),
        permission: format!("kb.{permission}"),
        resource_kind: "kb".to_owned(),
        resource_id: kb_id,
        required_level: level,
        target_org_unit_id: None,
    }
}

/// Evaluates effective KB capabilities (`View`, `Edit`, `Admin`) for `user_id`.
/// Returns `Ok(None)` when the KB is missing, feature-disabled, or invisible to the caller.
pub(crate) async fn evaluate_kb_access(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    kb_id: Uuid,
) -> Result<Option<KbAccess>, ApiError> {
    if !kb_feature_enabled(tx).await? {
        return Ok(None);
    }
    let owner_user_id: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT owner_user_id FROM knowledge_base_refs WHERE id = $1")
            .bind(kb_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    let Some(owner_user_id) = owner_user_id else {
        return Ok(None);
    };
    if owner_user_id == Some(user_id.as_uuid()) {
        return Ok(Some(KbAccess {
            owner_user_id,
            can_view: true,
            can_edit: true,
            can_manage_access: true,
        }));
    }
    let tenant_uuid = tx.tenant_id().as_uuid();
    let has_role_assignments: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM role_assignments WHERE tenant_id = $1 AND user_id = $2)",
    )
    .bind(tenant_uuid)
    .bind(user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;

    if has_role_assignments {
        let can_view = matches!(
            RbacStore::authorize(tx, &kb_authz_req(user_id, kb_id, "view", AccessLevel::View))
                .await
                .map_err(|_| internal())?,
            AuthzDecision::Allow
        );
        if !can_view {
            return Ok(None);
        }
        let can_edit = matches!(
            RbacStore::authorize(tx, &kb_authz_req(user_id, kb_id, "edit", AccessLevel::Edit))
                .await
                .map_err(|_| internal())?,
            AuthzDecision::Allow
        );
        let can_manage_access = matches!(
            RbacStore::authorize(
                tx,
                &kb_authz_req(user_id, kb_id, "admin", AccessLevel::Admin)
            )
            .await
            .map_err(|_| internal())?,
            AuthzDecision::Allow
        );
        return Ok(Some(KbAccess {
            owner_user_id,
            can_view,
            can_edit,
            can_manage_access,
        }));
    }

    // Standard workspace member without explicit custom org_roles: enforce L1/L2 (above),
    // active tenant membership, and L5 resource_grants (user / org_unit ancestor / tenant).
    let active_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
          WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
    )
    .bind(tenant_uuid)
    .bind(user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if !active_member {
        return Ok(None);
    }
    let user_units = OrgUnitStore::user_org_unit_ancestors(tx, user_id)
        .await
        .map_err(|_| internal())?;
    let levels: Vec<String> = sqlx::query_scalar(
        "SELECT access_level FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'kb' AND resource_id = $2 \
           AND ((principal_kind = 'user' AND principal_id = $3) \
                OR principal_kind = 'tenant' \
                OR (principal_kind = 'org_unit' AND principal_id = ANY($4)))",
    )
    .bind(tenant_uuid)
    .bind(kb_id)
    .bind(user_id.as_uuid())
    .bind(user_units)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if levels.is_empty() {
        return Ok(None);
    }
    let can_edit = levels
        .iter()
        .any(|l| matches!(l.as_str(), "edit" | "admin"));
    let can_manage_access = levels.iter().any(|l| l == "admin");
    Ok(Some(KbAccess {
        owner_user_id,
        can_view: true,
        can_edit,
        can_manage_access,
    }))
}

/// Requires at least `required` access on `kb_id`; hides invisible KBs behind `404` and reports
/// `403` only when the caller may read the KB but not perform the requested action.
pub(crate) async fn require_kb_access(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    kb_id: Uuid,
    required: AccessLevel,
) -> Result<KbAccess, ApiError> {
    let Some(access) = evaluate_kb_access(tx, user_id, kb_id).await? else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let ok = match required {
        AccessLevel::View => access.can_view,
        AccessLevel::Edit => access.can_edit,
        AccessLevel::Admin => access.can_manage_access,
    };
    if !ok {
        return Err(ApiError::new(if access.can_view {
            ErrorCode::PermissionDenied
        } else {
            ErrorCode::NotFound
        }));
    }
    Ok(access)
}

/// Computes a human-readable visibility summary (`private`, `shared`, `workspace`) for UI badges.
pub(crate) async fn kb_visibility_summary(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    owner_user_id: Option<Uuid>,
) -> Result<String, ApiError> {
    let rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT principal_kind, principal_id FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'kb' AND resource_id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(kb_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if rows.iter().any(|(k, _)| k == "tenant") {
        return Ok("workspace".to_owned());
    }
    let has_other = rows.iter().any(|(k, pid)| {
        k == "org_unit" || (k == "user" && owner_user_id.is_none_or(|owner| *pid != owner))
    });
    Ok(if has_other { "shared" } else { "private" }.to_owned())
}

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
    get, path = "/v1/kb/{id}/share-directory", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = KbShareDirectoryResponse), (status = 401), (status = 403), (status = 404))
)]
async fn list_kb_share_directory(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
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

        let mut data = Vec::with_capacity(users.len().saturating_add(units.len()));
        for (uid, display_name, email) in users {
            let label = if display_name.trim().is_empty() {
                email.clone()
            } else {
                display_name
            };
            data.push(KbShareDirectoryEntryDto {
                kind: "user".to_owned(),
                id: uid,
                label,
                secondary: Some(email),
            });
        }
        for (unit_id, name) in units {
            data.push(KbShareDirectoryEntryDto {
                kind: "org_unit".to_owned(),
                id: unit_id,
                label: name,
                secondary: Some("Group".to_owned()),
            });
        }
        Ok(Json(KbShareDirectoryResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/grants", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = KbGrantsResponse), (status = 401), (status = 404))
)]
async fn list_kb_grants(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access = require_kb_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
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
             WHERE g.tenant_id = $1 AND g.resource_kind = 'kb' AND g.resource_id = $2 \
             ORDER BY CASE g.principal_kind WHEN 'user' THEN 0 WHEN 'org_unit' THEN 1 ELSE 2 END, \
                      g.created_at ASC",
        )
        .bind(tenant_uuid)
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let mut data = Vec::with_capacity(rows.len().saturating_add(1));
        let mut has_owner = false;
        for (kind, pid, level, uname, uemail, unit_name) in rows {
            let is_owner = kind == "user" && Some(pid) == access.owner_user_id;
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
            data.push(KbGrantDto {
                principal_kind: kind,
                principal_id: pid,
                access_level: level,
                label,
                email: uemail,
                is_owner,
            });
        }
        if !has_owner && let Some(owner_id) = access.owner_user_id {
            let owner: Option<(String, String)> =
                sqlx::query_as("SELECT display_name, email FROM users WHERE id = $1")
                    .bind(owner_id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            if let Some((name, email)) = owner {
                data.insert(
                    0,
                    KbGrantDto {
                        principal_kind: "user".to_owned(),
                        principal_id: owner_id,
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
        Ok(Json(KbGrantsResponse {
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
    post, path = "/v1/kb/{id}/grants", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertKbGrantRequest,
    responses((status = 200, body = KbGrantDto), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn upsert_kb_grant(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertKbGrantRequest>,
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
        let access = require_kb_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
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

        RbacStore::upsert_resource_grant(&mut tx, "kb", id, kind, target_id, level)
            .await
            .map_err(|_| internal())?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "kb.grant.upserted".to_owned(),
                resource_kind: "kb".to_owned(),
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

        Ok(Json(KbGrantDto {
            principal_kind: body.principal_kind,
            principal_id: target_id,
            access_level: body.access_level,
            label,
            email: email_out,
            is_owner: matches!(kind, PrincipalKind::User)
                && Some(target_id) == access.owner_user_id,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/kb/{id}/grants/{principal_id}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("principal_id" = Uuid, Path)),
    responses((status = 204), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn delete_kb_grant(
    State(state): State<AppState>,
    Path((id, principal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access = require_kb_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        // Revoking the owner would orphan the KB: nobody could ever administer it again.
        if Some(principal_id) == access.owner_user_id {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let deleted = sqlx::query(
            "DELETE FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'kb' \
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
                action: "kb.grant.deleted".to_owned(),
                resource_kind: "kb".to_owned(),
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
        .routes(routes!(list_kb_share_directory))
        .routes(routes!(list_kb_grants, upsert_kb_grant))
        .routes(routes!(delete_kb_grant))
}
