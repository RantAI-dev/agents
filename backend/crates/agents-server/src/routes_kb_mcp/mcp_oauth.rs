//! MCP OAuth 2.1 (PKCE S256) start and callback.
//!
//! Transactions live for five minutes, are single-use, bind the originating browser with a
//! per-transaction cookie, and can only be created/consumed through `SECURITY DEFINER` helpers
//! (`*_v3`): a tenant session has no direct table access to pending state or PKCE verifiers.
//!
//! The transaction also records the credential scope, the server security revision, and the RFC
//! 8707 resource, so the callback can write EXACTLY the `mcp_connections` row the sign-in started
//! from — never another member's, and never after the server's authorization model changed.
//!
//! The start route is zero-config: when the caller supplies no endpoints, the server's own OAuth
//! metadata is discovered (RFC 9728 → RFC 8414 → RFC 7591). A server that publishes no usable
//! metadata is not an error — it answers `mode: "manual_token"` with a typed `reasonCode`.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{LOCATION, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::mcp_connections::{
    CredentialMaterial, credential_write_scope, scoped_tenant_tx, seal_material,
    tenant_tx_for_tenant,
};
use super::mcp_oauth_discovery::{DiscoveredOauth, OauthDiscovery, discover_oauth_for_server};
use super::mcp_oauth_token::{ClientAuth, TokenRequest, post_token_form, valid_oauth_url};
use super::mcp_servers::sync_server_tools_by_id;
use crate::AppState;
use crate::http::request_id;
use crate::oauth_config::{open_stored_secret, seal_stored_secret};
use crate::routes_prisms_billing::shared::{authenticate, hex_to_bytes, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

const OAUTH_STATE_TTL_SECONDS: i64 = 300;
const OAUTH_BINDING_COOKIE_PREFIX: &str = "mcp_oauth_binding_";
const OAUTH_CALLBACK_PATH: &str = "/v1/mcp/oauth/callback";
const OAUTH_TX_TABLE: &str = "mcp_oauth_transactions";
const MANUAL_TOKEN_MESSAGE: &str =
    "This server does not support automatic OAuth sign-in; paste an API token or PAT instead.";
/// Length of the state-hash prefix used in the cookie name. Long enough to separate concurrent
/// sign-in tabs, short enough to stay a legal cookie name.
const COOKIE_SUFFIX_LEN: usize = 12;

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartMcpOauthRequest {
    #[serde(default)]
    pub authorize_url: Option<String>,
    #[serde(default)]
    pub token_url: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartMcpOauthResponse {
    /// `oauth_redirect` when the browser must be sent to the provider, `manual_token` otherwise.
    pub mode: String,
    #[serde(default)]
    pub authorize_redirect_url: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// Typed reason for `manual_token`: `dcr_unsupported`, `discovery_unavailable`,
    /// `provider_requires_app`, or `open_public`. Absent for `oauth_redirect`.
    #[serde(default)]
    pub reason_code: Option<String>,
}

impl StartMcpOauthResponse {
    fn manual_token(reason: &str) -> Self {
        Self {
            mode: "manual_token".to_owned(),
            authorize_redirect_url: None,
            state: None,
            message: Some(MANUAL_TOKEN_MESSAGE.to_owned()),
            reason_code: Some(reason.to_owned()),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct OAuthCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn sha256_bytes(value: &str) -> Vec<u8> {
    hex_to_bytes(&agents_mcp::sha256_hex(value))
}

fn binding_cookie_name(state_hash_hex: &str) -> String {
    let prefix = state_hash_hex
        .get(..COOKIE_SUFFIX_LEN)
        .unwrap_or(state_hash_hex);
    format!("{OAUTH_BINDING_COOKIE_PREFIX}{prefix}")
}

fn non_empty(value: Option<&String>) -> Option<&str> {
    value
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

fn clean_scopes(scopes: Option<Vec<String>>) -> Vec<String> {
    scopes
        .unwrap_or_default()
        .into_iter()
        .map(|scope| scope.trim().to_owned())
        .filter(|scope| !scope.is_empty())
        .collect()
}

/// The OAuth `redirect_uri` must be an origin the browser can actually come back to. A dashboard
/// origin the CSRF policy trusts (or a loopback dev origin) wins; otherwise the content origin is
/// used, which is the only host guaranteed to be reachable from the browser in production.
fn callback_redirect_uri(state: &AppState, headers: &HeaderMap) -> String {
    let fallback = format!(
        "{}{}",
        state.content_origin_base.trim_end_matches('/'),
        OAUTH_CALLBACK_PATH
    );
    let Some(origin) = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return fallback;
    };
    let trimmed = origin.trim_end_matches('/');
    let loopback_ok = state.dev_insecure_cookie || state.allow_loopback_mcp_for_tests;
    let is_loopback = loopback_ok
        && (trimmed.starts_with("http://localhost:") || trimmed.starts_with("http://127.0.0.1:"));
    if state.csrf_policy.is_allowed(trimmed) || is_loopback {
        format!("{trimmed}{OAUTH_CALLBACK_PATH}")
    } else {
        fallback
    }
}

/// How the callback should write the credential row.
#[derive(Debug, Clone, Copy)]
struct CredentialScope {
    kind: &'static str,
    user_scope: Option<Uuid>,
}

fn credential_scope_for(mode: &str, caller: Uuid, owner: Option<Uuid>) -> CredentialScope {
    match mode {
        "tenant_service" => CredentialScope {
            kind: "tenant_service",
            user_scope: None,
        },
        "shared_individual" => CredentialScope {
            kind: "shared_individual",
            user_scope: owner.or(Some(caller)),
        },
        _ => CredentialScope {
            kind: "personal",
            user_scope: Some(caller),
        },
    }
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/oauth/start", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = StartMcpOauthRequest,
    responses((status = 200, body = StartMcpOauthResponse), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn start_oauth(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<StartMcpOauthRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let server = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let (_, can_write) = credential_write_scope(&mut tx, principal.user_id, id).await?;
            if !can_write {
                return Err(ApiError::new(ErrorCode::PermissionDenied));
            }
            let row: Option<(String, Option<String>, Option<Uuid>, i64)> = sqlx::query_as(
                "SELECT endpoint_url, catalog_id, owner_user_id, security_revision \
                 FROM mcp_servers WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let mode: String =
                sqlx::query_scalar("SELECT credential_mode FROM mcp_servers WHERE id = $1")
                    .bind(id)
                    .fetch_one(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            row.map(|(endpoint_url, catalog_id, owner, revision)| {
                (endpoint_url, catalog_id, owner, revision, mode)
            })
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
        };
        let (endpoint_url, catalog_id, owner_user_id, security_revision, credential_mode) = server;
        let credential_scope =
            credential_scope_for(&credential_mode, principal.user_id.as_uuid(), owner_user_id);

        let redirect_uri = callback_redirect_uri(&state, &headers);
        let explicit = non_empty(body.authorize_url.as_ref())
            .zip(non_empty(body.token_url.as_ref()))
            .zip(non_empty(body.client_id.as_ref()))
            .map(|((authorize_url, token_url), client_id)| DiscoveredOauth {
                authorize_url: authorize_url.to_owned(),
                token_url: token_url.to_owned(),
                client_id: client_id.to_owned(),
                client_secret: None,
                token_auth_method: "none".to_owned(),
                scopes: Vec::new(),
                resource: None,
                issuer: None,
            });
        let config = match explicit {
            Some(config) => {
                if !valid_oauth_url(&config.authorize_url, state.allow_loopback_mcp_for_tests)
                    || !valid_oauth_url(&config.token_url, state.allow_loopback_mcp_for_tests)
                {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
                config
            }
            None => {
                // An entry that is public by design can never need a sign-in: say so precisely
                // instead of reporting a generic discovery failure.
                if catalog_id
                    .as_deref()
                    .and_then(super::mcp_catalog::catalog_entry)
                    .is_some_and(|entry| entry.auth_mode == "none")
                {
                    return Ok(
                        Json(StartMcpOauthResponse::manual_token("open_public")).into_response()
                    );
                }
                match discover_oauth_for_server(
                    &state,
                    &endpoint_url,
                    catalog_id.as_deref(),
                    &redirect_uri,
                    body.client_id.as_deref(),
                )
                .await
                {
                    OauthDiscovery::Ready(config) => config,
                    OauthDiscovery::Manual { reason } => {
                        return Ok(
                            Json(StartMcpOauthResponse::manual_token(reason)).into_response()
                        );
                    }
                }
            }
        };
        let caller_scopes = clean_scopes(body.scopes.clone());
        let scopes = if caller_scopes.is_empty() {
            config.scopes.clone()
        } else {
            caller_scopes
        };

        let state_token = random_token();
        let code_verifier = random_token();
        let code_challenge = URL_SAFE_NO_PAD.encode(sha256_bytes(&code_verifier));
        let binding = random_token();
        let state_hash_hex = agents_mcp::sha256_hex(&state_token);
        let sealed_verifier = seal_stored_secret(
            "mcp",
            state.preview_signing_secret.as_deref(),
            principal.tenant_id,
            OAUTH_TX_TABLE,
            &state_hash_hex,
            &code_verifier,
        )
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let sealed_client_secret = match config.client_secret.as_deref() {
            Some(secret) => Some(
                seal_stored_secret(
                    "mcp",
                    state.preview_signing_secret.as_deref(),
                    principal.tenant_id,
                    OAUTH_TX_TABLE,
                    &state_hash_hex,
                    secret,
                )
                .map_err(|_| ApiError::new(ErrorCode::Internal))?,
            ),
            None => None,
        };
        let mut tx = tenant_tx_for_tenant(&state, principal.tenant_id).await?;
        sqlx::query(
            "SELECT create_mcp_oauth_tx_v3($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, \
                                         $13, $14, $15, $16, $17)",
        )
        .bind(sha256_bytes(&state_token))
        .bind(sha256_bytes(&binding))
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(id)
        .bind(config.token_url.trim())
        .bind(config.client_id.trim())
        .bind(&redirect_uri)
        .bind(&sealed_verifier)
        .bind(&scopes)
        .bind(Utc::now() + TimeDelta::seconds(OAUTH_STATE_TTL_SECONDS))
        .bind(sealed_client_secret.as_ref())
        .bind(credential_scope.kind)
        .bind(security_revision)
        .bind(config.resource.as_deref())
        .bind(config.issuer.as_deref())
        .bind(&config.token_auth_method)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        let mut redirect = config.authorize_url.trim().to_owned();
        let separator = if redirect.contains('?') { '&' } else { '?' };
        let encoded_scope = scopes.join(" ");
        let resource = config.resource.clone().unwrap_or_default();
        let query = [
            ("response_type", "code"),
            ("client_id", config.client_id.trim()),
            ("redirect_uri", redirect_uri.as_str()),
            ("state", state_token.as_str()),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            // RFC 8707: the MCP 2025-06-18 spec REQUIRES the resource indicator on /authorize.
            ("resource", resource.as_str()),
            ("scope", encoded_scope.as_str()),
        ]
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key}={}", url_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
        redirect.push(separator);
        redirect.push_str(&query);
        let secure = if state.dev_insecure_cookie {
            ""
        } else {
            "; Secure"
        };
        // One cookie per transaction: two concurrent sign-in tabs must never overwrite each
        // other's browser binding.
        let cookie_name = binding_cookie_name(&state_hash_hex);
        let cookie = format!(
            "{cookie_name}={binding}; Path={OAUTH_CALLBACK_PATH}; HttpOnly; \
             SameSite=Lax; Max-Age={OAUTH_STATE_TTL_SECONDS}{secure}"
        );
        Ok((
            StatusCode::OK,
            [(SET_COOKIE, cookie)],
            Json(StartMcpOauthResponse {
                mode: "oauth_redirect".to_owned(),
                authorize_redirect_url: Some(redirect),
                state: Some(state_token),
                message: None,
                reason_code: None,
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn tools_redirect_with_cookie(query: &str, cookie: String) -> Response {
    (
        StatusCode::SEE_OTHER,
        [(LOCATION, format!("/tools?{query}")), (SET_COOKIE, cookie)],
    )
        .into_response()
}

fn clear_binding_cookie(state_hash_hex: &str) -> String {
    format!(
        "{}=; Path={OAUTH_CALLBACK_PATH}; HttpOnly; SameSite=Lax; Max-Age=0",
        binding_cookie_name(state_hash_hex)
    )
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(cookie_name, _)| cookie_name.trim() == name)
        .map(|(_, value)| value.trim().to_owned())
}

#[derive(Debug, sqlx::FromRow)]
struct OauthTransaction {
    server_id: Uuid,
    token_endpoint: String,
    client_id: String,
    redirect_uri: String,
    pkce_verifier_sealed: Value,
    scopes: Vec<String>,
    client_secret_sealed: Option<Value>,
    credential_scope: String,
    server_security_revision: i64,
    oauth_resource: Option<String>,
    oauth_issuer: Option<String>,
    token_auth_method: String,
}

#[utoipa::path(
    get, path = "/v1/mcp/oauth/callback", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("state" = Option<String>, Query), ("code" = Option<String>, Query)),
    responses((status = 303), (status = 400), (status = 401))
)]
async fn mcp_oauth_callback(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let Some(state_token) = query.state.as_deref() else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let state_hash_hex = agents_mcp::sha256_hex(state_token);
        let clear_cookie = clear_binding_cookie(&state_hash_hex);
        if query.error.is_some() {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=provider_error",
                clear_cookie,
            ));
        }
        let Some(code) = query.code.as_deref() else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let Some(binding) = cookie_value(&headers, &binding_cookie_name(&state_hash_hex)) else {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=missing_binding",
                clear_cookie,
            ));
        };
        let mut tx = tenant_tx_for_tenant(&state, principal.tenant_id).await?;
        let consumed: Option<OauthTransaction> = sqlx::query_as(
            "SELECT server_id, token_endpoint, client_id, redirect_uri, pkce_verifier_sealed, \
                    scopes, client_secret_sealed, credential_scope, server_security_revision, \
                    oauth_resource, oauth_issuer, token_auth_method \
             FROM consume_mcp_oauth_tx_v3($1, $2, $3, $4)",
        )
        .bind(sha256_bytes(state_token))
        .bind(sha256_bytes(&binding))
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(transaction) = consumed else {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=invalid_state",
                clear_cookie,
            ));
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let server: Option<(String, Option<Uuid>, i64)> =
            sqlx::query_as("SELECT credential_mode, owner_user_id, security_revision FROM mcp_servers WHERE id = $1")
                .bind(transaction.server_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let Some((credential_mode, owner_user_id, security_revision)) = server else {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=invalid_state",
                clear_cookie,
            ));
        };
        // Re-authorize at the callback: the sign-in must still be allowed to write THIS scope, and
        // the server must not have changed its authorization model since the transaction started.
        let expected = credential_scope_for(
            &credential_mode,
            principal.user_id.as_uuid(),
            owner_user_id,
        );
        if expected.kind != transaction.credential_scope
            || security_revision != transaction.server_security_revision
        {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=security_revision_changed",
                clear_cookie,
            ));
        }
        let can_write = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let (_, can_write) =
                credential_write_scope(&mut tx, principal.user_id, transaction.server_id).await?;
            tx.commit().await.map_err(|_| internal())?;
            can_write
        };
        if !can_write {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=forbidden",
                clear_cookie,
            ));
        }
        let Some(verifier) = open_stored_secret(
            "mcp",
            state.preview_signing_secret.as_deref(),
            principal.tenant_id,
            OAUTH_TX_TABLE,
            &state_hash_hex,
            &transaction.pkce_verifier_sealed,
        ) else {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=invalid_state",
                clear_cookie,
            ));
        };
        let client_secret = transaction.client_secret_sealed.as_ref().and_then(|sealed| {
            open_stored_secret(
                "mcp",
                state.preview_signing_secret.as_deref(),
                principal.tenant_id,
                OAUTH_TX_TABLE,
                &state_hash_hex,
                sealed,
            )
        });
        let form = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", code.to_owned()),
            ("redirect_uri", transaction.redirect_uri.clone()),
            ("client_id", transaction.client_id.clone()),
            ("code_verifier", verifier),
        ];
        let payload = match post_token_form(
            &state,
            TokenRequest {
                url: &transaction.token_endpoint,
                form,
                resource: transaction.oauth_resource.as_deref(),
                client_auth: ClientAuth::from_stored(
                    &transaction.token_auth_method,
                    Some(&transaction.client_id),
                    client_secret.as_deref(),
                ),
            },
        )
        .await
        {
            Ok(payload) => payload,
            Err(_) => {
                return Ok(tools_redirect_with_cookie(
                    "mcp_oauth_error=exchange_failed",
                    clear_cookie,
                ));
            }
        };
        let Some(access_token) = payload
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            return Ok(tools_redirect_with_cookie(
                "mcp_oauth_error=exchange_failed",
                clear_cookie,
            ));
        };
        let material = CredentialMaterial {
            access_token: Some(access_token.to_owned()),
            refresh_token: payload
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::to_owned),
            token_type: payload
                .get("token_type")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..CredentialMaterial::default()
        };
        let expires_at = payload
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|seconds| Utc::now() + TimeDelta::seconds(seconds.clamp(30, 86_400)));
        let scope = expected.user_scope;
        let mut tx = scoped_tenant_tx(&state, principal.tenant_id, scope).await?;
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM mcp_connections \
             WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        )
        .bind(transaction.server_id)
        .bind(scope)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let conn_id = existing.unwrap_or_else(Uuid::now_v7);
        let sealed = seal_material(&state, principal.tenant_id, &conn_id.to_string(), &material)?;
        let sealed_client_secret = match client_secret.as_deref() {
            Some(secret) => Some(
                seal_stored_secret(
                    "mcp",
                    state.preview_signing_secret.as_deref(),
                    principal.tenant_id,
                    "mcp_connections",
                    &conn_id.to_string(),
                    secret,
                )
                .map_err(|_| ApiError::new(ErrorCode::Internal))?,
            ),
            None => None,
        };
        sqlx::query(
            "DELETE FROM mcp_connections \
             WHERE server_id = $1 AND (user_id = $2 OR ($2::uuid IS NULL AND user_id IS NULL))",
        )
        .bind(transaction.server_id)
        .bind(scope)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        sqlx::query(
            "INSERT INTO mcp_connections \
               (id, tenant_id, server_id, user_id, credential_envelope, credential_version, \
                auth_kind, header_names, oauth_token_url, oauth_client_id, oauth_scopes, \
                oauth_expires_at, oauth_resource, oauth_issuer, oauth_token_auth_method, \
                oauth_client_secret_sealed, oauth_redirect_uri, status, updated_at) \
             VALUES ($1, $2, $3, $4, $5, 1, 'oauth2', $6, $7, $8, $9, $10, $11, $12, $13, $14, \
                     $15, 'connected', now())",
        )
        .bind(conn_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(transaction.server_id)
        .bind(scope)
        .bind(&sealed)
        .bind(vec!["authorization".to_owned()])
        .bind(&transaction.token_endpoint)
        .bind(&transaction.client_id)
        .bind(&transaction.scopes)
        .bind(expires_at)
        .bind(transaction.oauth_resource.as_deref())
        .bind(transaction.oauth_issuer.as_deref())
        .bind(&transaction.token_auth_method)
        .bind(sealed_client_secret.as_ref())
        .bind(&transaction.redirect_uri)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.connection.updated".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(transaction.server_id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({
                    "authKind": "oauth2",
                    "via": "oauth_callback",
                    "credentialScope": transaction.credential_scope,
                    "resource": transaction.oauth_resource,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        // Best effort: the browser is about to land on Tools, so the tool list should already be
        // populated. A slow vendor must not turn a successful sign-in into an error page.
        let _ = sync_server_tools_by_id(&state, &principal, transaction.server_id).await;
        Ok(tools_redirect_with_cookie(
            &format!("mcp_connected={}", transaction.server_id),
            clear_cookie,
        ))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(start_oauth))
        .routes(routes!(mcp_oauth_callback))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding_is_conservative() {
        assert_eq!(url_encode("a b/c"), "a%20b%2Fc");
        assert_eq!(
            url_encode("https://x.example/a?b=1"),
            "https%3A%2F%2Fx.example%2Fa%3Fb%3D1"
        );
    }

    #[test]
    fn manual_token_response_carries_a_typed_reason() {
        let response = StartMcpOauthResponse::manual_token("dcr_unsupported");
        assert_eq!(response.mode, "manual_token");
        assert!(response.authorize_redirect_url.is_none());
        assert!(response.state.is_none());
        assert!(response.message.is_some());
        assert_eq!(response.reason_code.as_deref(), Some("dcr_unsupported"));
    }

    #[test]
    fn binding_cookie_name_is_per_transaction() {
        let first = binding_cookie_name(&agents_mcp::sha256_hex("state-a"));
        let second = binding_cookie_name(&agents_mcp::sha256_hex("state-b"));
        assert_ne!(first, second);
        assert!(first.starts_with(OAUTH_BINDING_COOKIE_PREFIX));
        assert_eq!(
            first.len(),
            OAUTH_BINDING_COOKIE_PREFIX.len() + COOKIE_SUFFIX_LEN
        );
    }

    #[test]
    fn credential_scope_follows_the_server_mode() {
        let caller = Uuid::now_v7();
        let owner = Uuid::now_v7();
        assert_eq!(
            credential_scope_for("personal", caller, Some(owner)).user_scope,
            Some(caller)
        );
        assert_eq!(
            credential_scope_for("tenant_service", caller, Some(owner)).user_scope,
            None
        );
        assert_eq!(
            credential_scope_for("shared_individual", caller, Some(owner)).user_scope,
            Some(owner)
        );
        assert_eq!(
            credential_scope_for("tenant_service", caller, Some(owner)).kind,
            "tenant_service"
        );
    }
}
