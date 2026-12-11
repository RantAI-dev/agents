//! Identity, dual-transport session families (`__Host-` cookie + rotating `rsa_`/`rsr_` bearer),
//! OIDC ID-token verification, mobile PKCE, and Origin CSRF enforcement.

pub mod csrf;
pub mod oidc;
pub mod password;
pub mod sessions;
pub mod tokens;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthTransport {
    Cookie,
    Bearer,
    /// A claimed background job: identity comes from the job row, never from a session.
    Background,
}

impl AuthTransport {
    /// The value stored in `user_sessions.transport` and `session_lookup.transport`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cookie => "cookie",
            Self::Bearer => "bearer",
            Self::Background => "background",
        }
    }
}

/// Every failure mode of the auth crate. Messages are intentionally generic: internal causes
/// stay in logs and never reach an API response.
#[derive(Debug, Error)]
pub enum AuthError {
    #[error("invalid or expired token")]
    InvalidToken,
    #[error("session family has been revoked")]
    SessionRevoked,
    #[error("origin is not allowed for cookie authentication")]
    InvalidOrigin,
    #[error("invalid or consumed authorization code")]
    InvalidCode,
    #[error("unsupported signing algorithm")]
    InvalidAlgorithm,
    #[error("no acceptable signing key")]
    InvalidKey,
    #[error("invalid token claims")]
    InvalidClaims,
    #[error("invalid nonce")]
    InvalidNonce,
    #[error("password hashing service unavailable")]
    HasherUnavailable,
    #[error("database error")]
    Db(#[from] agents_db::DbError),
    #[error("database error")]
    Sql(#[from] sqlx::Error),
}
