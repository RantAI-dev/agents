//! MCP OAuth 2.1 (PKCE S256) start and callback.
//!
//! Transactions live for five minutes, are single-use, bind the originating browser with a cookie,
//! and can only be created/consumed through `SECURITY DEFINER` helpers: a tenant session has no
//! direct table access to pending state or PKCE verifiers.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{LOCATION, SET_COOKIE};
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
    CredentialMaterial, credential_write_scope, post_form_json, seal_material,
    tenant_tx_for_tenant, valid_oauth_url,
};
use crate::AppState;
use crate::http::request_id;
use crate::oauth_config::{open_stored_secret, seal_stored_secret};
use crate::routes_prisms_billing::shared::{authenticate, hex_to_bytes, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

const OAUTH_STATE_TTL_SECONDS: i64 = 300;
const OAUTH_BINDING_COOKIE: &str = "mcp_oauth_binding";
const OAUTH_CALLBACK_PATH: &str = "/v1/mcp/oauth/callback";

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartMcpOauthRequest {
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartMcpOauthResponse {
    pub authorize_redirect_url: String,
    pub state: String,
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
        if !valid_oauth_url(&body.authorize_url, state.allow_loopback_mcp_for_tests)
            || !valid_oauth_url(&body.token_url, state.allow_loopback_mcp_for_tests)
            || body.client_id.trim().is_empty()
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let scopes = body
            .scopes
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|scope| scope.trim().to_owned())
            .filter(|scope| !scope.is_empty())
            .collect::<Vec<_>>();
        let mut tx = tenant_tx(&state, &principal).await?;
        let (_, can_write) = credential_write_scope(&mut tx, principal.user_id, id).await?;
        if !can_write {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        tx.commit().await.map_err(|_| internal())?;

        let state_token = random_token();
        let code_verifier = random_token();
        let code_challenge = URL_SAFE_NO_PAD.encode(sha256_bytes(&code_verifier));
        let binding = random_token();
        let redirect_uri = format!(
            "{}{}",
            state.content_origin_base.trim_end_matches('/'),
            OAUTH_CALLBACK_PATH
        );
        let sealed_verifier = seal_stored_secret(
            "mcp",
            state.preview_signing_secret.as_deref(),
            principal.tenant_id,
            "mcp_oauth_transactions",
            &agents_mcp::sha256_hex(&state_token),
            &code_verifier,
        )
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let state_hash = sha256_bytes(&state_token);
        let binding_hash = sha256_bytes(&binding);
        let mut tx = tenant_tx_for_tenant(&state, principal.tenant_id).await?;
        sqlx::query("SELECT create_mcp_oauth_tx($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)")
            .bind(state_hash)
            .bind(binding_hash)
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(id)
            .bind(body.token_url.trim())
            .bind(body.client_id.trim())
            .bind(&redirect_uri)
            .bind(&sealed_verifier)
            .bind(&scopes)
            .bind(Utc::now() + TimeDelta::seconds(OAUTH_STATE_TTL_SECONDS))
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        let mut redirect = body.authorize_url.trim().to_owned();
        let separator = if redirect.contains('?') { '&' } else { '?' };
        let encoded_scope = scopes.join(" ");
        let query = [
            ("response_type", "code"),
            ("client_id", body.client_id.trim()),
            ("redirect_uri", redirect_uri.as_str()),
            ("state", state_token.as_str()),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("scope", encoded_scope.as_str()),
        ]
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key}={}", url_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
        redirect.push(separator);
        redirect.push_str(&query);
        let cookie = format!(
            "{OAUTH_BINDING_COOKIE}={binding}; Path={OAUTH_CALLBACK_PATH}; HttpOnly; \
             SameSite=Lax; Max-Age={OAUTH_STATE_TTL_SECONDS}"
        );
        Ok((
            StatusCode::OK,
            [(SET_COOKIE, cookie)],
            Json(StartMcpOauthResponse {
                authorize_redirect_url: redirect,
                state: state_token,
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

fn url_encode(value: &str) -> String {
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

fn redirect_to(location: &str) -> Response {
    (StatusCode::SEE_OTHER, [(LOCATION, location)]).into_response()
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
        if let Some(error) = query.error.as_deref() {
            let _ = error;
            return Ok(redirect_to("/tools?mcp_oauth_error=provider_error"));
        }
        let (Some(code), Some(state_token)) = (query.code.as_deref(), query.state.as_deref())
        else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let binding = headers
            .get_all(axum::http::header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(name, _)| name.trim() == OAUTH_BINDING_COOKIE)
            .map(|(_, value)| value.trim().to_owned());
        let Some(binding) = binding else {
            return Ok(redirect_to("/tools?mcp_oauth_error=missing_binding"));
        };
        type ConsumedRow = (Uuid, String, String, String, Value, Vec<String>);
        let mut tx = tenant_tx_for_tenant(&state, principal.tenant_id).await?;
        let consumed: Option<ConsumedRow> = sqlx::query_as(
            "SELECT server_id, token_endpoint, client_id, redirect_uri, \
                    pkce_verifier_sealed, scopes \
             FROM consume_mcp_oauth_tx($1, $2, $3, $4)",
        )
        .bind(sha256_bytes(state_token))
        .bind(sha256_bytes(&binding))
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((server_id, token_endpoint, client_id, redirect_uri, sealed_verifier, scopes)) =
            consumed
        else {
            return Ok(redirect_to("/tools?mcp_oauth_error=invalid_state"));
        };
        tx.commit().await.map_err(|_| internal())?;
        let Some(verifier) = open_stored_secret(
            "mcp",
            state.preview_signing_secret.as_deref(),
            principal.tenant_id,
            "mcp_oauth_transactions",
            &agents_mcp::sha256_hex(state_token),
            &sealed_verifier,
        ) else {
            return Ok(redirect_to("/tools?mcp_oauth_error=invalid_state"));
        };
        let form = [
            ("grant_type", "authorization_code".to_owned()),
            ("code", code.to_owned()),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id.clone()),
            ("code_verifier", verifier),
        ];
        let payload = match post_form_json(&state, &token_endpoint, &form).await {
            Ok(payload) => payload,
            Err(_) => return Ok(redirect_to("/tools?mcp_oauth_error=exchange_failed")),
        };
        let Some(access_token) = payload
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            return Ok(redirect_to("/tools?mcp_oauth_error=exchange_failed"));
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
        let mut tx = tenant_tx(&state, &principal).await?;
        let scope = Some(principal.user_id.as_uuid());
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM mcp_connections WHERE server_id = $1 AND user_id = $2",
        )
        .bind(server_id)
        .bind(scope)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let conn_id = existing.unwrap_or_else(Uuid::now_v7);
        let sealed = seal_material(&state, principal.tenant_id, &conn_id.to_string(), &material)?;
        sqlx::query("DELETE FROM mcp_connections WHERE server_id = $1 AND user_id = $2")
            .bind(server_id)
            .bind(scope)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        sqlx::query(
            "INSERT INTO mcp_connections \
               (id, tenant_id, server_id, user_id, credential_envelope, credential_version, \
                auth_kind, header_names, oauth_token_url, oauth_client_id, oauth_scopes, \
                oauth_expires_at, status, updated_at) \
             VALUES ($1, $2, $3, $4, $5, 1, 'oauth2', $6, $7, $8, $9, $10, 'connected', now())",
        )
        .bind(conn_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(server_id)
        .bind(scope)
        .bind(&sealed)
        .bind(vec!["authorization".to_owned()])
        .bind(&token_endpoint)
        .bind(&client_id)
        .bind(&scopes)
        .bind(expires_at)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "mcp.connection.updated".to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(server_id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({ "authKind": "oauth2", "via": "oauth_callback" }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(redirect_to("/tools?mcp_oauth=connected"))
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
}
