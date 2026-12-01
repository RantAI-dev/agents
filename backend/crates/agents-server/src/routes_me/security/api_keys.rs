//! Personal scoped API keys (`rai_pat_…`).
//!
//! Only a SHA-256 hash is stored; the raw secret is returned exactly once, at creation. The first
//! 12 characters are kept as a display prefix, which is useless as a credential.

use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::{audit, field_error, internal, random_bytes, sha256};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::ApiResult;

/// Scopes a personal API key may carry. Anything else is rejected instead of silently dropped.
const ALLOWED_KEY_SCOPES: &[&str] = &[
    "chat:read",
    "chat:write",
    "kb:read",
    "kb:write",
    "agents:read",
];
/// Bounded so a runaway client cannot grow the key table without limit.
const MAX_ACTIVE_KEYS: i64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiKeyDto {
    pub id: Uuid,
    pub name: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiKeysResponse {
    pub data: Vec<ApiKeyDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateApiKeyRequest {
    pub name: String,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub expires_in_days: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiKeyCreatedResponse {
    pub key: ApiKeyDto,
    /// Returned exactly once; only its SHA-256 hash is stored.
    pub secret: String,
}

type ApiKeyRow = (
    Uuid,
    String,
    String,
    Vec<String>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

fn api_key_dto(row: ApiKeyRow) -> ApiKeyDto {
    ApiKeyDto {
        id: row.0,
        name: row.1,
        key_prefix: row.2,
        scopes: row.3,
        expires_at: row.4.map(format_iso_utc),
        last_used_at: row.5.map(format_iso_utc),
        revoked_at: row.6.map(format_iso_utc),
        created_at: format_iso_utc(row.7),
    }
}

const API_KEY_COLUMNS: &str = "id, name, key_prefix, scopes, expires_at, last_used_at, revoked_at, \
     created_at";

#[utoipa::path(
    get,
    path = "/v1/me/api-keys",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller's API keys (hashes are never returned)", body = ApiKeysResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_api_keys(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows = sqlx::query_as::<_, ApiKeyRow>(&format!(
            "SELECT {API_KEY_COLUMNS} FROM user_api_keys \
             WHERE tenant_id = $1 AND user_id = $2 ORDER BY created_at DESC, id DESC"
        ))
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ApiKeysResponse {
            data: rows.into_iter().map(api_key_dto).collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/me/api-keys",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateApiKeyRequest,
    responses(
        (status = 201, description = "Key created; the raw secret is returned once", body = ApiKeyCreatedResponse),
        (status = 400, description = "Invalid name, scope, or expiry"),
        (status = 401, description = "Authentication required"),
        (status = 409, description = "Too many active keys")
    )
)]
async fn create_api_key(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateApiKeyRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(field_error(
                "name",
                "invalid_value",
                "The key name must contain 1 to 80 characters.",
            ));
        }
        let requested = body
            .scopes
            .unwrap_or_else(|| vec!["chat:read".to_owned(), "chat:write".to_owned()]);
        let mut scopes: Vec<String> = Vec::new();
        for scope in requested {
            let scope = scope.trim().to_owned();
            if !ALLOWED_KEY_SCOPES.contains(&scope.as_str()) {
                return Err(field_error(
                    "scopes",
                    "invalid_scope",
                    "One of the requested scopes is not supported.",
                ));
            }
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        if scopes.is_empty() {
            return Err(field_error(
                "scopes",
                "invalid_value",
                "Choose at least one scope.",
            ));
        }
        if body
            .expires_in_days
            .is_some_and(|days| !(1..=365).contains(&days))
        {
            return Err(field_error(
                "expiresInDays",
                "invalid_value",
                "The expiry must be between 1 and 365 days.",
            ));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_api_keys \
             WHERE tenant_id = $1 AND user_id = $2 AND revoked_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if active >= MAX_ACTIVE_KEYS {
            return Err(ApiError::new(ErrorCode::Conflict));
        }

        let secret = format!("rai_pat_{}", URL_SAFE_NO_PAD.encode(random_bytes::<32>()));
        // First 12 characters only: enough for the UI to identify a key, useless as a credential.
        let key_prefix: String = secret.chars().take(12).collect();
        let key_hash = sha256(secret.as_bytes());
        let id = Uuid::now_v7();
        let expires_at = body
            .expires_in_days
            .map(|days| Utc::now() + Duration::days(days));
        let row = sqlx::query_as::<_, ApiKeyRow>(&format!(
            "INSERT INTO user_api_keys \
               (id, tenant_id, user_id, name, key_prefix, key_hash, scopes, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             RETURNING {API_KEY_COLUMNS}"
        ))
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(name)
        .bind(&key_prefix)
        .bind(&key_hash)
        .bind(&scopes)
        .bind(expires_at)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        audit(
            &mut tx,
            &principal,
            "account.api_key.created",
            "user_api_key",
            Some(id),
            json!({ "scopes": scopes, "expiresInDays": body.expires_in_days }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((
            StatusCode::CREATED,
            Json(ApiKeyCreatedResponse {
                key: api_key_dto(row),
                secret,
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/me/api-keys/{id}",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "API key UUID")),
    responses(
        (status = 204, description = "Key revoked"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Key not found for this caller")
    )
)]
async fn revoke_api_key(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let affected = sqlx::query(
            "UPDATE user_api_keys SET revoked_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND user_id = $3 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        audit(
            &mut tx,
            &principal,
            "account.api_key.revoked",
            "user_api_key",
            Some(id),
            json!({}),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_api_keys, create_api_key))
        .routes(routes!(revoke_api_key))
}
