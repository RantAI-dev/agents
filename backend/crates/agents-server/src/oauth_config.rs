//! Typed federation configuration loaded once into [`crate::AppState`].
//!
//! Secrets live only in this struct: no `Debug` impl is derived, no field is ever serialized, and
//! the OpenAPI document never sees a credential. Endpoint URLs are overridable so integration
//! tests can point every provider at a loopback mock without touching production defaults.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use agents_auth::oidc::{IdTokenVerification, apple_client_secret_jwt, verify_id_token_json};
use agents_db::DbPool;
use axum::http::header;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use crate::Edition;

/// Injectable DNS TXT resolver used by the admin domain-verification route.
pub type DnsTxtLookup =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Vec<String>> + Send>> + Send + Sync>;

const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const GOOGLE_ISSUER: &str = "https://accounts.google.com";

const APPLE_AUTHORIZE_URL: &str = "https://appleid.apple.com/auth/authorize";
const APPLE_TOKEN_URL: &str = "https://appleid.apple.com/auth/token";
const APPLE_JWKS_URL: &str = "https://appleid.apple.com/auth/keys";
const APPLE_ISSUER: &str = "https://appleid.apple.com";

const GITHUB_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GITHUB_API_BASE: &str = "https://api.github.com";
const GITHUB_ISSUER: &str = "https://github.com";

/// Google OAuth 2.0 / OIDC client.
#[derive(Clone)]
pub struct GoogleProvider {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: String,
    pub token_url: String,
    pub jwks_url: String,
    pub issuer: String,
}

/// Apple "Sign in with Apple" client (Services ID + ES256 team key).
#[derive(Clone)]
pub struct AppleProvider {
    pub client_id: String,
    pub team_id: String,
    pub key_id: String,
    pub private_key_pem: String,
    pub authorize_url: String,
    pub token_url: String,
    pub jwks_url: String,
    pub issuer: String,
}

/// GitHub OAuth App client.
#[derive(Clone)]
pub struct GithubProvider {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: String,
    pub token_url: String,
    pub api_base: String,
    pub issuer: String,
}

/// Browser federation configuration. Cloneable because [`crate::AppState`] is cloned per request.
#[derive(Clone, Default)]
pub struct FederationConfig {
    /// Canonical origin used to build callback URIs. Never derived from `Host`/`X-Forwarded-Host`.
    pub auth_origin: Option<String>,
    pub dev_insecure_cookie: bool,
    /// Explicit opt-in that allows social sign-in on `Edition::Onprem`.
    pub enable_social: bool,
    pub google: Option<GoogleProvider>,
    pub apple: Option<AppleProvider>,
    pub github: Option<GithubProvider>,
    /// Test-only client that may reach loopback mock providers (production egress blocks them).
    pub test_http: Option<reqwest::Client>,
    /// Test-only DNS TXT override for domain verification.
    pub dns_txt_lookup: Option<DnsTxtLookup>,
}

fn non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn truthy(value: &str) -> bool {
    value.eq_ignore_ascii_case("true") || value == "1"
}

fn env_flag(name: &str) -> bool {
    non_empty(name).is_some_and(|value| truthy(&value))
}

/// Validates and normalizes the canonical auth origin.
///
/// # Errors
/// Returns a message when the origin is not an absolute HTTPS URL (plain HTTP is accepted only in
/// explicit insecure-cookie dev mode).
fn normalize_origin(raw: &str, dev_insecure_cookie: bool) -> Result<String, String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| "RANTAI_AUTH_ORIGIN is not a valid URL")?;
    let scheme_ok = parsed.scheme() == "https"
        || (dev_insecure_cookie
            && parsed.scheme() == "http"
            && parsed.host_str() == Some("localhost"));
    if !scheme_ok || parsed.host_str().is_none() {
        return Err(
            "RANTAI_AUTH_ORIGIN must be an absolute HTTPS origin (HTTP is only allowed for \
             http://localhost in insecure dev mode)"
                .to_owned(),
        );
    }
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return Err("RANTAI_AUTH_ORIGIN must not include a path".to_owned());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("RANTAI_AUTH_ORIGIN must not include a query or fragment".to_owned());
    }
    Ok(format!(
        "{}://{}{}",
        parsed.scheme(),
        parsed.host_str().unwrap_or_default(),
        parsed
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default()
    ))
}

impl FederationConfig {
    /// Loads provider credentials from the environment.
    ///
    /// # Errors
    /// Returns a message when a configured provider has no valid callback origin, or the origin is
    /// not acceptable.
    pub fn from_env(_edition: Edition, dev_insecure_cookie: bool) -> Result<Self, String> {
        let auth_origin = match non_empty("RANTAI_AUTH_ORIGIN") {
            Some(raw) => Some(normalize_origin(&raw, dev_insecure_cookie)?),
            None if dev_insecure_cookie => Some("http://localhost:8080".to_owned()),
            None => None,
        };

        let google = match (
            non_empty("RANTAI_GOOGLE_CLIENT_ID"),
            non_empty("RANTAI_GOOGLE_CLIENT_SECRET"),
        ) {
            (Some(client_id), Some(client_secret)) => Some(GoogleProvider {
                client_id,
                client_secret,
                authorize_url: non_empty("RANTAI_GOOGLE_AUTHORIZE_URL")
                    .unwrap_or_else(|| GOOGLE_AUTHORIZE_URL.to_owned()),
                token_url: non_empty("RANTAI_GOOGLE_TOKEN_URL")
                    .unwrap_or_else(|| GOOGLE_TOKEN_URL.to_owned()),
                jwks_url: non_empty("RANTAI_GOOGLE_JWKS_URL")
                    .unwrap_or_else(|| GOOGLE_JWKS_URL.to_owned()),
                issuer: non_empty("RANTAI_GOOGLE_ISSUER")
                    .unwrap_or_else(|| GOOGLE_ISSUER.to_owned()),
            }),
            _ => None,
        };

        let apple = match (
            non_empty("RANTAI_APPLE_CLIENT_ID"),
            non_empty("RANTAI_APPLE_TEAM_ID"),
            non_empty("RANTAI_APPLE_KEY_ID"),
            non_empty("RANTAI_APPLE_PRIVATE_KEY"),
        ) {
            (Some(client_id), Some(team_id), Some(key_id), Some(private_key)) => {
                Some(AppleProvider {
                    client_id,
                    team_id,
                    key_id,
                    private_key_pem: private_key.replace("\\n", "\n"),
                    authorize_url: non_empty("RANTAI_APPLE_AUTHORIZE_URL")
                        .unwrap_or_else(|| APPLE_AUTHORIZE_URL.to_owned()),
                    token_url: non_empty("RANTAI_APPLE_TOKEN_URL")
                        .unwrap_or_else(|| APPLE_TOKEN_URL.to_owned()),
                    jwks_url: non_empty("RANTAI_APPLE_JWKS_URL")
                        .unwrap_or_else(|| APPLE_JWKS_URL.to_owned()),
                    issuer: non_empty("RANTAI_APPLE_ISSUER")
                        .unwrap_or_else(|| APPLE_ISSUER.to_owned()),
                })
            }
            _ => None,
        };

        let github = match (
            non_empty("RANTAI_GITHUB_CLIENT_ID"),
            non_empty("RANTAI_GITHUB_CLIENT_SECRET"),
        ) {
            (Some(client_id), Some(client_secret)) => Some(GithubProvider {
                client_id,
                client_secret,
                authorize_url: non_empty("RANTAI_GITHUB_AUTHORIZE_URL")
                    .unwrap_or_else(|| GITHUB_AUTHORIZE_URL.to_owned()),
                token_url: non_empty("RANTAI_GITHUB_TOKEN_URL")
                    .unwrap_or_else(|| GITHUB_TOKEN_URL.to_owned()),
                api_base: non_empty("RANTAI_GITHUB_API_BASE")
                    .unwrap_or_else(|| GITHUB_API_BASE.to_owned()),
                issuer: non_empty("RANTAI_GITHUB_ISSUER")
                    .unwrap_or_else(|| GITHUB_ISSUER.to_owned()),
            }),
            _ => None,
        };

        let any_provider = google.is_some() || apple.is_some() || github.is_some();
        if any_provider && auth_origin.is_none() {
            return Err(
                "RANTAI_AUTH_ORIGIN must be set when a social provider is configured".to_owned(),
            );
        }
        Ok(Self {
            auth_origin,
            dev_insecure_cookie,
            enable_social: env_flag("RANTAI_ENABLE_SOCIAL_AUTH"),
            google,
            apple,
            github,
            test_http: None,
            dns_txt_lookup: None,
        })
    }

    /// Providers that may actually start a sign-in on this edition, in stable order.
    #[must_use]
    pub fn social_providers(&self, edition: Edition) -> Vec<&'static str> {
        let mut providers = Vec::new();
        if self.google.is_some() {
            providers.push("google");
        }
        if self.apple.is_some() {
            providers.push("apple");
        }
        if self.github.is_some() {
            providers.push("github");
        }
        // On-Premise defaults to disabled even with credentials present: an operator must opt in.
        if edition == Edition::Onprem && !self.enable_social {
            return Vec::new();
        }
        providers
    }

    /// Whether `provider` is configured AND effectively enabled on this edition.
    #[must_use]
    pub fn provider_enabled(&self, edition: Edition, provider: &str) -> bool {
        self.social_providers(edition).contains(&provider)
    }

    /// Provider callback URI built from the pinned origin, never from request headers.
    #[must_use]
    pub fn callback_uri(&self, provider: &str) -> Option<String> {
        self.auth_origin
            .as_ref()
            .map(|origin| format!("{origin}/v1/auth/oauth/{provider}/callback"))
    }

    /// Enterprise OIDC callback URI built from the pinned origin.
    #[must_use]
    pub fn sso_callback_uri(&self) -> Option<String> {
        self.auth_origin
            .as_ref()
            .map(|origin| format!("{origin}/v1/auth/sso/callback"))
    }

    /// HTTP client for provider calls. Tests inject a loopback-capable client; production callers
    /// build a pinned egress client per URL instead of using this fallback.
    #[must_use]
    pub fn plain_http(&self) -> reqwest::Client {
        self.test_http.clone().unwrap_or_else(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_default()
        })
    }

    /// Resolves TXT records for a domain. Test overrides win; production uses DNS-over-HTTPS so the
    /// process needs no local resolver and no raw UDP socket.
    pub async fn lookup_dns_txt(&self, domain: &str) -> Vec<String> {
        if let Some(lookup) = &self.dns_txt_lookup {
            return lookup(domain.to_owned()).await;
        }
        let url = format!("https://cloudflare-dns.com/dns-query?name={domain}&type=TXT");
        let client = self.plain_http();
        let Ok(response) = client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/dns-json")
            .send()
            .await
        else {
            return Vec::new();
        };
        let Ok(body) = response.json::<serde_json::Value>().await else {
            return Vec::new();
        };
        body.get("Answer")
            .and_then(serde_json::Value::as_array)
            .map(|answers| {
                answers
                    .iter()
                    .filter_map(|answer| answer.get("data").and_then(serde_json::Value::as_str))
                    .map(unquote_txt)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Removes the DNS JSON quoting from a TXT record and joins split strings.
fn unquote_txt(raw: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = raw.trim().chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars.get(index).copied().unwrap_or_default();
        index += 1;
        if ch == '"' {
            while let Some(inner) = chars.get(index).copied() {
                index += 1;
                if inner == '\\' {
                    if let Some(escaped) = chars.get(index).copied() {
                        out.push(escaped);
                        index += 1;
                    }
                } else if inner == '"' {
                    break;
                } else {
                    out.push(inner);
                }
            }
        } else if !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out
}

/// What a provider told us about the person. `subject` is always the immutable identifier.
pub struct SocialProfile {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub display_name: Option<String>,
    pub is_private_relay: bool,
}

/// The endpoints an enterprise IdP advertises in its discovery document.
pub struct OidcEndpoints {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
}

// ---------------------------------------------------------------------------
// Provider HTTP calls. Tests inject a loopback client; production pins egress.
// ---------------------------------------------------------------------------

async fn http_get_json(
    config: &FederationConfig,
    url: &str,
    bearer: Option<&str>,
) -> Result<serde_json::Value, ()> {
    let client = if let Some(client) = &config.test_http {
        client.clone()
    } else {
        let policy = agents_egress::EgressPolicy::default();
        agents_egress::build_pinned_client(url, &policy)
            .await
            .map_err(|_| ())?
            .0
    };
    let mut request = client
        .get(url)
        .header(header::ACCEPT, "application/json")
        .header(header::USER_AGENT, "rantai-agents/2");
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    response.json().await.map_err(|_| ())
}

async fn http_get_text(config: &FederationConfig, url: &str) -> Result<String, ()> {
    let client = if let Some(client) = &config.test_http {
        client.clone()
    } else {
        let policy = agents_egress::EgressPolicy::default();
        agents_egress::build_pinned_client(url, &policy)
            .await
            .map_err(|_| ())?
            .0
    };
    let response = client.get(url).send().await.map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    response.text().await.map_err(|_| ())
}

async fn http_post_form(
    config: &FederationConfig,
    url: &str,
    form: &[(&str, &str)],
) -> Result<serde_json::Value, ()> {
    let client = if let Some(client) = &config.test_http {
        client.clone()
    } else {
        let policy = agents_egress::EgressPolicy::default();
        agents_egress::build_pinned_client(url, &policy)
            .await
            .map_err(|_| ())?
            .0
    };
    let response = client
        .post(url)
        .header(header::ACCEPT, "application/json")
        .header(header::USER_AGENT, "rantai-agents/2")
        .form(form)
        .send()
        .await
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    response.json().await.map_err(|_| ())
}

// ---------------------------------------------------------------------------
// Provider exchanges.
// ---------------------------------------------------------------------------

pub async fn exchange_google(
    config: &FederationConfig,
    expected_issuer: &Option<String>,
    expected_client_id: &Option<String>,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    nonce: &str,
) -> Option<SocialProfile> {
    let provider = config.google.as_ref()?;
    let issuer = expected_issuer
        .as_deref()
        .unwrap_or(provider.issuer.as_str());
    let client_id = expected_client_id
        .as_deref()
        .unwrap_or(provider.client_id.as_str());
    let token = http_post_form(
        config,
        &provider.token_url,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("client_secret", provider.client_secret.as_str()),
            ("code_verifier", verifier),
        ],
    )
    .await
    .ok()?;
    let id_token = token.get("id_token")?.as_str()?;
    let jwks = http_get_text(config, &provider.jwks_url).await.ok()?;
    let verified = verify_id_token_json(
        id_token,
        &jwks,
        IdTokenVerification {
            issuer,
            audience: client_id,
            nonce,
        },
    )
    .ok()?;
    Some(SocialProfile {
        issuer: verified.issuer,
        subject: verified.subject,
        display_name: verified
            .email
            .as_deref()
            .map(|email| email.split('@').next().unwrap_or_default().to_owned()),
        email: verified.email,
        email_verified: verified.email_verified,
        is_private_relay: false,
    })
}

pub async fn exchange_github(
    config: &FederationConfig,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    pool: &DbPool,
) -> Option<SocialProfile> {
    let provider = config.github.as_ref()?;
    let token = http_post_form(
        config,
        &provider.token_url,
        &[
            ("client_id", provider.client_id.as_str()),
            ("client_secret", provider.client_secret.as_str()),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ],
    )
    .await
    .ok()?;
    let access_token = token.get("access_token")?.as_str()?;
    let user = http_get_json(
        config,
        &format!("{}/user", provider.api_base.trim_end_matches('/')),
        Some(access_token),
    )
    .await
    .ok()?;
    // Immutable numeric id only: `login` and public `email` are mutable and never identity keys.
    let subject = user
        .get("id")
        .and_then(|id| {
            id.as_u64()
                .map(|value| value.to_string())
                .or_else(|| id.as_str().map(str::to_owned))
        })
        .filter(|id| !id.is_empty())?;
    let display_name = user
        .get("name")
        .and_then(serde_json::Value::as_str)
        .or_else(|| user.get("login").and_then(serde_json::Value::as_str))
        .map(str::to_owned);
    // Repeat logins resolve by subject; the email list is only needed for a first-time signup.
    let existing = pool
        .lookup_social_identity("github", &provider.issuer, &subject)
        .await
        .ok()
        .flatten();
    let email = if existing.is_some() {
        None
    } else {
        let emails = http_get_json(
            config,
            &format!("{}/user/emails", provider.api_base.trim_end_matches('/')),
            Some(access_token),
        )
        .await
        .ok()?;
        primary_verified_email(&emails)
    };
    Some(SocialProfile {
        issuer: provider.issuer.clone(),
        subject,
        email_verified: email.is_some(),
        email,
        display_name,
        is_private_relay: false,
    })
}

/// Exactly one `primary && verified` entry, otherwise no email at all.
fn primary_verified_email(emails: &serde_json::Value) -> Option<String> {
    let matches: Vec<&str> = emails
        .as_array()?
        .iter()
        .filter(|entry| {
            entry.get("primary").and_then(serde_json::Value::as_bool) == Some(true)
                && entry.get("verified").and_then(serde_json::Value::as_bool) == Some(true)
        })
        .filter_map(|entry| entry.get("email").and_then(serde_json::Value::as_str))
        .filter(|email| email.contains('@'))
        .collect();
    match matches.as_slice() {
        [email] => Some((*email).to_owned()),
        _ => None,
    }
}

pub async fn exchange_apple(
    config: &FederationConfig,
    expected_issuer: &Option<String>,
    expected_client_id: &Option<String>,
    code: &str,
    redirect_uri: &str,
    nonce: &str,
) -> Option<SocialProfile> {
    let provider = config.apple.as_ref()?;
    let issuer = expected_issuer
        .as_deref()
        .unwrap_or(provider.issuer.as_str());
    let client_id = expected_client_id
        .as_deref()
        .unwrap_or(provider.client_id.as_str());
    let client_secret = apple_client_secret_jwt(
        &provider.team_id,
        client_id,
        &provider.key_id,
        &provider.private_key_pem,
    )
    .ok()?;
    let token = http_post_form(
        config,
        &provider.token_url,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("client_secret", client_secret.as_str()),
        ],
    )
    .await
    .ok()?;
    let id_token = token.get("id_token")?.as_str()?;
    let jwks = http_get_text(config, &provider.jwks_url).await.ok()?;
    let verified = verify_id_token_json(
        id_token,
        &jwks,
        IdTokenVerification {
            issuer,
            audience: client_id,
            nonce,
        },
    )
    .ok()?;
    let is_private_relay = verified
        .email
        .as_deref()
        .is_some_and(|email| email.ends_with("@privaterelay.appleid.com"));
    Some(SocialProfile {
        issuer: verified.issuer,
        subject: verified.subject,
        display_name: None,
        email: verified.email,
        email_verified: verified.email_verified,
        is_private_relay,
    })
}

pub async fn discover_oidc(config: &FederationConfig, issuer: &str) -> Option<OidcEndpoints> {
    let discovery_url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let document = http_get_json(config, &discovery_url, None).await.ok()?;
    let discovered_issuer = document.get("issuer")?.as_str()?;
    if discovered_issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
        return None;
    }
    let authorization_endpoint = document.get("authorization_endpoint")?.as_str()?.to_owned();
    let token_endpoint = document.get("token_endpoint")?.as_str()?.to_owned();
    let jwks_uri = document.get("jwks_uri")?.as_str()?.to_owned();
    // Never follow an IdP document to a plain-HTTP endpoint unless tests injected a client.
    if config.test_http.is_none()
        && (!authorization_endpoint.starts_with("https://")
            || !token_endpoint.starts_with("https://")
            || !jwks_uri.starts_with("https://"))
    {
        return None;
    }
    Some(OidcEndpoints {
        authorization_endpoint,
        token_endpoint,
        jwks_uri,
    })
}

/// Pinned values for an enterprise authorization-code exchange.
pub struct EnterpriseExchange<'a> {
    pub token_endpoint: &'a str,
    pub jwks_uri: &'a str,
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub client_secret: &'a str,
    pub code: &'a str,
    pub redirect_uri: &'a str,
    pub code_verifier: &'a str,
    pub nonce: &'a str,
}

/// Exchanges an enterprise authorization code and verifies the returned ID token against the
/// issuer, audience, and nonce pinned in the state row.
pub async fn exchange_enterprise(
    config: &FederationConfig,
    request: EnterpriseExchange<'_>,
) -> Option<agents_auth::oidc::VerifiedIdToken> {
    let token = http_post_form(
        config,
        request.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", request.code),
            ("redirect_uri", request.redirect_uri),
            ("client_id", request.client_id),
            ("client_secret", request.client_secret),
            ("code_verifier", request.code_verifier),
        ],
    )
    .await
    .ok()?;
    let id_token = token.get("id_token")?.as_str()?;
    let jwks = http_get_text(config, request.jwks_uri).await.ok()?;
    verify_id_token_json(
        id_token,
        &jwks,
        IdTokenVerification {
            issuer: request.issuer,
            audience: request.client_id,
            nonce: request.nonce,
        },
    )
    .ok()
}

// ---------------------------------------------------------------------------
// At-rest sealing for write-only credentials (`identity_providers.client_secret_envelope`,
// `user_mfa_factors.secret_envelope`)
// ---------------------------------------------------------------------------

/// Column name shared by every sealed credential, bound into the AES-GCM AAD.
const SECRET_ENVELOPE_COLUMN: &str = "secret_envelope";
/// Legacy dev rows from `0010` stored `{"clientSecret": "..."}` in clear. Reading them still works
/// (so an existing local database does not lose its provider) but every write reseals them.
const LEGACY_SECRET_KEY: &str = "clientSecret";
/// Only used when neither `RANTAI_SSO_ENCRYPTION_KEY` nor `RANTAI_PREVIEW_SIGNING_SECRET` is set.
/// That combination is a development/test configuration: production must configure a real key,
/// and a ciphertext sealed with this constant provides no confidentiality against a source reader.
const DEV_FALLBACK_KEK_MATERIAL: &[u8] = b"rantai-dev-only-envelope-kek-do-not-ship";

/// The server secret every derived key in this crate starts from.
///
/// `RANTAI_SSO_ENCRYPTION_KEY` wins when set, then the preview signing secret, then the development
/// fallback. One lookup, so a sealed column and a keyed digest can never end up on different
/// material after someone reorders the env reads.
pub(crate) fn configured_secret_material(preview_signing_secret: Option<&[u8]>) -> Vec<u8> {
    non_empty("RANTAI_SSO_ENCRYPTION_KEY")
        .map(String::into_bytes)
        .or_else(|| preview_signing_secret.map(<[u8]>::to_vec))
        .unwrap_or_else(|| DEV_FALLBACK_KEK_MATERIAL.to_vec())
}

/// Derives the 32-byte KEK for one purpose from the configured material.
///
/// SHA-256 over `purpose || 0x00 || material` keeps SSO provider secrets and TOTP secrets on
/// different keys even when both are sealed under the same configured secret, and accepts any
/// sufficiently long configured value (raw text or base64) without a length requirement.
fn envelope_kek(purpose: &str, preview_signing_secret: Option<&[u8]>) -> [u8; 32] {
    let material = configured_secret_material(preview_signing_secret);
    let mut hasher = Sha256::new();
    hasher.update(b"rantai-envelope-kek-v1\x00");
    hasher.update(purpose.as_bytes());
    hasher.update([0u8]);
    hasher.update(&material);
    hasher.finalize().into()
}

/// Builds the key ring used by every sealed column, for one purpose (`"sso"` / `"mfa"`).
///
/// # Errors
/// Returns `CryptoError` when the derived key cannot be installed in the ring.
fn envelope_ring(
    purpose: &str,
    preview_signing_secret: Option<&[u8]>,
) -> Result<agents_crypto::KeyRingKekProvider, agents_crypto::CryptoError> {
    // Base64 is the ring's input format; the derived bytes are already exactly 32 long.
    agents_crypto::KeyRingKekProvider::from_base64_pairs(
        1,
        [(
            1,
            STANDARD.encode(envelope_kek(purpose, preview_signing_secret)),
        )],
    )
}

/// Seals one value into a named column of a named row.
///
/// AAD binds `(tenant_id, table, row_id, column, key_version)`, so a ciphertext copied to another
/// tenant, row, or column fails authentication instead of decrypting.
///
/// # Errors
/// Returns `CryptoError` when the KEK is unavailable or AEAD sealing fails.
pub(crate) fn seal_column(
    purpose: &str,
    preview_signing_secret: Option<&[u8]>,
    tenant_id: agents_kernel::TenantId,
    table: &str,
    row_id: &str,
    column: &str,
    plaintext: &str,
) -> Result<serde_json::Value, agents_crypto::CryptoError> {
    let ring = envelope_ring(purpose, preview_signing_secret)?;
    let sealed = agents_crypto::seal(
        &ring,
        tenant_id,
        table,
        row_id,
        column,
        plaintext.as_bytes(),
    )?;
    serde_json::to_value(sealed).map_err(|_| agents_crypto::CryptoError::EncryptFailed)
}

/// Seals one write-only secret into the JSONB value stored in its row.
///
/// AAD binds `(tenant_id, table, row_id, column, key_version)`, so a ciphertext copied to another
/// tenant, row, or column fails authentication instead of decrypting.
///
/// # Errors
/// Returns `CryptoError` when the KEK is unavailable or AEAD sealing fails.
pub fn seal_stored_secret(
    purpose: &str,
    preview_signing_secret: Option<&[u8]>,
    tenant_id: agents_kernel::TenantId,
    table: &str,
    row_id: &str,
    secret: &str,
) -> Result<serde_json::Value, agents_crypto::CryptoError> {
    seal_column(
        purpose,
        preview_signing_secret,
        tenant_id,
        table,
        row_id,
        SECRET_ENVELOPE_COLUMN,
        secret,
    )
}

/// Opens one sealed column value. `None` means the row carries no value or the envelope fails
/// authentication (a rotated or foreign ciphertext is treated as unreadable, never trusted).
#[must_use]
pub(crate) fn open_column(
    purpose: &str,
    preview_signing_secret: Option<&[u8]>,
    tenant_id: agents_kernel::TenantId,
    table: &str,
    row_id: &str,
    column: &str,
    stored: &serde_json::Value,
) -> Option<String> {
    let envelope: agents_crypto::SealedEnvelope = serde_json::from_value(stored.clone()).ok()?;
    let ring = envelope_ring(purpose, preview_signing_secret).ok()?;
    let opened = agents_crypto::open(&ring, tenant_id, table, row_id, column, &envelope).ok()?;
    String::from_utf8(opened.to_vec()).ok()
}

/// Opens one stored secret, accepting both the sealed envelope and the legacy plaintext shape.
///
/// Returns `None` when the row carries no secret or the envelope fails authentication (a rotated
/// or foreign ciphertext is treated as "no secret configured" rather than trusted).
#[must_use]
pub fn open_stored_secret(
    purpose: &str,
    preview_signing_secret: Option<&[u8]>,
    tenant_id: agents_kernel::TenantId,
    table: &str,
    row_id: &str,
    stored: &serde_json::Value,
) -> Option<String> {
    if let Some(legacy) = stored
        .get(LEGACY_SECRET_KEY)
        .and_then(serde_json::Value::as_str)
    {
        return Some(legacy.to_owned());
    }
    open_column(
        purpose,
        preview_signing_secret,
        tenant_id,
        table,
        row_id,
        SECRET_ENVELOPE_COLUMN,
        stored,
    )
}

/// Loads and decrypts one provider's client secret inside the tenant's RLS context.
///
/// # Errors
/// There is no error variant: a missing row, a database error, or an envelope that fails
/// authentication all mean "no usable secret", which is what the caller must assume anyway.
pub async fn load_identity_provider_client_secret(
    pool: &agents_db::DbPool,
    tenant_id: agents_kernel::TenantId,
    provider_id: Uuid,
    preview_signing_secret: Option<&[u8]>,
) -> Option<String> {
    let mut tx = pool.begin_tenant(tenant_id, None).await.ok()?;
    let row: Option<(Option<serde_json::Value>,)> = sqlx::query_as(
        "SELECT client_secret_envelope FROM identity_providers \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id.as_uuid())
    .bind(provider_id)
    .fetch_optional(tx.conn())
    .await
    .ok()?;
    let opened = row.and_then(|(stored,)| {
        let stored = stored?;
        open_stored_secret(
            "sso",
            preview_signing_secret,
            tenant_id,
            "identity_providers",
            &provider_id.to_string(),
            &stored,
        )
    });
    let _ = tx.commit().await;
    opened
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_answers_are_unquoted_and_joined() {
        assert_eq!(unquote_txt("\"rantai-verify=abc\""), "rantai-verify=abc");
        assert_eq!(unquote_txt("\"part1\" \"part2\""), "part1part2");
        assert_eq!(unquote_txt("\"with \\\"quote\\\"\""), "with \"quote\"");
    }

    #[test]
    fn origins_must_be_https_except_localhost_dev() {
        assert!(normalize_origin("https://app.rantai.ai", false).is_ok());
        assert!(normalize_origin("https://app.rantai.ai/", false).is_ok());
        assert!(normalize_origin("http://app.rantai.ai", true).is_err());
        assert!(normalize_origin("http://localhost:8080", true).is_ok());
        assert!(normalize_origin("https://app.rantai.ai/path", false).is_err());
    }

    #[test]
    fn onprem_requires_explicit_social_opt_in() {
        let mut config = FederationConfig {
            auth_origin: Some("https://app.example".to_owned()),
            ..FederationConfig::default()
        };
        config.google = Some(GoogleProvider {
            client_id: "id".to_owned(),
            client_secret: "secret".to_owned(),
            authorize_url: GOOGLE_AUTHORIZE_URL.to_owned(),
            token_url: GOOGLE_TOKEN_URL.to_owned(),
            jwks_url: GOOGLE_JWKS_URL.to_owned(),
            issuer: GOOGLE_ISSUER.to_owned(),
        });
        assert!(config.social_providers(Edition::Onprem).is_empty());
        assert_eq!(config.social_providers(Edition::Cloud), vec!["google"]);
        config.enable_social = true;
        assert_eq!(config.social_providers(Edition::Onprem), vec!["google"]);
    }
}
