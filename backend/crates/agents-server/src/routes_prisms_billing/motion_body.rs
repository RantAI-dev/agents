//! Typed bounded JSON parsing for Motion request bodies (400 invalid_request / 413 payload_too_large).

use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use serde::de::DeserializeOwned;

/// Motion request envelope limit. The scene itself is bounded separately at 512 KiB.
pub(crate) const MOTION_JSON_BODY_LIMIT: usize = 1024 * 1024;

pub(crate) fn parse_json<T: DeserializeOwned>(
    payload: Result<Json<T>, JsonRejection>,
) -> Result<T, ApiError> {
    match payload {
        Ok(Json(value)) => Ok(value),
        Err(err) if err.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            Err(ApiError::new(ErrorCode::PayloadTooLarge))
        }
        Err(_) => Err(ApiError::new(ErrorCode::InvalidRequest)),
    }
}
