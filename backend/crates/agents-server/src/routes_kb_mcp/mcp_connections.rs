//! Write-only sealed MCP credentials, OAuth 2.1 token resolution, and the refresh lease.
//!
//! Nothing here ever returns secret material to a client: reads expose redacted metadata only, and
//! the sealed envelope is authenticated with AES-256-GCM bound to
//! `(tenant, mcp_connections, row_id, secret_envelope)` so a ciphertext copied to another tenant
//! or row fails to open instead of decrypting.
//!
//! Refresh scaling: a refresh token can be spent exactly once, so the lease lives in the database
//! (`refresh_lock_until` + `refresh_generation`) rather than in a process-wide mutex. Two replicas
//! therefore cannot both redeem the same refresh token, and the write-back is fenced by the
//! generation claimed at the start of the refresh.

use agents_kernel::{ApiError, ErrorCode, TenantId, UserId};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::mcp_oauth_token::{ClientAuth, TokenRequest, post_token_form};
use crate::AppState;
use crate::oauth_config::{open_stored_secret, seal_stored_secret};
use crate::routes_workspace::common::internal;

const CREDENTIAL_TABLE: &str = "mcp_connections";
/// How long one replica may hold the refresh lease before another may take it.
const REFRESH_LEASE_SECONDS: i64 = 30;
/// Lease contention attempts before giving up and asking the caller to re-authorize.
const REFRESH_ATTEMPTS: usize = 3;
const REFRESH_WAIT_MS: u64 = 150;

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
    pub oauth_resource: Option<String>,
    #[serde(default)]
    pub oauth_issuer: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Resolved, non-loggable credential for one server under one credential mode.
pub(crate) struct ResolvedMcpCredential {
    pub headers: agents_mcp::McpAuthHeaders,
    pub auth_kind: String,
    pub status: String,
    /// Cache key for the verified live schema: two members of one tenant can see different tools.
    pub scope_key: String,
}

impl ResolvedMcpCredential {
    #[must_use]
    pub fn unauthenticated(scope_key: String) -> Self {
        Self {
            headers: agents_mcp::McpAuthHeaders::none(),
            auth_kind: "none".to_owned(),
            status: "connected".to_owned(),
            scope_key,
        }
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

fn open_client_secret(
    state: &AppState,
    tenant: TenantId,
    conn_id: Uuid,
    stored: &Value,
) -> Option<String> {
    open_stored_secret(
        "mcp",
        state.preview_signing_secret.as_deref(),
        tenant,
        CREDENTIAL_TABLE,
        &conn_id.to_string(),
        stored,
    )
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

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct ConnectionRow {
    pub id: Uuid,
    pub credential_envelope: Value,
    pub auth_kind: String,
    pub status: String,
    pub header_names: Vec<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_token_url: Option<String>,
    pub oauth_scopes: Vec<String>,
    pub oauth_expires_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub oauth_resource: Option<String>,
    pub oauth_issuer: Option<String>,
    pub oauth_token_auth_method: String,
    pub oauth_client_secret_sealed: Option<Value>,
}

pub(super) const CONNECTION_COLUMNS: &str = "id, credential_envelope, auth_kind, status, \
     header_names, oauth_client_id, oauth_token_url, oauth_scopes, oauth_expires_at, updated_at, \
     oauth_resource, oauth_issuer, oauth_token_auth_method, oauth_client_secret_sealed";

fn is_fresh(row: &ConnectionRow) -> bool {
    row.oauth_expires_at
        .is_none_or(|expires| expires > Utc::now() + TimeDelta::seconds(30))
}

async fn owner_or_admin_user(
    tx: &mut agents_db::TenantTx<'_>,
    user: UserId,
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
/// Returns `Ok(None)` when no connection row exists, so servers that never configured credentials
/// keep working exactly as before. It never falls back to another member's row.
pub(super) async fn load_connection(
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
        .begin_tenant(tenant, user_scope.map(UserId::from_uuid))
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
    let Some(material) =
        open_material(state, tenant, &row.id.to_string(), &row.credential_envelope)
    else {
        return Err(ApiError::new(ErrorCode::Internal));
    };
    Ok(Some((row, material)))
}

fn scope_key(mode: &str, user_scope: Option<Uuid>) -> String {
    match user_scope {
        Some(user) => format!("{mode}:{user}"),
        None => format!("{mode}:service"),
    }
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
    let mut tx = crate::routes_prisms_billing::shared::tenant_tx(state, principal).await?;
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
    let cache_key = scope_key(&mode, user_scope);
    let Some((row, material)) =
        load_connection(state, principal.tenant_id, server_id, user_scope).await?
    else {
        return Ok(ResolvedMcpCredential::unauthenticated(cache_key));
    };
    if row.auth_kind == "oauth2" && !is_fresh(&row) {
        if let Some(refreshed) = refresh_oauth_token(
            state,
            principal.tenant_id,
            server_id,
            user_scope,
            &row,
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
                auth_kind: row.auth_kind,
                status: "connected".to_owned(),
                scope_key: cache_key,
            });
        }
        return Ok(ResolvedMcpCredential {
            headers: agents_mcp::McpAuthHeaders::none(),
            auth_kind: row.auth_kind,
            status: "needs_reauth".to_owned(),
            scope_key: cache_key,
        });
    }
    let headers = build_headers(&row.auth_kind, &material);
    headers
        .validate()
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(ResolvedMcpCredential {
        headers,
        auth_kind: row.auth_kind,
        status: row.status,
        scope_key: cache_key,
    })
}

async fn claim_refresh_lease(
    state: &AppState,
    tenant: TenantId,
    user_scope: Option<Uuid>,
    conn_id: Uuid,
) -> Result<Option<i64>, ApiError> {
    let mut tx = scoped_tenant_tx(state, tenant, user_scope).await?;
    let generation: Option<i64> = sqlx::query_scalar(
        "UPDATE mcp_connections SET refresh_lock_until = now() + make_interval(secs => $2), \
             refresh_generation = refresh_generation + 1 \
         WHERE id = $1 AND (refresh_lock_until IS NULL OR refresh_lock_until < now()) \
         RETURNING refresh_generation",
    )
    .bind(conn_id)
    .bind(REFRESH_LEASE_SECONDS)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(generation)
}

async fn release_refresh_lease(
    state: &AppState,
    tenant: TenantId,
    user_scope: Option<Uuid>,
    conn_id: Uuid,
) {
    let Ok(mut tx) = scoped_tenant_tx(state, tenant, user_scope).await else {
        return;
    };
    let _ = sqlx::query("UPDATE mcp_connections SET refresh_lock_until = NULL WHERE id = $1")
        .bind(conn_id)
        .execute(tx.conn())
        .await;
    let _ = tx.commit().await;
}

/// Redeems one refresh token under a per-connection database lease.
///
/// Returns `Ok(None)` when the token cannot be refreshed (no refresh token, a rejected grant, or
/// the lease stayed with another replica); the caller then reports `needs_reauth` instead of
/// hammering the provider.
async fn refresh_oauth_token(
    state: &AppState,
    tenant: TenantId,
    server_id: Uuid,
    user_scope: Option<Uuid>,
    row: &ConnectionRow,
    material: &CredentialMaterial,
) -> Result<Option<CredentialMaterial>, ApiError> {
    let (Some(client_id), Some(token_url), Some(refresh_token)) = (
        row.oauth_client_id.as_deref(),
        row.oauth_token_url.as_deref(),
        material.refresh_token.as_deref(),
    ) else {
        return Ok(None);
    };
    for _ in 0..REFRESH_ATTEMPTS {
        let Some(generation) = claim_refresh_lease(state, tenant, user_scope, row.id).await? else {
            // Another replica holds the lease; wait for it to land rather than duplicating it.
            tokio::time::sleep(std::time::Duration::from_millis(REFRESH_WAIT_MS)).await;
            if let Some((current_row, current)) =
                load_connection(state, tenant, server_id, user_scope).await?
                && is_fresh(&current_row)
            {
                return Ok(Some(current));
            }
            continue;
        };
        // Re-read under the lease: the previous holder may already have rotated the token.
        let Some((current_row, current)) =
            load_connection(state, tenant, server_id, user_scope).await?
        else {
            release_refresh_lease(state, tenant, user_scope, row.id).await;
            return Ok(None);
        };
        if is_fresh(&current_row) {
            release_refresh_lease(state, tenant, user_scope, row.id).await;
            return Ok(Some(current));
        }
        let client_secret = current_row
            .oauth_client_secret_sealed
            .as_ref()
            .and_then(|sealed| open_client_secret(state, tenant, row.id, sealed));
        let form = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("client_id", client_id.to_owned()),
            ("refresh_token", refresh_token.to_owned()),
            ("scope", current_row.oauth_scopes.join(" ")),
        ];
        let Ok(payload) = post_token_form(
            state,
            TokenRequest {
                url: token_url,
                form,
                resource: current_row.oauth_resource.as_deref(),
                client_auth: ClientAuth::from_stored(
                    &current_row.oauth_token_auth_method,
                    Some(client_id),
                    client_secret.as_deref(),
                ),
            },
        )
        .await
        else {
            release_refresh_lease(state, tenant, user_scope, row.id).await;
            return Ok(None);
        };
        let Some(access_token) = payload
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            release_refresh_lease(state, tenant, user_scope, row.id).await;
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
        let sealed = seal_material(state, tenant, &row.id.to_string(), &next)?;
        let mut tx = scoped_tenant_tx(state, tenant, user_scope).await?;
        // Fenced write-back: a replica whose lease was taken over must not clobber the winner.
        let written = sqlx::query(
            "UPDATE mcp_connections SET credential_envelope = $2, oauth_expires_at = $3, \
                 status = 'connected', refresh_lock_until = NULL, updated_at = now() \
             WHERE id = $1 AND refresh_generation = $4",
        )
        .bind(row.id)
        .bind(&sealed)
        .bind(expires_at)
        .bind(generation)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        tx.commit().await.map_err(|_| internal())?;
        if written == 0 {
            // Another replica rotated first; return its token instead of ours.
            if let Some((_, winner)) = load_connection(state, tenant, server_id, user_scope).await?
            {
                return Ok(Some(winner));
            }
            return Ok(None);
        }
        return Ok(Some(next));
    }
    Ok(None)
}

pub(super) async fn tenant_tx_for_tenant<'a>(
    state: &'a AppState,
    tenant: TenantId,
) -> Result<agents_db::TenantTx<'a>, ApiError> {
    scoped_tenant_tx(state, tenant, None).await
}

pub(super) async fn scoped_tenant_tx<'a>(
    state: &'a AppState,
    tenant: TenantId,
    actor: Option<Uuid>,
) -> Result<agents_db::TenantTx<'a>, ApiError> {
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    pool.begin_tenant(tenant, actor.map(UserId::from_uuid))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

/// Which `mcp_connections` row a credential write targets, and whether the caller may write it.
pub(super) async fn credential_write_scope(
    tx: &mut agents_db::TenantTx<'_>,
    user: UserId,
    server_id: Uuid,
) -> Result<(Option<Uuid>, bool), ApiError> {
    let access = super::mcp_grants::require_mcp_access(
        tx,
        user,
        server_id,
        agents_db::rbac::AccessLevel::View,
    )
    .await?;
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

/// The connection metadata the client is allowed to see: never a secret, never a token.
pub(super) fn connection_dto(row: ConnectionRow) -> McpConnectionDto {
    McpConnectionDto {
        configured: true,
        status: if row
            .oauth_expires_at
            .is_some_and(|expires| expires <= Utc::now())
        {
            "needs_reauth".to_owned()
        } else {
            row.status
        },
        auth_kind: row.auth_kind,
        header_names: row.header_names,
        oauth_client_id: row.oauth_client_id,
        oauth_expires_at: row.oauth_expires_at.map(agents_kernel::format_iso_utc),
        oauth_resource: row.oauth_resource,
        oauth_issuer: row.oauth_issuer,
        updated_at: Some(agents_kernel::format_iso_utc(row.updated_at)),
    }
}

pub(super) fn unconfigured_connection_dto() -> McpConnectionDto {
    McpConnectionDto {
        configured: false,
        auth_kind: "none".to_owned(),
        status: "disconnected".to_owned(),
        header_names: Vec::new(),
        oauth_client_id: None,
        oauth_expires_at: None,
        oauth_resource: None,
        oauth_issuer: None,
        updated_at: None,
    }
}

/// Renders a connection row for the audit trail without ever including credential material.
pub(super) fn audit_metadata(
    auth_kind: &str,
    header_names: &[String],
    service_scoped: bool,
) -> Value {
    json!({
        "authKind": auth_kind,
        "headerNames": header_names,
        "serviceScoped": service_scoped,
    })
}
