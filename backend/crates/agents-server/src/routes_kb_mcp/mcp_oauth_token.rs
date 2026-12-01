//! OAuth token-endpoint transport shared by the code exchange and every refresh.
//!
//! One helper, because the two call sites must agree on three things a hand-rolled pair always
//! gets wrong: the RFC 8707 `resource` parameter is sent on BOTH, confidential clients
//! authenticate the same way on BOTH, and the response body is read under a hard 64 KiB cap
//! instead of an unbounded `.bytes()`.

use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderValue, Uri};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use crate::AppState;
use agents_kernel::{ApiError, ErrorCode};

/// Hard cap on one token-endpoint response. A token response is a few hundred bytes; anything
/// larger is either broken or hostile, and must not be buffered.
pub(super) const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;

/// How the client authenticates to the token endpoint (RFC 6749 §2.3).
#[derive(Debug, Clone, Copy)]
pub(super) enum ClientAuth<'a> {
    None,
    /// `Authorization: Basic base64(client_id:client_secret)`.
    Basic {
        client_id: &'a str,
        client_secret: &'a str,
    },
    /// `client_secret` in the form body.
    Post {
        client_id: &'a str,
        client_secret: &'a str,
    },
}

impl ClientAuth<'_> {
    /// Builds the auth method implied by a stored `oauth_token_auth_method` value.
    #[must_use]
    pub(super) fn from_stored<'a>(
        method: &str,
        client_id: Option<&'a str>,
        client_secret: Option<&'a str>,
    ) -> ClientAuth<'a> {
        let (Some(client_id), Some(client_secret)) = (client_id, client_secret) else {
            return ClientAuth::None;
        };
        match method {
            "client_secret_basic" => ClientAuth::Basic {
                client_id,
                client_secret,
            },
            "client_secret_post" => ClientAuth::Post {
                client_id,
                client_secret,
            },
            _ => ClientAuth::None,
        }
    }
}

/// One token-endpoint request.
pub(super) struct TokenRequest<'a> {
    pub url: &'a str,
    pub form: Vec<(&'a str, String)>,
    /// RFC 8707 resource indicator. Required by MCP 2025-06-18 on the exchange and the refresh.
    pub resource: Option<&'a str>,
    pub client_auth: ClientAuth<'a>,
}

/// Validates an OAuth endpoint URL: HTTPS, no credentials in the authority, no private host.
#[must_use]
pub(super) fn valid_oauth_url(value: &str, allow_loopback: bool) -> bool {
    value.parse::<Uri>().is_ok_and(|uri| {
        let scheme_ok = matches!(uri.scheme_str(), Some("https"))
            || (allow_loopback && matches!(uri.scheme_str(), Some("http")));
        scheme_ok
            && uri.authority().is_some_and(|authority| {
                if authority.as_str().contains('@') {
                    return false;
                }
                let host = authority.host().trim_matches(['[', ']']);
                if host.is_empty() {
                    return false;
                }
                if allow_loopback && matches!(host, "127.0.0.1" | "localhost" | "::1") {
                    return true;
                }
                let lower = host.to_ascii_lowercase();
                if lower.ends_with(".local") || lower.ends_with(".internal") {
                    return false;
                }
                match host.parse::<std::net::IpAddr>() {
                    Ok(ip) => agents_egress::net::is_public(ip),
                    Err(_) => true,
                }
            })
    })
}

/// Posts one form-encoded request to a token endpoint and returns the parsed JSON body.
pub(super) async fn post_token_form(
    state: &AppState,
    request: TokenRequest<'_>,
) -> Result<Value, ApiError> {
    if !valid_oauth_url(request.url, state.allow_loopback_mcp_for_tests) {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    let client = if request.url.starts_with("http://") {
        // Only reachable with the explicit loopback-test opt-in, validated above.
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|_| ApiError::new(ErrorCode::Internal))?
    } else {
        let (client, _) = agents_egress::build_pinned_client(
            request.url,
            &agents_egress::EgressPolicy::default(),
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
        client
    };
    let mut form: Vec<(&str, String)> = request.form;
    if let Some(resource) = request.resource
        && !resource.trim().is_empty()
    {
        form.push(("resource", resource.trim().to_owned()));
    }
    let mut builder = client
        .post(request.url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded");
    match request.client_auth {
        ClientAuth::None => {}
        ClientAuth::Basic {
            client_id,
            client_secret,
        } => {
            // RFC 6749 §2.3.1: with HTTP Basic the client must not also send `client_id` in the
            // body, so a server cannot disagree with itself about which credential was used.
            form.retain(|(key, _)| *key != "client_id");
            let encoded = STANDARD.encode(format!("{client_id}:{client_secret}"));
            let header = HeaderValue::from_str(&format!("Basic {encoded}"))
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            builder = builder.header(AUTHORIZATION, header);
        }
        ClientAuth::Post {
            client_id,
            client_secret,
        } => {
            form.push(("client_id", client_id.to_owned()));
            form.push(("client_secret", client_secret.to_owned()));
        }
    }
    let res = builder.form(&form).send().await.map_err(|err| {
        if err.is_timeout() {
            ApiError::new(ErrorCode::Timeout)
        } else {
            ApiError::new(ErrorCode::UpstreamFailed)
        }
    })?;
    if !res.status().is_success() {
        return Err(ApiError::new(ErrorCode::UpstreamFailed));
    }
    let bytes = read_capped_token_body(res).await?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))
}

async fn read_capped_token_body(mut res: reqwest::Response) -> Result<Vec<u8>, ApiError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_TOKEN_RESPONSE_BYTES {
            return Err(ApiError::new(ErrorCode::UpstreamFailed));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_urls_require_https_unless_loopback_is_allowed() {
        assert!(valid_oauth_url("https://issuer.example/token", false));
        assert!(!valid_oauth_url("http://issuer.example/token", false));
        assert!(valid_oauth_url("http://127.0.0.1:9/token", true));
        assert!(!valid_oauth_url("https://issuer.local/token", false));
    }

    #[test]
    fn stored_auth_method_maps_to_the_matching_client_auth() {
        assert!(matches!(
            ClientAuth::from_stored("client_secret_basic", Some("id"), Some("s")),
            ClientAuth::Basic { .. }
        ));
        assert!(matches!(
            ClientAuth::from_stored("client_secret_post", Some("id"), Some("s")),
            ClientAuth::Post { .. }
        ));
        assert!(matches!(
            ClientAuth::from_stored("none", Some("id"), Some("s")),
            ClientAuth::None
        ));
        assert!(matches!(
            ClientAuth::from_stored("client_secret_basic", Some("id"), None),
            ClientAuth::None
        ));
    }
}
