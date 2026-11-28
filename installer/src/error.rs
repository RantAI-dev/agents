//! Single error type for the installer CLI. Messages are operator-facing and never carry
//! raw upstream responses, SQL, or secret material.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum InstallerError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("preflight failed: {0}")]
    Preflight(String),

    #[error("bundle verification failed: {0}")]
    Bundle(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}
