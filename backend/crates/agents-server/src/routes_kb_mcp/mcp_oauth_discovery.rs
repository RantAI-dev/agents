//! Zero-config MCP OAuth 2.1 discovery: RFC 9728 protected-resource metadata, RFC 8414
//! authorization-server metadata, and RFC 7591 dynamic client registration.
//!
//! Everything here is best-effort. A server that publishes no metadata, or refuses dynamic
//! registration, is not an error: the caller falls back to "paste a token" instead of failing the
//! request. Every URL that comes back from a remote document is re-validated with
//! `valid_oauth_url` before it is used, so a malicious discovery document cannot redirect the
//! token exchange (or the browser) at a private address.

use std::time::Duration;

use axum::http::header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE};
use serde_json::{Value, json};

use super::mcp_connections::valid_oauth_url;
use super::mcp_grants::endpoint_origin;
use crate::AppState;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_DISCOVERY_BYTES: usize = 64 * 1024;
const MAX_DISCOVERED_SCOPES: usize = 32;

/// A resolved OAuth configuration for one MCP server.
#[derive(Debug, Clone)]
pub(crate) struct DiscoveredOauth {
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    /// Present only when dynamic client registration returned a confidential client.
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
}

fn http_client(state: &AppState, url: &str) -> Option<reqwest::Client> {
    // Loopback stubs in tests are plain HTTP and are deliberately not resolved/pinned.
    if state.allow_loopback_mcp_for_tests && url.starts_with("http://") {
        return reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(DISCOVERY_TIMEOUT)
            .build()
            .ok();
    }
    None
}

async fn client_for(state: &AppState, url: &str) -> Option<reqwest::Client> {
    if let Some(client) = http_client(state, url) {
        return Some(client);
    }
    let (client, _) =
        agents_egress::build_pinned_client(url, &agents_egress::EgressPolicy::default())
            .await
            .ok()?;
    Some(client)
}

/// Reads a JSON body with a hard size cap, so a discovery endpoint cannot stream forever.
async fn read_json(mut res: reqwest::Response) -> Option<Value> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if body.len().saturating_add(chunk.len()) > MAX_DISCOVERY_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

async fn get_json(state: &AppState, url: &str) -> Option<Value> {
    if !valid_oauth_url(url, state.allow_loopback_mcp_for_tests) {
        return None;
    }
    let client = client_for(state, url).await?;
    let res = client
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    read_json(res).await
}

async fn post_json(state: &AppState, url: &str, body: &Value) -> Option<Value> {
    if !valid_oauth_url(url, state.allow_loopback_mcp_for_tests) {
        return None;
    }
    let client = client_for(state, url).await?;
    let res = client
        .post(url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    read_json(res).await
}

/// Pulls `resource_metadata="..."` out of a `WWW-Authenticate: Bearer ...` challenge.
fn resource_metadata_from(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers.get(WWW_AUTHENTICATE)?.to_str().ok()?;
    value.split(',').find_map(|part| {
        let (name, rest) = part.trim().split_once('=')?;
        if !name.trim().eq_ignore_ascii_case("resource_metadata") {
            return None;
        }
        let raw = rest.trim().trim_matches('"').trim();
        (!raw.is_empty()).then(|| raw.to_owned())
    })
}

/// RFC 9728 fallback: ask the MCP endpoint itself for its metadata URL via the challenge header.
/// Some servers only challenge on `POST`, so both verbs are probed.
async fn probe_resource_metadata(state: &AppState, endpoint_url: &str) -> Option<String> {
    if !valid_oauth_url(endpoint_url, state.allow_loopback_mcp_for_tests) {
        return None;
    }
    let client = client_for(state, endpoint_url).await?;
    let res = client
        .get(endpoint_url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .ok()?;
    if let Some(metadata) = resource_metadata_from(res.headers()) {
        return Some(metadata);
    }
    let res = client
        .post(endpoint_url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .body(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }).to_string())
        .send()
        .await
        .ok()?;
    resource_metadata_from(res.headers())
}

/// Step A: the authorization server the protected resource points at (RFC 9728), defaulting to
/// the resource origin when the document is missing.
async fn authorization_server(state: &AppState, endpoint_url: &str) -> Option<String> {
    let origin = endpoint_origin(endpoint_url)?;
    let well_known = format!("{origin}/.well-known/oauth-protected-resource");
    if let Some(doc) = get_json(state, &well_known).await
        && let Some(server) = doc
            .get("authorization_servers")
            .and_then(Value::as_array)
            .and_then(|servers| servers.first())
            .and_then(Value::as_str)
            .map(str::to_owned)
    {
        return Some(server);
    }
    if let Some(metadata_url) = probe_resource_metadata(state, endpoint_url).await
        && let Some(doc) = get_json(state, &metadata_url).await
        && let Some(server) = doc
            .get("authorization_servers")
            .and_then(Value::as_array)
            .and_then(|servers| servers.first())
            .and_then(Value::as_str)
            .map(str::to_owned)
    {
        return Some(server);
    }
    Some(origin)
}

/// Step B: authorization-server metadata (RFC 8414, then OpenID Connect discovery).
async fn authorization_server_metadata(state: &AppState, auth_server: &str) -> Option<Value> {
    let base = auth_server.trim_end_matches('/');
    if let Some(doc) = get_json(
        state,
        &format!("{base}/.well-known/oauth-authorization-server"),
    )
    .await
    {
        return Some(doc);
    }
    get_json(state, &format!("{base}/.well-known/openid-configuration")).await
}

fn discovered_scopes(metadata: &Value) -> Vec<String> {
    metadata
        .get("scopes_supported")
        .and_then(Value::as_array)
        .map(|scopes| {
            scopes
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|scope| !scope.is_empty())
                .take(MAX_DISCOVERED_SCOPES)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A pre-registered client id can be supplied per catalog entry, for providers that do not allow
/// RFC 7591 registration. The variable name is derived, so no code change is needed per provider.
fn catalog_client_id(catalog_id: Option<&str>) -> Option<String> {
    let catalog_id = catalog_id?.trim();
    if catalog_id.is_empty() {
        return None;
    }
    let key: String = catalog_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    let value = std::env::var(format!("MCP_OAUTH_{key}_CLIENT_ID")).ok()?;
    let trimmed = value.trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Step C: RFC 7591 dynamic client registration.
async fn register_client(
    state: &AppState,
    registration_endpoint: &str,
    redirect_uri: &str,
) -> Option<(String, Option<String>)> {
    let body = json!({
        "client_name": "RantAI Agents",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let doc = post_json(state, registration_endpoint, &body).await?;
    let client_id = doc
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_owned();
    let client_secret = doc
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Some((client_id, client_secret))
}

/// Full discovery for one server. `None` means "this server has no usable OAuth metadata"; the
/// caller then offers the manual-token path rather than surfacing an error.
pub(crate) async fn discover_oauth_for_server(
    state: &AppState,
    endpoint_url: &str,
    catalog_id: Option<&str>,
    redirect_uri: &str,
    caller_client_id: Option<&str>,
) -> Option<DiscoveredOauth> {
    let auth_server = authorization_server(state, endpoint_url).await?;
    if !valid_oauth_url(&auth_server, state.allow_loopback_mcp_for_tests) {
        return None;
    }
    let metadata = authorization_server_metadata(state, &auth_server).await?;
    let authorize_url = metadata
        .get("authorization_endpoint")
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    let token_url = metadata
        .get("token_endpoint")
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    if !valid_oauth_url(&authorize_url, state.allow_loopback_mcp_for_tests)
        || !valid_oauth_url(&token_url, state.allow_loopback_mcp_for_tests)
    {
        return None;
    }
    let scopes = discovered_scopes(&metadata);

    let caller = caller_client_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (client_id, client_secret) = if let Some(client_id) = caller {
        (client_id.to_owned(), None)
    } else if let Some(client_id) = catalog_client_id(catalog_id) {
        (client_id, None)
    } else {
        let registration_endpoint = metadata
            .get("registration_endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| valid_oauth_url(value, state.allow_loopback_mcp_for_tests))?;
        register_client(state, registration_endpoint, redirect_uri).await?
    };

    Some(DiscoveredOauth {
        authorize_url,
        token_url,
        client_id,
        client_secret,
        scopes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn challenge_metadata_is_extracted_from_bearer_header() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            WWW_AUTHENTICATE,
            HeaderValue::from_static(
                "Bearer realm=\"mcp\", resource_metadata=\"https://x.example/prm\"",
            ),
        );
        assert_eq!(
            resource_metadata_from(&headers),
            Some("https://x.example/prm".to_owned())
        );
    }

    #[test]
    fn challenge_without_metadata_is_ignored() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        assert_eq!(resource_metadata_from(&headers), None);
    }

    #[test]
    fn scopes_are_trimmed_and_bounded() {
        let metadata = json!({ "scopes_supported": [" read ", "", "write"] });
        assert_eq!(discovered_scopes(&metadata), vec!["read", "write"]);
    }
}
