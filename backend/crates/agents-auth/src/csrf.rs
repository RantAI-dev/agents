//! Origin-based CSRF protection for the cookie transport only.
//!
//! A `Authorization: Bearer` header always wins: cookies are ignored entirely and the request is
//! not subject to Origin checks. Tokens in query strings are never accepted on either transport.

use axum::http::{HeaderMap, Method, header};

use crate::{AuthError, AuthTransport};

pub const COOKIE_NAME: &str = "__Host-rantai_session";
/// Fallback cookie name ONLY when `RANTAI_DEV_INSECURE_COOKIE=true` on plain-HTTP LAN dev servers.
pub const DEV_COOKIE_NAME: &str = "rantai_session";

/// Exact-match allowlist of browser origins permitted to use cookie-authenticated mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfPolicy {
    allowed_origins: Vec<String>,
}

impl CsrfPolicy {
    #[must_use]
    pub fn new(allowed_origins: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            allowed_origins: allowed_origins.into_iter().map(Into::into).collect(),
        }
    }

    #[must_use]
    pub fn is_allowed(&self, origin: &str) -> bool {
        self.allowed_origins
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(origin.trim_end_matches('/')))
    }
}

/// Returns the raw bearer token only when the Authorization header uses the Bearer scheme.
#[must_use]
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("Bearer") && !token.trim().is_empty() {
        Some(token.trim())
    } else {
        None
    }
}

/// Extracts the session cookie from a `Cookie` header (`__Host-rantai_session` strictly).
#[must_use]
pub fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    cookie_token_with_dev_fallback(headers, false)
}

/// Extracts the session cookie, optionally accepting [`DEV_COOKIE_NAME`] ONLY in explicit plain-HTTP dev mode.
#[must_use]
pub fn cookie_token_with_dev_fallback(headers: &HeaderMap, allow_dev: bool) -> Option<&str> {
    let value = headers.get(header::COOKIE)?.to_str().ok()?;
    let primary = value.split(';').find_map(|pair| {
        let (name, token) = pair.trim().split_once('=')?;
        if name == COOKIE_NAME && !token.is_empty() {
            Some(token)
        } else {
            None
        }
    });
    if primary.is_some() || !allow_dev {
        return primary;
    }
    value.split(';').find_map(|pair| {
        let (name, token) = pair.trim().split_once('=')?;
        if name == DEV_COOKIE_NAME && !token.is_empty() {
            Some(token)
        } else {
            None
        }
    })
}

#[must_use]
pub fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// Resolves the effective transport. Bearer headers short-circuit all cookie and Origin logic.
///
/// # Errors
/// Returns [`AuthError::InvalidOrigin`] when a cookie-authenticated mutation lacks an allowed Origin.
pub fn resolve_transport(
    headers: &HeaderMap,
    method: &Method,
    policy: &CsrfPolicy,
) -> Result<Option<AuthTransport>, AuthError> {
    resolve_transport_with_dev_cookie(headers, method, policy, false)
}

/// Resolves the effective transport, optionally allowing [`DEV_COOKIE_NAME`] in explicit plain-HTTP dev mode.
///
/// # Errors
/// Returns [`AuthError::InvalidOrigin`] when a cookie-authenticated mutation lacks an allowed Origin.
pub fn resolve_transport_with_dev_cookie(
    headers: &HeaderMap,
    method: &Method,
    policy: &CsrfPolicy,
    allow_dev_cookie: bool,
) -> Result<Option<AuthTransport>, AuthError> {
    if bearer_token(headers).is_some() {
        return Ok(Some(AuthTransport::Bearer));
    }
    if cookie_token_with_dev_fallback(headers, allow_dev_cookie).is_none() {
        return Ok(None);
    }
    if is_mutating(method) {
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .ok_or(AuthError::InvalidOrigin)?;
        if !policy.is_allowed(origin) {
            return Err(AuthError::InvalidOrigin);
        }
    }
    Ok(Some(AuthTransport::Cookie))
}

/// Rejects `access_token` / `token` query parameters before authentication is attempted.
///
/// # Errors
/// Returns [`AuthError::InvalidToken`] if either parameter is present, even when empty.
pub fn reject_query_tokens(query: Option<&str>) -> Result<(), AuthError> {
    if let Some(query) = query {
        let forbidden = query.split('&').any(|pair| {
            let key = pair.split_once('=').map_or(pair, |(key, _)| key);
            key.eq_ignore_ascii_case("access_token") || key.eq_ignore_ascii_case("token")
        });
        if forbidden {
            return Err(AuthError::InvalidToken);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> CsrfPolicy {
        CsrfPolicy::new(["https://app.rantai.ai"])
    }

    #[test]
    fn bearer_header_wins_over_cookies_and_origin() -> Result<(), Box<dyn std::error::Error>> {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer rsa_abc".parse()?);
        headers.insert(header::COOKIE, format!("{COOKIE_NAME}=rsc_abc").parse()?);
        assert_eq!(bearer_token(&headers), Some("rsa_abc"));
        assert!(matches!(
            resolve_transport(&headers, &Method::POST, &policy()),
            Ok(Some(AuthTransport::Bearer))
        ));
        Ok(())
    }

    #[test]
    fn cookie_mutations_require_an_allowed_origin() -> Result<(), Box<dyn std::error::Error>> {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, format!("{COOKIE_NAME}=rsc_abc").parse()?);
        assert!(matches!(
            resolve_transport(&headers, &Method::GET, &policy()),
            Ok(Some(AuthTransport::Cookie))
        ));
        assert!(matches!(
            resolve_transport(&headers, &Method::POST, &policy()),
            Err(AuthError::InvalidOrigin)
        ));
        headers.insert(header::ORIGIN, "https://evil.example".parse()?);
        assert!(matches!(
            resolve_transport(&headers, &Method::DELETE, &policy()),
            Err(AuthError::InvalidOrigin)
        ));
        headers.insert(header::ORIGIN, "https://app.rantai.ai".parse()?);
        assert!(matches!(
            resolve_transport(&headers, &Method::PATCH, &policy()),
            Ok(Some(AuthTransport::Cookie))
        ));
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(is_mutating(&method));
        }
        assert!(!is_mutating(&Method::GET));
        Ok(())
    }

    #[test]
    fn query_tokens_are_always_rejected() {
        assert!(reject_query_tokens(Some("?from=web")).is_ok());
        assert!(reject_query_tokens(Some("access_token=rsa_stolen")).is_err());
        assert!(reject_query_tokens(Some("foo=1&token=")).is_err());
        assert!(reject_query_tokens(None).is_ok());
    }
}
