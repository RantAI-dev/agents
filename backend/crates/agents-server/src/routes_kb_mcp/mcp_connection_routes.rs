//! HTTP surface for one server's MCP credential: read redacted metadata, write a sealed credential,
//! delete it. Secrets are write-only; nothing here returns one.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::Deserialize;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::mcp_connections::{
    CONNECTION_COLUMNS, ConnectionRow, CredentialHeader, CredentialMaterial, audit_metadata,
    connection_dto, credential_write_scope, scoped_tenant_tx, seal_material,
    unconfigured_connection_dto,
};
use super::mcp_oauth_token::valid_oauth_url;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpsertMcpConnectionRequest {
    pub auth_kind: String,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub api_key_header: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub custom_headers: Option<Vec<McpConnectionHeaderInput>>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_token_url: Option<String>,
    #[serde(default)]
    pub oauth_scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpConnectionHeaderInput {
    pub name: String,
    pub value: String,
}

fn valid_auth_kind(value: &str) -> bool {
    matches!(
        value,
        "none" | "bearer" | "api_key" | "custom_headers" | "oauth2"
    )
}

fn validate_header_arguments(names: &[String]) -> Result<(), ApiError> {
    let probe = agents_mcp::McpAuthHeaders {
        bearer_token: None,
        custom_headers: names
            .iter()
            .map(|name| (name.clone(), "probe".to_owned()))
            .collect(),
    };
    probe
        .validate()
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))
}

fn material_from_request(
    body: &UpsertMcpConnectionRequest,
) -> Result<CredentialMaterial, ApiError> {
    let mut material = CredentialMaterial::default();
    match body.auth_kind.as_str() {
        "none" => {}
        "bearer" => {
            let token = body
                .bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
            material.bearer_token = Some(token.to_owned());
        }
        "api_key" => {
            let key = body
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
            let header = body
                .api_key_header
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("x-api-key")
                .to_ascii_lowercase();
            validate_header_arguments(std::slice::from_ref(&header))?;
            material.api_key_header = Some(header);
            material.api_key = Some(key.to_owned());
        }
        "custom_headers" => {
            let headers = body.custom_headers.clone().unwrap_or_default();
            if headers.is_empty() || headers.len() > 32 {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            for header in &headers {
                if header.value.trim().is_empty() {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
            }
            let names: Vec<String> = headers.iter().map(|h| h.name.clone()).collect();
            validate_header_arguments(&names)?;
            material.custom_headers = headers
                .into_iter()
                .map(|header| CredentialHeader {
                    name: header.name.trim().to_ascii_lowercase(),
                    value: header.value,
                })
                .collect();
        }
        "oauth2" => {
            if body
                .oauth_client_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_none()
                || body
                    .oauth_token_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none()
            {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
        }
        _ => return Err(ApiError::new(ErrorCode::InvalidRequest)),
    }
    Ok(material)
}

fn header_names_for(
    body: &UpsertMcpConnectionRequest,
    material: &CredentialMaterial,
) -> Vec<String> {
    match body.auth_kind.as_str() {
        "api_key" => material
            .api_key_header
            .clone()
            .map(|name| vec![name])
            .unwrap_or_default(),
        "custom_headers" => material
            .custom_headers
            .iter()
            .map(|header| header.name.clone())
            .collect(),
        "bearer" | "oauth2" => vec!["authorization".to_owned()],
        _ => Vec::new(),
    }
}

#[utoipa::path(
    get, path = "/v1/mcp/servers/{id}/connection", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = super::mcp_connections::McpConnectionDto), (status = 401), (status = 404))
)]
async fn get_connection(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let scope = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let (scope, _) = credential_write_scope(&mut tx, principal.user_id, id).await?;
            tx.commit().await.map_err(|_| internal())?;
            scope
        };
        let mut tx = scoped_tenant_tx(&state, principal.tenant_id, scope).await?;
        let row: Option<ConnectionRow> = sqlx::query_as(&format!(
            "SELECT {CONNECTION_COLUMNS} FROM mcp_connections \
             WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        ))
        .bind(id)
        .bind(scope)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let dto = row.map_or_else(unconfigured_connection_dto, connection_dto);
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    put, path = "/v1/mcp/servers/{id}/connection", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertMcpConnectionRequest,
    responses(
        (status = 200, body = super::mcp_connections::McpConnectionDto),
        (status = 400), (status = 401), (status = 403), (status = 404)
    )
)]
async fn put_connection(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertMcpConnectionRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if !valid_auth_kind(&body.auth_kind) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let material = material_from_request(&body)?;
        let header_names = header_names_for(&body, &material);
        let scope = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let (scope, can_write) = credential_write_scope(&mut tx, principal.user_id, id).await?;
            if !can_write {
                return Err(ApiError::new(ErrorCode::PermissionDenied));
            }
            tx.commit().await.map_err(|_| internal())?;
            scope
        };
        let mut tx = scoped_tenant_tx(&state, principal.tenant_id, scope).await?;
        // Reuse the existing row id so the AAD bound to it stays valid across credential rotation.
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM mcp_connections \
             WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        )
        .bind(id)
        .bind(scope)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let conn_id = existing.unwrap_or_else(Uuid::now_v7);
        let sealed = seal_material(&state, principal.tenant_id, &conn_id.to_string(), &material)?;
        let token_url = body.oauth_token_url.as_deref().map(str::trim);
        if body.auth_kind == "oauth2"
            && !token_url
                .is_some_and(|url| valid_oauth_url(url, state.allow_loopback_mcp_for_tests))
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        sqlx::query(
            "DELETE FROM mcp_connections \
             WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        )
        .bind(id)
        .bind(scope)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        sqlx::query(
            "INSERT INTO mcp_connections \
               (id, tenant_id, server_id, user_id, credential_envelope, credential_version, \
                auth_kind, header_names, oauth_token_url, oauth_client_id, oauth_scopes, \
                oauth_expires_at, status, updated_at) \
             VALUES ($1, $2, $3, $4, $5, 1, $6, $7, $8, $9, $10, NULL, $11, now())",
        )
        .bind(conn_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(scope)
        .bind(&sealed)
        .bind(&body.auth_kind)
        .bind(&header_names)
        .bind(token_url)
        .bind(body.oauth_client_id.as_deref().map(str::trim))
        .bind(body.oauth_scopes.clone().unwrap_or_default())
        .bind(if body.auth_kind == "oauth2" {
            "needs_reauth"
        } else {
            "connected"
        })
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.connection.updated".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: audit_metadata(&body.auth_kind, &header_names, scope.is_none()),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(super::mcp_connections::McpConnectionDto {
            configured: true,
            auth_kind: body.auth_kind.clone(),
            status: if body.auth_kind == "oauth2" {
                "needs_reauth".to_owned()
            } else {
                "connected".to_owned()
            },
            header_names,
            oauth_client_id: body.oauth_client_id.clone(),
            oauth_expires_at: None,
            oauth_resource: None,
            oauth_issuer: None,
            updated_at: Some(format_iso_utc(Utc::now())),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/mcp/servers/{id}/connection", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 403), (status = 404))
)]
async fn delete_connection(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let scope = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let (scope, can_write) = credential_write_scope(&mut tx, principal.user_id, id).await?;
            if !can_write {
                return Err(ApiError::new(ErrorCode::PermissionDenied));
            }
            tx.commit().await.map_err(|_| internal())?;
            scope
        };
        let mut tx = scoped_tenant_tx(&state, principal.tenant_id, scope).await?;
        let deleted = sqlx::query(
            "DELETE FROM mcp_connections \
             WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        )
        .bind(id)
        .bind(scope)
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
                action: "mcp.connection.deleted".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: serde_json::json!({ "serviceScoped": scope.is_none() }),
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
        .routes(routes!(get_connection, put_connection))
        .routes(routes!(delete_connection))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_credentials_require_a_non_empty_token() {
        let body = UpsertMcpConnectionRequest {
            auth_kind: "bearer".to_owned(),
            bearer_token: Some("   ".to_owned()),
            api_key_header: None,
            api_key: None,
            custom_headers: None,
            oauth_client_id: None,
            oauth_token_url: None,
            oauth_scopes: None,
        };
        assert!(material_from_request(&body).is_err());
    }

    #[test]
    fn oauth2_requires_a_client_id_and_token_url() {
        let body = UpsertMcpConnectionRequest {
            auth_kind: "oauth2".to_owned(),
            bearer_token: None,
            api_key_header: None,
            api_key: None,
            custom_headers: None,
            oauth_client_id: Some("client".to_owned()),
            oauth_token_url: None,
            oauth_scopes: None,
        };
        assert!(material_from_request(&body).is_err());
    }

    #[test]
    fn forbidden_header_names_are_rejected() {
        let body = UpsertMcpConnectionRequest {
            auth_kind: "custom_headers".to_owned(),
            bearer_token: None,
            api_key_header: None,
            api_key: None,
            custom_headers: Some(vec![McpConnectionHeaderInput {
                name: "Host".to_owned(),
                value: "evil".to_owned(),
            }]),
            oauth_client_id: None,
            oauth_token_url: None,
            oauth_scopes: None,
        };
        assert!(material_from_request(&body).is_err());
    }
}
