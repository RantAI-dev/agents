//! Single error-to-HTTP-response builder matching `docs/conventions.md`.

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;

use crate::error_codes::ErrorCode;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldError {
    /// A JSON Pointer into the body (`/modelConfig/temperature`), or a query/path parameter name.
    pub field: String,
    /// Stable lower_snake_case validation code.
    pub code: &'static str,
    pub message: String,
}

impl FieldError {
    #[must_use]
    pub fn new(field: impl Into<String>, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub code: ErrorCode,
    message: Option<String>,
    errors: Vec<FieldError>,
    retry_after_seconds: Option<u64>,
    details: Option<serde_json::Value>,
}

#[derive(Serialize, ToSchema)]
pub struct ApiErrorEnvelope {
    pub error: ApiErrorBody,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
    /// Facts a client needs for this code (for `conflict` on a Prism save: `prismId` and
    /// `latestVersion`). Absent unless the handler that raised the error set them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl ApiError {
    #[must_use]
    pub const fn new(code: ErrorCode) -> Self {
        Self {
            code,
            message: None,
            errors: Vec::new(),
            retry_after_seconds: None,
            details: None,
        }
    }

    /// Caller-safe facts for this code, carried as the envelope's `details` object.
    #[must_use]
    pub fn details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    /// A more specific caller-safe sentence than the registry default. Never pass `err.to_string()`.
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    #[must_use]
    pub fn invalid(errors: Vec<FieldError>) -> Self {
        Self {
            errors,
            ..Self::new(ErrorCode::InvalidRequest)
        }
    }

    #[must_use]
    pub const fn retry_after(mut self, seconds: u64) -> Self {
        self.retry_after_seconds = Some(seconds);
        self
    }

    #[must_use]
    pub fn into_response(self, request_id: &str) -> Response {
        let status =
            StatusCode::from_u16(self.code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        // 5xx responses never expose caller-supplied text; internal details go to logs only.
        let message = match &self.message {
            Some(text) if !status.is_server_error() => text.as_str(),
            _ => self.code.message(),
        };
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(request_id) {
            headers.insert("x-request-id", value);
        }
        if status == StatusCode::UNAUTHORIZED {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if let Some(seconds) = self.retry_after_seconds {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        let body = ApiErrorEnvelope {
            error: ApiErrorBody {
                code: self.code.as_str().to_owned(),
                message: message.to_owned(),
                request_id: request_id.to_owned(),
                errors: self.errors,
                details: if status.is_server_error() {
                    None
                } else {
                    self.details
                },
            },
        };
        (status, headers, Json(body)).into_response()
    }
}

/// Returns the caller's `X-Request-Id` when safe to echo, or `None` to mint a fresh one.
#[must_use]
pub fn sent_request_id(headers: &HeaderMap) -> Option<&str> {
    let sent = headers.get("x-request-id")?.to_str().ok()?;
    let safe = (1..=128).contains(&sent.len())
        && sent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    safe.then_some(sent)
}
