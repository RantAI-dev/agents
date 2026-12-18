//! Opaque cursors bound to one list scope and filter set (spec §7).

use agents_kernel::{ApiError, ErrorCode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

const CURSOR_VERSION: u8 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct CursorPayload {
    v: u8,
    s: String,
    f: String,
    k: String,
}

#[derive(Debug, Clone, Default)]
pub struct AssetFilter {
    pub q: Option<String>,
    pub role: Option<String>,
}

impl AssetFilter {
    #[must_use]
    pub fn normalized(q: Option<&str>, role: Option<&str>) -> Self {
        let clean = |value: Option<&str>| {
            value
                .map(|raw| raw.trim().to_lowercase())
                .filter(|value| !value.is_empty())
        };
        Self {
            q: clean(q),
            role: clean(role),
        }
    }

    #[must_use]
    pub fn fingerprint(&self) -> String {
        format!(
            "q={};role={}",
            self.q.as_deref().unwrap_or(""),
            self.role.as_deref().unwrap_or("")
        )
    }
}

pub fn encode(scope: &str, filter: &str, key: &str) -> Result<String, ApiError> {
    let payload = CursorPayload {
        v: CURSOR_VERSION,
        s: scope.to_owned(),
        f: filter.to_owned(),
        k: key.to_owned(),
    };
    let bytes = serde_json::to_vec(&payload).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn decode(scope: &str, filter: &str, cursor: &str) -> Result<String, ApiError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    let payload: CursorPayload =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    if payload.v != CURSOR_VERSION || payload.s != scope || payload.f != filter {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    Ok(payload.k)
}
