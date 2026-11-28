//! SSRF-hardened outbound HTTP client with DNS pinning and private-network refusal.
//!
//! Every outbound request (MCP, OIDC/JWKS, SAML metadata, webhooks, scrapers) must route through
//! [`EgressClient`]: `.no_proxy()`, `redirect::Policy::none()`, DNS resolved once and verified via
//! [`net::is_public`] before pinning socket addresses onto the `reqwest::Client`.

pub mod net;

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use thiserror::Error;
use url::{Host, Url};

#[derive(Debug, Error)]
pub enum EgressError {
    #[error("invalid url")]
    InvalidUrl,
    #[error("unsupported scheme: only http and https are allowed")]
    UnsupportedScheme,
    #[error("url missing host")]
    MissingHost,
    #[error("dns resolution failed")]
    DnsFailed,
    #[error("destination address is blocked by egress policy")]
    BlockedAddress,
    #[error("http client error")]
    HttpClient,
}

#[derive(Debug, Clone)]
pub struct EgressPolicy {
    pub allow_http: bool,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl Default for EgressPolicy {
    fn default() -> Self {
        Self {
            allow_http: false,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
        }
    }
}

/// Validates and resolves `raw_url` against [`net::is_public`] and returns pinned socket addresses.
///
/// # Errors
/// Returns `EgressError::BlockedAddress` if any resolved IP is loopback, RFC1918, link-local,
/// cloud metadata (`169.254.169.254`, `fd00:ec2::254`), CGNAT, ULA, or mapped/NAT64 private IPv4.
pub async fn resolve_and_pin(
    raw_url: &str,
    policy: &EgressPolicy,
) -> Result<(Url, String, Vec<SocketAddr>), EgressError> {
    let parsed = Url::parse(raw_url).map_err(|_| EgressError::InvalidUrl)?;
    match parsed.scheme() {
        "https" => {}
        "http" if policy.allow_http => {}
        _ => return Err(EgressError::UnsupportedScheme),
    }
    let port = parsed
        .port_or_known_default()
        .ok_or(EgressError::InvalidUrl)?;
    let (host, addrs) = match parsed.host().ok_or(EgressError::MissingHost)? {
        Host::Ipv4(v4) => {
            let ip = IpAddr::V4(v4);
            if !net::is_public(ip) {
                return Err(EgressError::BlockedAddress);
            }
            (v4.to_string(), vec![SocketAddr::new(ip, port)])
        }
        Host::Ipv6(v6) => {
            let ip = IpAddr::V6(v6);
            if !net::is_public(ip) {
                return Err(EgressError::BlockedAddress);
            }
            (v6.to_string(), vec![SocketAddr::new(ip, port)])
        }
        Host::Domain(domain) => {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
                .await
                .map_err(|_| EgressError::DnsFailed)?
                .collect();
            if resolved.is_empty() {
                return Err(EgressError::DnsFailed);
            }
            if resolved.iter().any(|addr| !net::is_public(addr.ip())) {
                return Err(EgressError::BlockedAddress);
            }
            (domain.to_owned(), resolved)
        }
    };
    Ok((parsed, host, addrs))
}

/// Builds a pinned `reqwest::Client` bound solely to the validated addresses for `host`,
/// disabling environment proxies and HTTP redirects (preventing redirect-to-localhost SSRF).
///
/// # Errors
/// Returns `EgressError` if the URL is blocked or client construction fails.
pub async fn build_pinned_client(
    raw_url: &str,
    policy: &EgressPolicy,
) -> Result<(reqwest::Client, Url), EgressError> {
    let (url, host, addrs) = resolve_and_pin(raw_url, policy).await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(policy.connect_timeout)
        .timeout(policy.request_timeout)
        .resolve_to_addrs(&host, &addrs)
        .build()
        .map_err(|_| EgressError::HttpClient)?;
    Ok((client, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn blocks_loopback_private_and_cloud_metadata_urls() {
        let policy = EgressPolicy {
            allow_http: true,
            ..EgressPolicy::default()
        };
        for target in [
            "http://127.0.0.1:8080/secret",
            "http://[::1]:8080/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/internal",
            "http://192.168.1.1/router",
            "http://[::ffff:127.0.0.1]/mapped",
            "http://localhost/admin",
        ] {
            let err = resolve_and_pin(target, &policy).await;
            assert!(
                matches!(err, Err(EgressError::BlockedAddress)),
                "expected BlockedAddress for {target}, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn blocks_plain_http_by_default_and_file_schemes() {
        let policy = EgressPolicy::default();
        assert!(matches!(
            resolve_and_pin("http://1.1.1.1/", &policy).await,
            Err(EgressError::UnsupportedScheme)
        ));
        assert!(matches!(
            resolve_and_pin("file:///etc/passwd", &policy).await,
            Err(EgressError::UnsupportedScheme)
        ));
    }

    #[tokio::test]
    async fn allows_public_ip_literal_and_pins_socket_addr() {
        let policy = EgressPolicy::default();
        let res = resolve_and_pin("https://1.1.1.1/dns-query", &policy).await;
        assert!(res.is_ok(), "public IP literal should pass: {res:?}");
    }
}
