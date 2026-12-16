//! Generic `Idempotency-Key` storage shared by handlers that must replay a first response.
//!
//! The key is scoped by tenant, actor, action and resource. An advisory transaction lock makes a
//! concurrent retry wait for the first request and then replay its committed row.

use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

const MAX_KEY_LENGTH: usize = 255;

pub(crate) struct Scope {
    pub actor: String,
    pub action: &'static str,
    pub resource: String,
    pub key: String,
    pub request_sha256: Vec<u8>,
}

pub(crate) struct Replay {
    pub status: u16,
    pub body: Value,
}

/// Reads an optional `Idempotency-Key`; blank is missing and overlong is invalid.
pub(crate) fn optional_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_KEY_LENGTH {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    Ok(Some(trimmed.to_owned()))
}

/// SHA-256 of the canonical JSON payload.
pub(crate) fn request_hash(payload: &Value) -> Result<Vec<u8>, ApiError> {
    let bytes = serde_json::to_vec(payload).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hasher.finalize().to_vec())
}

/// Locks the key, then returns the stored response on replay or `Err(idempotency_conflict)` when
/// the same key was used for a different payload. `Ok(None)` means this request is the first.
pub(crate) async fn begin(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    scope: &Scope,
) -> Result<Option<Replay>, ApiError> {
    let lock_key = format!(
        "idempotency:{}:{}:{}:{}:{}",
        tenant_id, scope.actor, scope.action, scope.resource, scope.key
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(&lock_key)
        .execute(&mut *conn)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let row: Option<(Vec<u8>, i32, Value)> = sqlx::query_as(
        "SELECT request_sha256, response_status, response_body \
         FROM idempotency_records \
         WHERE tenant_id = $1 AND actor = $2 AND action = $3 AND resource = $4 \
           AND idempotency_key = $5",
    )
    .bind(tenant_id)
    .bind(&scope.actor)
    .bind(scope.action)
    .bind(&scope.resource)
    .bind(&scope.key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some((hash, status, body)) = row else {
        return Ok(None);
    };
    if hash != scope.request_sha256 {
        return Err(ApiError::new(ErrorCode::IdempotencyConflict));
    }
    let status = u16::try_from(status).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(Some(Replay { status, body }))
}

/// Stores the first response in the caller's transaction, beside the write it describes.
pub(crate) async fn store(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    scope: &Scope,
    status: u16,
    body: &Value,
) -> Result<(), ApiError> {
    let status = i32::from(status);
    sqlx::query(
        "INSERT INTO idempotency_records \
           (tenant_id, actor, action, resource, idempotency_key, request_sha256, \
            response_status, response_body) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(tenant_id)
    .bind(&scope.actor)
    .bind(scope.action)
    .bind(&scope.resource)
    .bind(&scope.key)
    .bind(&scope.request_sha256)
    .bind(status)
    .bind(body)
    .execute(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(())
}

pub(crate) fn replay_response(replay: Replay) -> Response {
    let Ok(status) = StatusCode::from_u16(replay.status) else {
        return ApiError::new(ErrorCode::Internal)
            .into_response(&crate::http::request_id::current());
    };
    (status, Json(replay.body)).into_response()
}
