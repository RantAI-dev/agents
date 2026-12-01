//! `mcp_delegations` lifecycle: who may use an owner's `shared_individual` credentials.
//!
//! A delegation is a separate, explicit, revocable grant. It is deliberately NOT an ACL
//! `resource_grants` row: sharing credentials is a stronger act than sharing visibility, so it has
//! its own table, its own audit trail, and an immediate effect on dispatch (the dispatch query
//! reads `revoked_at IS NULL` on every call).

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, PrincipalKind};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::mcp_grants::require_mcp_access;
use super::mcp_policy::load_mcp_policy;
use super::mcp_servers::require_global_admin;
use super::{invalid, not_found};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

/// Upper bound on how long one delegation may live without renewal.
const MAX_DELEGATION_DAYS: i64 = 365;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpDelegationDto {
    pub id: Uuid,
    pub server_id: Uuid,
    #[serde(default)]
    pub tool_id: Option<Uuid>,
    pub owner_user_id: Uuid,
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub label: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
    pub active: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpDelegationsResponse {
    pub data: Vec<McpDelegationDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreateMcpDelegationRequest {
    pub principal_kind: String,
    #[serde(default)]
    pub principal_id: Option<Uuid>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub tool_id: Option<Uuid>,
    /// RFC 3339 timestamp. Omitted means "no expiry"; a value in the past is rejected.
    #[serde(default)]
    pub expires_at: Option<String>,
}

fn parse_principal_kind(value: &str) -> Option<PrincipalKind> {
    match value {
        "user" => Some(PrincipalKind::User),
        "org_unit" => Some(PrincipalKind::OrgUnit),
        "tenant" => Some(PrincipalKind::Tenant),
        _ => None,
    }
}

fn parse_expiry(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?
        .with_timezone(&Utc);
    if parsed <= Utc::now() || parsed > Utc::now() + TimeDelta::days(MAX_DELEGATION_DAYS) {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    Ok(Some(parsed))
}

#[utoipa::path(
    get, path = "/v1/mcp/servers/{id}/delegations", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpDelegationsResponse), (status = 401), (status = 403), (status = 404))
)]
async fn list_mcp_delegations(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        type Row = (
            Uuid,
            Option<Uuid>,
            Uuid,
            String,
            Uuid,
            Option<String>,
            Option<String>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            DateTime<Utc>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT d.id, d.tool_id, d.owner_user_id, d.grantee_principal_kind, \
                    d.grantee_principal_id, u.display_name, u.email, d.expires_at, \
                    d.revoked_at, d.created_at \
             FROM mcp_delegations d \
             LEFT JOIN users u ON d.grantee_principal_kind = 'user' AND u.id = d.grantee_principal_id \
             WHERE d.tenant_id = $1 AND d.server_id = $2 \
             ORDER BY d.created_at DESC LIMIT 200",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let now = Utc::now();
        let data = rows
            .into_iter()
            .map(
                |(
                    delegation_id,
                    tool_id,
                    owner_user_id,
                    principal_kind,
                    principal_id,
                    display_name,
                    email,
                    expires_at,
                    revoked_at,
                    created_at,
                )| {
                    let active = revoked_at.is_none()
                        && expires_at.is_none_or(|expires| expires > now);
                    let label = match principal_kind.as_str() {
                        "user" => display_name
                            .filter(|value| !value.trim().is_empty())
                            .or_else(|| email.clone())
                            .unwrap_or_else(|| "Workspace member".to_owned()),
                        "org_unit" => "Group".to_owned(),
                        _ => "Everyone in workspace".to_owned(),
                    };
                    McpDelegationDto {
                        id: delegation_id,
                        server_id: id,
                        tool_id,
                        owner_user_id,
                        principal_kind,
                        principal_id,
                        label,
                        email,
                        expires_at: expires_at.map(format_iso_utc),
                        revoked_at: revoked_at.map(format_iso_utc),
                        active,
                        created_at: format_iso_utc(created_at),
                    }
                },
            )
            .collect();
        Ok(Json(McpDelegationsResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/delegations", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = CreateMcpDelegationRequest,
    responses((status = 200, body = McpDelegationDto), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn create_mcp_delegation(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateMcpDelegationRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let Some(kind) = parse_principal_kind(&body.principal_kind) else {
            return Err(invalid());
        };
        let expires_at = parse_expiry(body.expires_at.as_deref())?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        require_global_admin(&mut tx, principal.user_id, id).await?;
        let policy = load_mcp_policy(&mut tx).await?;
        if !policy.allow_shared_delegation {
            // Creating a delegation while the tenant forbids shared delegation would silently do
            // nothing at dispatch time, which is worse than refusing it here.
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let tenant_uuid = principal.tenant_id.as_uuid();
        let owner_row: Option<(Option<Uuid>, String)> =
            sqlx::query_as("SELECT owner_user_id, credential_mode FROM mcp_servers WHERE id = $1")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        let Some((server_owner, credential_mode)) = owner_row else {
            return Err(not_found());
        };
        if credential_mode != "shared_individual" {
            // A delegation on a personal or tenant_service server would grant nothing; refusing
            // keeps the table meaningful as an audit record of credential sharing.
            return Err(invalid());
        }
        if let Some(tool_id) = body.tool_id {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM mcp_tools WHERE tenant_id = $1 AND server_id = $2 AND id = $3)",
            )
            .bind(tenant_uuid)
            .bind(id)
            .bind(tool_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            if !exists {
                return Err(not_found());
            }
        }
        let (target_id, label, email_out) = match kind {
            PrincipalKind::Tenant => (tenant_uuid, "Everyone in workspace".to_owned(), None),
            PrincipalKind::OrgUnit => {
                let unit_id = body
                    .principal_id
                    .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
                let name: Option<String> =
                    sqlx::query_scalar("SELECT name FROM org_units WHERE tenant_id = $1 AND id = $2")
                        .bind(tenant_uuid)
                        .bind(unit_id)
                        .fetch_optional(tx.conn())
                        .await
                        .map_err(|_| internal())?;
                let Some(name) = name else {
                    return Err(not_found());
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
                    return Err(invalid());
                };
                let Some((uid, name, email)) = row else {
                    return Err(not_found());
                };
                let label = if name.trim().is_empty() {
                    email.clone()
                } else {
                    name
                };
                (uid, label, Some(email))
            }
        };
        let owner_user_id = server_owner.unwrap_or(principal.user_id.as_uuid());
        // `UNIQUE (…, tool_id, …)` treats NULLs as distinct, so a server-wide delegation is
        // upserted with an explicit `IS NOT DISTINCT FROM` update before the insert.
        let reactivated = sqlx::query(
            "UPDATE mcp_delegations SET revoked_at = NULL, expires_at = $5, owner_user_id = $6 \
             WHERE tenant_id = $1 AND server_id = $2 AND tool_id IS NOT DISTINCT FROM $3 \
               AND grantee_principal_kind = $4 AND grantee_principal_id = $7",
        )
        .bind(tenant_uuid)
        .bind(id)
        .bind(body.tool_id)
        .bind(&body.principal_kind)
        .bind(expires_at)
        .bind(owner_user_id)
        .bind(target_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        let delegation_id = if reactivated == 0 {
            let new_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO mcp_delegations \
                   (id, tenant_id, server_id, tool_id, owner_user_id, grantee_principal_kind, \
                    grantee_principal_id, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(new_id)
            .bind(tenant_uuid)
            .bind(id)
            .bind(body.tool_id)
            .bind(owner_user_id)
            .bind(&body.principal_kind)
            .bind(target_id)
            .bind(expires_at)
            .execute(tx.conn())
            .await
            .map_err(super::write_error)?;
            new_id
        } else {
            sqlx::query_scalar(
                "SELECT id FROM mcp_delegations \
                 WHERE tenant_id = $1 AND server_id = $2 AND tool_id IS NOT DISTINCT FROM $3 \
                   AND grantee_principal_kind = $4 AND grantee_principal_id = $5",
            )
            .bind(tenant_uuid)
            .bind(id)
            .bind(body.tool_id)
            .bind(&body.principal_kind)
            .bind(target_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?
        };
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.delegation.created".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({
                    "delegationId": delegation_id,
                    "principalKind": body.principal_kind,
                    "principalId": target_id,
                    "toolId": body.tool_id,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpDelegationDto {
            id: delegation_id,
            server_id: id,
            tool_id: body.tool_id,
            owner_user_id,
            principal_kind: body.principal_kind,
            principal_id: target_id,
            label,
            email: email_out,
            expires_at: expires_at.map(format_iso_utc),
            revoked_at: None,
            active: true,
            created_at: format_iso_utc(Utc::now()),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/mcp/servers/{id}/delegations/{delegation_id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("delegation_id" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 403), (status = 404))
)]
async fn revoke_mcp_delegation(
    State(state): State<AppState>,
    Path((id, delegation_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_mcp_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        require_global_admin(&mut tx, principal.user_id, id).await?;
        let revoked = sqlx::query(
            "UPDATE mcp_delegations SET revoked_at = now() \
             WHERE tenant_id = $1 AND server_id = $2 AND id = $3 AND revoked_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(delegation_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if revoked == 0 {
            return Err(not_found());
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.delegation.revoked".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({ "delegationId": delegation_id }),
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
        .routes(routes!(list_mcp_delegations, create_mcp_delegation))
        .routes(routes!(revoke_mcp_delegation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn principal_kinds_are_limited_to_the_three_supported_scopes() {
        assert!(parse_principal_kind("user").is_some());
        assert!(parse_principal_kind("org_unit").is_some());
        assert!(parse_principal_kind("tenant").is_some());
        assert!(parse_principal_kind("everyone").is_none());
    }

    #[test]
    fn expiry_must_be_a_future_rfc3339_instant() {
        assert!(parse_expiry(None).is_ok_and(|value| value.is_none()));
        assert!(parse_expiry(Some("not-a-date")).is_err());
        assert!(parse_expiry(Some("2000-01-01T00:00:00Z")).is_err());
        assert!(parse_expiry(Some("2999-01-01T00:00:00Z")).is_err());
        let future = (Utc::now() + TimeDelta::days(1)).to_rfc3339();
        assert!(parse_expiry(Some(&future)).is_ok_and(|value| value.is_some()));
    }
}
