//! Zero-config MCP OAuth 2.1 discovery: RFC 9728 protected-resource metadata, RFC 8414
//! authorization-server metadata, and RFC 7591 dynamic client registration.
//!
//! Everything here is best-effort, but *failures are typed*: a server that publishes no metadata,
//! or refuses dynamic registration, answers `Manual { reason }` so the UI can explain why a manual
//! token is needed instead of showing a generic error. Every URL that comes back from a remote
//! document is re-validated with `valid_oauth_url` before it is used, so a malicious discovery
//! document cannot redirect the token exchange (or the browser) at a private address.
//!
//! Three details make the difference between "works with real vendors" and "works with the spec's
//! examples":
//! - the protected-resource document is looked up PATH-SCOPED first
//!   (`<origin>/.well-known/oauth-protected-resource<path>`), because MCP servers live on a path;
//! - the returned `resource` is checked against the canonical endpoint, so a document for another
//!   resource cannot be used to obtain a token for this one;
//! - the authorization-server document is looked up at
//!   `<origin>/.well-known/oauth-authorization-server<issuer_path>` and its `issuer` must match.

use std::time::Duration;

use axum::http::header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE};
use serde_json::{Value, json};
use url::Url;

use super::mcp_catalog::catalog_entry;
use super::mcp_oauth_token::valid_oauth_url;
use super::mcp_policy::endpoint_origin;
use crate::AppState;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_DISCOVERY_BYTES: usize = 64 * 1024;
/// A resource-specific scope set is small; anything larger is an AS-wide catalogue and is omitted
/// rather than requested wholesale.
const MAX_RESOURCE_SCOPES: usize = 8;

/// A resolved OAuth configuration for one MCP server.
#[derive(Debug, Clone)]
pub(crate) struct DiscoveredOauth {
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    /// Present only when dynamic client registration (or the environment) supplied a secret.
    pub client_secret: Option<String>,
    /// `none`, `client_secret_basic`, or `client_secret_post`.
    pub token_auth_method: String,
    pub scopes: Vec<String>,
    /// RFC 8707 resource indicator sent on `/authorize`, the code exchange, and every refresh.
    pub resource: Option<String>,
    /// RFC 8414 issuer of the authorization server that answered.
    pub issuer: Option<String>,
}

/// Why a server cannot use one-click OAuth. The string is a stable `reasonCode` for the client.
#[derive(Debug, Clone)]
pub(crate) enum OauthDiscovery {
    Ready(DiscoveredOauth),
    Manual { reason: &'static str },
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

/// Extracts `resource_metadata` from a `WWW-Authenticate` challenge, in ANY parameter position.
///
/// The RFC 6750 grammar puts the auth-scheme first, but the parameter can be first, middle, or
/// last, quoted or unquoted, and a server may send several challenge headers. A naive
/// `split(',')` parser breaks on both `Bearer realm="a,b", resource_metadata="…"` and on a
/// parameter that is not second.
pub(crate) fn resource_metadata_from(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(extract_resource_metadata)
}

fn extract_resource_metadata(value: &str) -> Option<String> {
    const KEY: &str = "resource_metadata";
    let lower = value.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(found) = lower.get(from..).and_then(|rest| rest.find(KEY)) {
        let key_start = from.saturating_add(found);
        let after_key = key_start.saturating_add(KEY.len());
        // Only accept a real parameter name: not `xresource_metadata`, not `resource_metadata_x`.
        let preceded_ok = key_start == 0
            || value
                .get(..key_start)
                .and_then(|prefix| prefix.chars().next_back())
                .is_some_and(|ch| ch.is_whitespace() || ch == ',' || ch == ';');
        let rest = value.get(after_key..).unwrap_or_default().trim_start();
        if preceded_ok && let Some(after_eq) = rest.strip_prefix('=') {
            let candidate = after_eq.trim_start();
            if let Some(stripped) = candidate.strip_prefix('"')
                && let Some(end) = stripped.find('"')
                && let Some(found) = stripped.get(..end)
                && !found.trim().is_empty()
            {
                return Some(found.trim().to_owned());
            }
            let end = candidate.find([',', ' ', ';']).unwrap_or(candidate.len());
            if let Some(token) = candidate.get(..end)
                && !token.trim().is_empty()
            {
                return Some(token.trim().to_owned());
            }
        }
        from = after_key;
    }
    None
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

/// The path component of an absolute URL, without a trailing slash (`""` for the root).
fn url_path(value: &str) -> String {
    Url::parse(value.trim())
        .ok()
        .map(|parsed| parsed.path().trim_end_matches('/').to_owned())
        .unwrap_or_default()
}

/// Lowercased `scheme://host[:port]` of an absolute URL.
fn url_origin(value: &str) -> Option<String> {
    let parsed = Url::parse(value.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Some(format!(
        "{}://{host}{port}",
        parsed.scheme().to_ascii_lowercase()
    ))
}

/// RFC 9728 document URLs for one MCP endpoint, most specific first.
fn protected_resource_urls(endpoint_url: &str) -> Vec<String> {
    let Some(origin) = endpoint_origin(endpoint_url) else {
        return Vec::new();
    };
    let path = url_path(endpoint_url);
    let mut urls = Vec::with_capacity(2);
    if !path.is_empty() {
        urls.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    urls.push(format!("{origin}/.well-known/oauth-protected-resource"));
    urls
}

/// True when a protected-resource document describes THIS endpoint.
///
/// A document without a `resource` field is accepted (older servers omit it); a document that
/// names a different origin or a different path is rejected, because it would authorize a token
/// for another resource.
fn resource_matches(resource: &Value, endpoint_url: &str) -> bool {
    let Some(declared) = resource.as_str() else {
        return true;
    };
    if declared.trim().is_empty() {
        return true;
    }
    let Some(declared_origin) = url_origin(declared) else {
        return false;
    };
    let Some(endpoint_origin_value) = url_origin(endpoint_url) else {
        return false;
    };
    if declared_origin != endpoint_origin_value {
        return false;
    }
    let declared_path = url_path(declared);
    let endpoint_path = url_path(endpoint_url);
    declared_path == endpoint_path
}

/// Step A: the protected-resource document (path-scoped, then root), its `resource`, its scopes and
/// the authorization server it names.
struct ProtectedResource {
    authorization_server: String,
    resource: String,
    scopes: Vec<String>,
}

async fn protected_resource(state: &AppState, endpoint_url: &str) -> Option<ProtectedResource> {
    let mut documents: Vec<Value> = Vec::new();
    for url in protected_resource_urls(endpoint_url) {
        if let Some(doc) = get_json(state, &url).await {
            documents.push(doc);
        }
    }
    if let Some(metadata_url) = probe_resource_metadata(state, endpoint_url).await
        && let Some(doc) = get_json(state, &metadata_url).await
    {
        documents.push(doc);
    }
    for doc in documents {
        // A document that names a different resource must never be used, but a document that
        // omits `resource` is accepted for servers that predate the field.
        if let Some(resource) = doc.get("resource")
            && !resource_matches(resource, endpoint_url)
        {
            continue;
        }
        let Some(authorization_server) = doc
            .get("authorization_servers")
            .and_then(Value::as_array)
            .and_then(|servers| servers.first())
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        return Some(ProtectedResource {
            authorization_server: authorization_server.to_owned(),
            resource: doc
                .get("resource")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| endpoint_url.to_owned()),
            scopes: string_array(doc.get("scopes_supported")),
        });
    }
    // No usable document: fall back to the resource origin as the authorization server and the
    // endpoint itself as the resource indicator.
    let origin = endpoint_origin(endpoint_url)?;
    Some(ProtectedResource {
        authorization_server: origin,
        resource: endpoint_url.trim().to_owned(),
        scopes: Vec::new(),
    })
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Step B: authorization-server metadata (RFC 8414 with an issuer path, then OIDC discovery).
///
/// The returned document's `issuer` MUST match the issuer we asked about, otherwise a document for
/// another tenant of a shared host could supply the endpoints.
async fn authorization_server_metadata(
    state: &AppState,
    auth_server: &str,
) -> Option<(Value, String)> {
    let issuer = auth_server.trim().trim_end_matches('/').to_owned();
    let origin = url_origin(&issuer)?;
    let path = url_path(&issuer);
    let mut candidates: Vec<String> = Vec::with_capacity(3);
    if !path.is_empty() {
        candidates.push(format!(
            "{origin}/.well-known/oauth-authorization-server{path}"
        ));
    }
    candidates.push(format!("{origin}/.well-known/oauth-authorization-server"));
    candidates.push(format!("{issuer}/.well-known/openid-configuration"));
    for url in candidates {
        let Some(doc) = get_json(state, &url).await else {
            continue;
        };
        // RFC 8414 requires `issuer`, and a document that names a DIFFERENT issuer must never be
        // used. A document that omits it is accepted for servers that predate the field.
        if let Some(declared) = doc.get("issuer").and_then(Value::as_str)
            && declared.trim().trim_end_matches('/') != issuer
        {
            continue;
        }
        return Some((doc, issuer));
    }
    None
}

/// Resource-specific scopes: the protected resource's own list when it is small, else the AS list
/// when THAT is small, else nothing at all rather than requesting an AS-wide catalogue.
fn minimal_scopes(resource_scopes: &[String], metadata: &Value) -> Vec<String> {
    if !resource_scopes.is_empty() && resource_scopes.len() <= MAX_RESOURCE_SCOPES {
        return resource_scopes.to_vec();
    }
    let as_scopes = string_array(metadata.get("scopes_supported"));
    if !as_scopes.is_empty() && as_scopes.len() <= MAX_RESOURCE_SCOPES {
        return as_scopes;
    }
    Vec::new()
}

/// A pre-registered client id can be supplied per catalog entry, for providers that do not allow
/// RFC 7591 registration. The variable name is derived, so no code change is needed per provider.
pub(crate) fn catalog_client_id(catalog_id: Option<&str>) -> Option<String> {
    catalog_env(catalog_id, "CLIENT_ID")
}

fn catalog_client_secret(catalog_id: Option<&str>) -> Option<String> {
    catalog_env(catalog_id, "CLIENT_SECRET")
}

fn catalog_env(catalog_id: Option<&str>, suffix: &str) -> Option<String> {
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
    let value = std::env::var(format!("MCP_OAUTH_{key}_{suffix}")).ok()?;
    let trimmed = value.trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// The client-auth method to use when a secret exists and the AS metadata says what it accepts.
fn preferred_auth_method(metadata: &Value) -> &'static str {
    let supported = string_array(metadata.get("token_endpoint_auth_methods_supported"));
    if supported
        .iter()
        .any(|method| method == "client_secret_basic")
    {
        "client_secret_basic"
    } else if supported
        .iter()
        .any(|method| method == "client_secret_post")
    {
        "client_secret_post"
    } else {
        "none"
    }
}

/// Step C: RFC 7591 dynamic client registration.
async fn register_client(
    state: &AppState,
    registration_endpoint: &str,
    redirect_uri: &str,
    requested_method: &str,
) -> Option<(String, Option<String>, String)> {
    let body = json!({
        "client_name": "RantAI Agents",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": requested_method,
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
    // The registration response wins over what we asked for: the server decides.
    let issued_method = doc
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| {
            matches!(
                *value,
                "none" | "client_secret_basic" | "client_secret_post"
            )
        })
        .map(str::to_owned);
    let method = match (client_secret.is_some(), issued_method) {
        (true, Some(method)) if method != "none" => method,
        (true, _) if requested_method != "none" => requested_method.to_owned(),
        (true, _) => "client_secret_post".to_owned(),
        (false, _) => "none".to_owned(),
    };
    Some((client_id, client_secret, method))
}

/// Full discovery for one server.
///
/// `OauthDiscovery::Manual { reason }` is a typed "no one-click sign-in here" answer, not an error:
/// the caller offers a pasted token and forwards the reason to the UI.
pub(crate) async fn discover_oauth_for_server(
    state: &AppState,
    endpoint_url: &str,
    catalog_id: Option<&str>,
    redirect_uri: &str,
    caller_client_id: Option<&str>,
) -> OauthDiscovery {
    let Some(resource) = protected_resource(state, endpoint_url).await else {
        return OauthDiscovery::Manual {
            reason: "discovery_unavailable",
        };
    };
    if !valid_oauth_url(
        &resource.authorization_server,
        state.allow_loopback_mcp_for_tests,
    ) {
        return OauthDiscovery::Manual {
            reason: "discovery_unavailable",
        };
    }
    let Some((metadata, issuer)) =
        authorization_server_metadata(state, &resource.authorization_server).await
    else {
        return OauthDiscovery::Manual {
            reason: "discovery_unavailable",
        };
    };
    let Some(authorize_url) = metadata
        .get("authorization_endpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return OauthDiscovery::Manual {
            reason: "discovery_unavailable",
        };
    };
    let Some(token_url) = metadata
        .get("token_endpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return OauthDiscovery::Manual {
            reason: "discovery_unavailable",
        };
    };
    if !valid_oauth_url(&authorize_url, state.allow_loopback_mcp_for_tests)
        || !valid_oauth_url(&token_url, state.allow_loopback_mcp_for_tests)
    {
        return OauthDiscovery::Manual {
            reason: "discovery_unavailable",
        };
    }
    let scopes = minimal_scopes(&resource.scopes, &metadata);

    let caller = caller_client_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (client_id, client_secret, token_auth_method) = if let Some(client_id) = caller {
        (client_id.to_owned(), None, "none".to_owned())
    } else if let Some(client_id) = catalog_client_id(catalog_id) {
        let secret = catalog_client_secret(catalog_id);
        let method = if secret.is_some() {
            let preferred = preferred_auth_method(&metadata);
            if preferred == "none" {
                "client_secret_post".to_owned()
            } else {
                preferred.to_owned()
            }
        } else {
            "none".to_owned()
        };
        (client_id, secret, method)
    } else {
        // A provider that only supports a pre-registered app cannot be one-clicked without one.
        if let Some(entry) = catalog_id.and_then(catalog_entry)
            && !entry.auth_capabilities.contains(&"oauth_dcr")
        {
            return OauthDiscovery::Manual {
                reason: "provider_requires_app",
            };
        }
        let Some(registration_endpoint) = metadata
            .get("registration_endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| valid_oauth_url(value, state.allow_loopback_mcp_for_tests))
            .map(str::to_owned)
        else {
            return OauthDiscovery::Manual {
                reason: "dcr_unsupported",
            };
        };
        let requested = preferred_auth_method(&metadata);
        let Some((client_id, client_secret, method)) =
            register_client(state, &registration_endpoint, redirect_uri, requested).await
        else {
            return OauthDiscovery::Manual {
                reason: "dcr_unsupported",
            };
        };
        (client_id, client_secret, method)
    };

    OauthDiscovery::Ready(DiscoveredOauth {
        authorize_url,
        token_url,
        client_id,
        client_secret,
        token_auth_method,
        scopes,
        resource: Some(resource.resource),
        issuer: Some(issuer),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn header(value: &'static str) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static(value));
        headers
    }

    #[test]
    fn challenge_metadata_is_extracted_in_any_parameter_position() {
        assert_eq!(
            resource_metadata_from(&header(
                "Bearer realm=\"mcp\", resource_metadata=\"https://x.example/prm\""
            )),
            Some("https://x.example/prm".to_owned())
        );
        assert_eq!(
            resource_metadata_from(&header(
                "Bearer resource_metadata=\"https://x.example/prm\", realm=\"mcp\""
            )),
            Some("https://x.example/prm".to_owned())
        );
        assert_eq!(
            resource_metadata_from(&header("Bearer resource_metadata=https://x.example/prm")),
            Some("https://x.example/prm".to_owned())
        );
        assert_eq!(
            resource_metadata_from(&header(
                "Bearer error=\"invalid_token\", scope=\"a b\", resource_metadata=\"https://x.example/p\""
            )),
            Some("https://x.example/p".to_owned())
        );
    }

    #[test]
    fn challenge_without_metadata_is_ignored() {
        assert_eq!(resource_metadata_from(&header("Bearer")), None);
        assert_eq!(
            resource_metadata_from(&header("Bearer realm=\"mcp\", error=\"invalid_token\"")),
            None
        );
        // A similarly-named parameter must not be mistaken for the real one.
        assert_eq!(
            resource_metadata_from(&header(
                "Bearer xresource_metadata=\"https://evil.example\""
            )),
            None
        );
    }

    #[test]
    fn protected_resource_urls_are_path_scoped_first() {
        assert_eq!(
            protected_resource_urls("https://mcp.example/mcp"),
            vec![
                "https://mcp.example/.well-known/oauth-protected-resource/mcp".to_owned(),
                "https://mcp.example/.well-known/oauth-protected-resource".to_owned(),
            ]
        );
        assert_eq!(
            protected_resource_urls("https://mcp.example/"),
            vec!["https://mcp.example/.well-known/oauth-protected-resource".to_owned()]
        );
    }

    #[test]
    fn resource_must_match_the_endpoint_origin_and_path() {
        assert!(resource_matches(
            &json!("https://mcp.example/mcp"),
            "https://mcp.example/mcp"
        ));
        assert!(resource_matches(
            &json!("https://MCP.example/mcp/"),
            "https://mcp.example/mcp"
        ));
        assert!(!resource_matches(
            &json!("https://other.example/mcp"),
            "https://mcp.example/mcp"
        ));
        assert!(!resource_matches(
            &json!("https://mcp.example/other"),
            "https://mcp.example/mcp"
        ));
        // A document without a resource field is accepted for older servers.
        assert!(resource_matches(&Value::Null, "https://mcp.example/mcp"));
    }

    #[test]
    fn scopes_are_trimmed_and_bounded() {
        let metadata = json!({ "scopes_supported": [" read ", "", "write"] });
        assert_eq!(
            string_array(metadata.get("scopes_supported")),
            vec!["read", "write"]
        );
    }

    #[test]
    fn minimal_scopes_prefers_the_resource_and_omits_a_large_as_catalogue() {
        let small = json!({ "scopes_supported": ["as:read"] });
        assert_eq!(
            minimal_scopes(&["resource:read".to_owned()], &small),
            vec!["resource:read"]
        );
        assert_eq!(minimal_scopes(&[], &small), vec!["as:read"]);
        let large = json!({
            "scopes_supported": (0..32).map(|index| format!("s{index}")).collect::<Vec<_>>()
        });
        assert!(minimal_scopes(&[], &large).is_empty());
        let large_resource: Vec<String> = (0..32).map(|index| format!("r{index}")).collect();
        assert!(minimal_scopes(&large_resource, &json!({})).is_empty());
    }

    #[test]
    fn auth_method_prefers_basic_when_the_server_advertises_it() {
        let metadata = json!({
            "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"]
        });
        assert_eq!(preferred_auth_method(&metadata), "client_secret_basic");
        let post_only = json!({ "token_endpoint_auth_methods_supported": ["client_secret_post"] });
        assert_eq!(preferred_auth_method(&post_only), "client_secret_post");
        assert_eq!(preferred_auth_method(&json!({})), "none");
    }

    #[test]
    fn issuer_path_and_origin_helpers_are_case_aware_only_for_hosts() {
        assert_eq!(
            url_origin("https://Issuer.Example:8443/tenant/1"),
            Some("https://issuer.example:8443".to_owned())
        );
        assert_eq!(url_path("https://issuer.example/Tenant/1/"), "/Tenant/1");
        assert_eq!(url_path("https://issuer.example/"), "");
    }
}
