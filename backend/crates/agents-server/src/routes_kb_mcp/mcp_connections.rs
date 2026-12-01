//! Write-only sealed MCP credentials, OAuth 2.1 PKCE, and the credential resolver used by
//! dispatch, catalog sync, and the test-connection route.
//!
//! Nothing here ever returns secret material to a client: reads expose redacted metadata only, and
//! the sealed envelope is authenticated with AES-256-GCM bound to
//! `(tenant, mcp_connections, row_id, secret_envelope)` so a ciphertext copied to another tenant
//! or row fails to open instead of decrypting.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, TenantId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::mcp_grants::require_mcp_access;
use crate::AppState;
use crate::http::request_id;
use crate::oauth_config::{open_stored_secret, seal_stored_secret};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

const CREDENTIAL_TABLE: &str = "mcp_connections";

/// Refresh tokens are rotated through one process-wide lock so two concurrent tool calls cannot
/// both spend the same refresh token. The row is re-read under the lock (double-checked) so a
/// refresh that already landed while we waited is reused instead of repeated.
static OAUTH_REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CredentialMaterial {
    #[serde(default)]
    pub(super) bearer_token: Option<String>,
    #[serde(default)]
    pub(super) api_key: Option<String>,
    #[serde(default)]
    pub(super) api_key_header: Option<String>,
    #[serde(default)]
    pub(super) custom_headers: Vec<CredentialHeader>,
    #[serde(default)]
    pub(super) access_token: Option<String>,
    #[serde(default)]
    pub(super) refresh_token: Option<String>,
    #[serde(default)]
    pub(super) token_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CredentialHeader {
    pub(super) name: String,
    pub(super) value: String,
}

/// Redacted credential state handed to the client.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpConnectionDto {
    pub configured: bool,
    pub auth_kind: String,
    pub status: String,
    pub header_names: Vec<String>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_expires_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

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

/// Resolved, non-loggable credential for one server under one credential mode.
pub(crate) struct ResolvedMcpCredential {
    pub headers: agents_mcp::McpAuthHeaders,
    pub auth_kind: String,
    pub status: String,
}

impl ResolvedMcpCredential {
    #[must_use]
    pub fn unauthenticated() -> Self {
        Self {
            headers: agents_mcp::McpAuthHeaders::none(),
            auth_kind: "none".to_owned(),
            status: "connected".to_owned(),
        }
    }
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

pub(super) fn seal_material(
    state: &AppState,
    tenant: TenantId,
    row_id: &str,
    material: &CredentialMaterial,
) -> Result<Value, ApiError> {
    let plaintext =
        serde_json::to_string(material).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    seal_stored_secret(
        "mcp",
        state.preview_signing_secret.as_deref(),
        tenant,
        CREDENTIAL_TABLE,
        row_id,
        &plaintext,
    )
    .map_err(|_| ApiError::new(ErrorCode::Internal))
}

fn open_material(
    state: &AppState,
    tenant: TenantId,
    row_id: &str,
    stored: &Value,
) -> Option<CredentialMaterial> {
    let plaintext = open_stored_secret(
        "mcp",
        state.preview_signing_secret.as_deref(),
        tenant,
        CREDENTIAL_TABLE,
        row_id,
        stored,
    )?;
    serde_json::from_str(&plaintext).ok()
}

fn build_headers(auth_kind: &str, material: &CredentialMaterial) -> agents_mcp::McpAuthHeaders {
    let mut headers = agents_mcp::McpAuthHeaders::none();
    match auth_kind {
        "bearer" => headers.bearer_token = material.bearer_token.clone(),
        "oauth2" => headers.bearer_token = material.access_token.clone(),
        "api_key" => {
            if let (Some(name), Some(value)) =
                (material.api_key_header.clone(), material.api_key.clone())
            {
                headers.custom_headers.push((name, value));
            }
        }
        "custom_headers" => {
            headers.custom_headers = material
                .custom_headers
                .iter()
                .map(|header| (header.name.clone(), header.value.clone()))
                .collect();
        }
        _ => {}
    }
    headers
}

type ConnectionRow = (
    Uuid,
    Value,
    String,
    String,
    Vec<String>,
    Option<String>,
    Option<String>,
    Option<Vec<String>>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

type ConnectionMetadataRow = (
    String,
    Vec<String>,
    Option<String>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

const CONNECTION_COLUMNS: &str = "id, credential_envelope, auth_kind, status, header_names, \
     oauth_client_id, oauth_token_url, oauth_scopes, oauth_expires_at, updated_at";

async fn owner_or_admin_user(
    tx: &mut agents_db::TenantTx<'_>,
    user: agents_kernel::UserId,
    server_id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    let row: Option<(Option<Uuid>,)> =
        sqlx::query_as("SELECT owner_user_id FROM mcp_servers WHERE id = $1")
            .bind(server_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    let Some((owner,)) = row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if owner.is_some() {
        return Ok(owner);
    }
    let admin: Option<Uuid> = sqlx::query_scalar(
        "SELECT principal_id FROM resource_grants \
         WHERE resource_kind = 'mcp_server' AND resource_id = $1 \
           AND principal_kind = 'user' AND access_level = 'admin' \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(server_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let _ = user;
    Ok(admin)
}

/// Loads and opens the one connection that applies to this caller/server/mode combination.
///
/// Returns `Ok(unauthenticated)` when no connection row exists, so servers that never configured
/// credentials keep working exactly as before. It never falls back to another member's row.
async fn load_connection(
    state: &AppState,
    tenant: TenantId,
    server_id: Uuid,
    user_scope: Option<Uuid>,
) -> Result<Option<(ConnectionRow, CredentialMaterial)>, ApiError> {
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    // The connection policy is actor-scoped (`user_id IS NULL OR user_id = app_user_id()`), so the
    // transaction must run as the credential's scope owner or the row is invisible.
    let mut tx = pool
        .begin_tenant(tenant, user_scope.map(agents_kernel::UserId::from_uuid))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let row: Option<ConnectionRow> = sqlx::query_as(&format!(
        "SELECT {CONNECTION_COLUMNS} FROM mcp_connections \
         WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
    ))
    .bind(server_id)
    .bind(user_scope)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let Some(material) = open_material(state, tenant, &row.0.to_string(), &row.1) else {
        return Err(ApiError::new(ErrorCode::Internal));
    };
    Ok(Some((row, material)))
}

/// Resolves the credential an outbound MCP request must carry.
///
/// Scope selection is the security boundary: `personal` uses the caller's own row, `tenant_service`
/// uses the service row (`user_id IS NULL`), and `shared_individual` uses the *owner's* row. Callers
/// remain responsible for the policy/delegation checks that gate `shared_individual`.
pub(crate) async fn resolve_mcp_credentials(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    server_id: Uuid,
) -> Result<ResolvedMcpCredential, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    type ServerScopeRow = (String, Option<Uuid>);
    let server: Option<ServerScopeRow> =
        sqlx::query_as("SELECT credential_mode, owner_user_id FROM mcp_servers WHERE id = $1")
            .bind(server_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    let owner = owner_or_admin_user(&mut tx, principal.user_id, server_id).await?;
    tx.commit().await.map_err(|_| internal())?;
    let Some((mode, server_owner)) = server else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let user_scope = match mode.as_str() {
        "tenant_service" => None,
        "shared_individual" => server_owner.or(owner),
        _ => Some(principal.user_id.as_uuid()),
    };
    let Some((row, material)) =
        load_connection(state, principal.tenant_id, server_id, user_scope).await?
    else {
        return Ok(ResolvedMcpCredential::unauthenticated());
    };
    let (conn_id, _, auth_kind, status, _, client_id, token_url, scopes, expires_at, _) = row;
    if auth_kind == "oauth2" {
        let fresh = match expires_at {
            Some(expires) => expires > Utc::now() + TimeDelta::seconds(30),
            None => true,
        };
        if !fresh
            && let Some(refreshed) = refresh_oauth_token(
                state,
                principal.tenant_id,
                server_id,
                user_scope,
                conn_id,
                client_id.as_deref(),
                token_url.as_deref(),
                scopes.unwrap_or_default(),
                &material,
            )
            .await?
        {
            let headers = build_headers("oauth2", &refreshed);
            headers
                .validate()
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            return Ok(ResolvedMcpCredential {
                headers,
                auth_kind,
                status: "connected".to_owned(),
            });
        }
        if !fresh {
            return Ok(ResolvedMcpCredential {
                headers: agents_mcp::McpAuthHeaders::none(),
                auth_kind,
                status: "needs_reauth".to_owned(),
            });
        }
    }
    let headers = build_headers(&auth_kind, &material);
    headers
        .validate()
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(ResolvedMcpCredential {
        headers,
        auth_kind,
        status,
    })
}

#[allow(clippy::too_many_arguments, reason = "one credential refresh context")]
async fn refresh_oauth_token(
    state: &AppState,
    tenant: TenantId,
    server_id: Uuid,
    user_scope: Option<Uuid>,
    conn_id: Uuid,
    client_id: Option<&str>,
    token_url: Option<&str>,
    scopes: Vec<String>,
    material: &CredentialMaterial,
) -> Result<Option<CredentialMaterial>, ApiError> {
    let (Some(client_id), Some(token_url), Some(refresh_token)) =
        (client_id, token_url, material.refresh_token.as_deref())
    else {
        return Ok(None);
    };
    let _guard = OAUTH_REFRESH_LOCK.lock().await;
    // Double-check inside the lock: another task may have refreshed while we waited.
    let Some((row, current)) = load_connection(state, tenant, server_id, user_scope).await? else {
        return Ok(None);
    };
    if row
        .8
        .is_some_and(|expires| expires > Utc::now() + TimeDelta::seconds(30))
    {
        return Ok(Some(current));
    }
    let form = [
        ("grant_type", "refresh_token".to_owned()),
        ("client_id", client_id.to_owned()),
        ("refresh_token", refresh_token.to_owned()),
        ("scope", scopes.join(" ")),
    ];
    let payload = post_form_json(state, token_url, &form).await?;
    let Some(access_token) = payload
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let mut next = current.clone();
    next.access_token = Some(access_token.to_owned());
    if let Some(new_refresh) = payload.get("refresh_token").and_then(Value::as_str) {
        next.refresh_token = Some(new_refresh.to_owned());
    }
    next.token_type = payload
        .get("token_type")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let expires_at = payload
        .get("expires_in")
        .and_then(Value::as_i64)
        .map(|seconds| Utc::now() + TimeDelta::seconds(seconds.clamp(30, 86_400)));
    let sealed = seal_material(state, tenant, &conn_id.to_string(), &next)?;
    let mut tx = scoped_tenant_tx(state, tenant, user_scope).await?;
    sqlx::query(
        "UPDATE mcp_connections SET credential_envelope = $2, oauth_expires_at = $3, \
             status = 'connected', updated_at = now() \
         WHERE id = $1",
    )
    .bind(conn_id)
    .bind(&sealed)
    .bind(expires_at)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Some(next))
}

pub(super) async fn tenant_tx_for_tenant<'a>(
    state: &'a AppState,
    tenant: TenantId,
) -> Result<agents_db::TenantTx<'a>, ApiError> {
    scoped_tenant_tx(state, tenant, None).await
}

async fn scoped_tenant_tx<'a>(
    state: &'a AppState,
    tenant: TenantId,
    actor: Option<Uuid>,
) -> Result<agents_db::TenantTx<'a>, ApiError> {
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    pool.begin_tenant(tenant, actor.map(agents_kernel::UserId::from_uuid))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

pub(super) fn valid_oauth_url(value: &str, allow_loopback: bool) -> bool {
    value.parse::<Uri>().is_ok_and(|uri| {
        let scheme_ok = matches!(uri.scheme_str(), Some("https"))
            || (allow_loopback && matches!(uri.scheme_str(), Some("http")));
        scheme_ok
            && uri.authority().is_some_and(|authority| {
                if authority.as_str().contains('@') {
                    return false;
                }
                let host = authority.host().trim_matches(['[', ']']);
                if host.is_empty() {
                    return false;
                }
                if allow_loopback && matches!(host, "127.0.0.1" | "localhost" | "::1") {
                    return true;
                }
                let lower = host.to_ascii_lowercase();
                if lower.ends_with(".local") || lower.ends_with(".internal") {
                    return false;
                }
                match host.parse::<std::net::IpAddr>() {
                    Ok(ip) => agents_egress::net::is_public(ip),
                    Err(_) => true,
                }
            })
    })
}

pub(super) async fn post_form_json(
    state: &AppState,
    url: &str,
    form: &[(&str, String)],
) -> Result<Value, ApiError> {
    let client =
        if valid_oauth_url(url, state.allow_loopback_mcp_for_tests) && url.starts_with("http://") {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|_| ApiError::new(ErrorCode::Internal))?
        } else {
            let (client, _) =
                agents_egress::build_pinned_client(url, &agents_egress::EgressPolicy::default())
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
            client
        };
    let res = client
        .post(url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .form(form)
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                ApiError::new(ErrorCode::Timeout)
            } else {
                ApiError::new(ErrorCode::UpstreamFailed)
            }
        })?;
    if !res.status().is_success() {
        return Err(ApiError::new(ErrorCode::UpstreamFailed));
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))
}

// -----------------------------------------------------------------------------
// Handlers
// -----------------------------------------------------------------------------

/// Which `mcp_connections` row a credential write targets, and whether the caller may write it.
pub(super) async fn credential_write_scope(
    tx: &mut agents_db::TenantTx<'_>,
    user: agents_kernel::UserId,
    server_id: Uuid,
) -> Result<(Option<Uuid>, bool), ApiError> {
    let access = require_mcp_access(tx, user, server_id, AccessLevel::View).await?;
    let mode: String = sqlx::query_scalar("SELECT credential_mode FROM mcp_servers WHERE id = $1")
        .bind(server_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
    match mode.as_str() {
        "tenant_service" => {
            let can_write = access.can_manage_access;
            Ok((None, can_write))
        }
        "shared_individual" => {
            let is_owner = access.owner_user_id == Some(user.as_uuid());
            Ok((access.owner_user_id, is_owner || access.can_manage_access))
        }
        _ => Ok((Some(user.as_uuid()), true)),
    }
}

#[utoipa::path(
    get, path = "/v1/mcp/servers/{id}/connection", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpConnectionDto), (status = 401), (status = 404))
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
        let row: Option<ConnectionMetadataRow> = sqlx::query_as(
            "SELECT auth_kind, header_names, oauth_client_id, oauth_expires_at, updated_at \
                 FROM mcp_connections \
                 WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        )
        .bind(id)
        .bind(scope)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let dto = match row {
            Some((auth_kind, header_names, oauth_client_id, oauth_expires_at, updated_at)) => {
                McpConnectionDto {
                    configured: true,
                    auth_kind,
                    status: if oauth_expires_at.is_some_and(|expires| expires <= Utc::now()) {
                        "needs_reauth".to_owned()
                    } else {
                        "connected".to_owned()
                    },
                    header_names,
                    oauth_client_id,
                    oauth_expires_at: oauth_expires_at.map(format_iso_utc),
                    updated_at: Some(format_iso_utc(updated_at)),
                }
            }
            None => McpConnectionDto {
                configured: false,
                auth_kind: "none".to_owned(),
                status: "disconnected".to_owned(),
                header_names: Vec::new(),
                oauth_client_id: None,
                oauth_expires_at: None,
                updated_at: None,
            },
        };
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
    responses((status = 200, body = McpConnectionDto), (status = 400), (status = 401), (status = 403), (status = 404))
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
                metadata: json!({
                    "authKind": body.auth_kind,
                    "headerNames": header_names,
                    "serviceScoped": scope.is_none(),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpConnectionDto {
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
                metadata: json!({ "serviceScoped": scope.is_none() }),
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
    fn oauth_urls_require_https_unless_loopback_is_allowed() {
        assert!(valid_oauth_url("https://issuer.example/token", false));
        assert!(!valid_oauth_url("http://issuer.example/token", false));
        assert!(valid_oauth_url("http://127.0.0.1:9/token", true));
    }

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
}
