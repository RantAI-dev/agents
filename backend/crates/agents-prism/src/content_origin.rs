//! Separate content-origin hardening for private Prism previews and public share links.
//!
//! Private previews are served from a cookie-less origin, so a single-resource,
//! short-lived HMAC signature is the only authorization artifact. Public shares
//! use an opaque 256-bit token whose SHA-256 hash is the only thing persisted.

use agents_kernel::{PrismId, TenantId};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Hard ceiling on a signed preview's time-to-live (5 minutes, blueprint §3 & §7.3).
pub const MAX_PREVIEW_TTL_SECONDS: i64 = 300;

/// Domain separator bound into every signature so a signature can never be
/// replayed in another protocol context.
const PREVIEW_DOMAIN: &str = "preview-v1";

/// Errors produced while signing or verifying content-origin artifacts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContentOriginError {
    /// The configured origin is empty or is not an `http(s)` URL.
    #[error("content origin must be a non-empty http(s) URL")]
    InvalidOrigin,
    /// The requested lifetime exceeds [`MAX_PREVIEW_TTL_SECONDS`].
    #[error("preview lifetime exceeds the maximum of 300 seconds")]
    TtlTooLong,
    /// The preview is no longer valid at the supplied instant.
    #[error("preview has expired")]
    Expired,
    /// The lifetime cannot be represented as a positive duration.
    #[error("invalid preview lifetime")]
    InvalidTtl,
    /// The signing key was rejected by the MAC implementation.
    #[error("invalid signing secret")]
    InvalidSecret,
    /// The signature is malformed or does not match the bound parameters.
    #[error("invalid preview signature")]
    InvalidSignature,
}

/// The exact set of values bound to a private preview signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedPreviewParams {
    pub tenant_id: TenantId,
    pub prism_id: PrismId,
    pub version: u32,
    pub expires_at_unix: i64,
}

/// The CSP served by the content origin. `allow-same-origin` is deliberately
/// absent: a sandbox that could read its own origin could reach the app's data.
pub fn content_origin_csp_header() -> &'static str {
    "sandbox allow-scripts; default-src 'none'; img-src 'self' data: blob:; style-src 'unsafe-inline' 'self'; script-src 'unsafe-inline' 'self'; connect-src 'none'; frame-ancestors 'self'"
}

/// Canonical, domain-separated input to the preview HMAC.
fn canonical_preview_string(params: &SignedPreviewParams) -> String {
    format!(
        "{PREVIEW_DOMAIN}|{}|{}|{}|{}",
        params.tenant_id, params.prism_id, params.version, params.expires_at_unix
    )
}

/// Validates the origin and strips trailing slashes so the emitted path is unambiguous.
fn validate_origin(content_origin_base: &str) -> Result<&str, ContentOriginError> {
    let base = content_origin_base.trim().trim_end_matches('/');
    if base.is_empty() || !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(ContentOriginError::InvalidOrigin);
    }
    Ok(base)
}

fn preview_hmac(secret: &[u8], canonical: &str) -> Result<[u8; 32], ContentOriginError> {
    let mut mac =
        HmacSha256::new_from_slice(secret).map_err(|_| ContentOriginError::InvalidSecret)?;
    mac.update(canonical.as_bytes());
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(bytes.as_slice());
    Ok(out)
}

/// Signs a single-version private preview URL for the separate content origin.
///
/// Rejects an invalid origin, an already-expired deadline, and any lifetime
/// longer than [`MAX_PREVIEW_TTL_SECONDS`].
pub fn sign_preview_url(
    content_origin_base: &str,
    secret: &[u8],
    params: &SignedPreviewParams,
    now_unix: i64,
) -> Result<String, ContentOriginError> {
    let base = validate_origin(content_origin_base)?;
    let ttl = params
        .expires_at_unix
        .checked_sub(now_unix)
        .ok_or(ContentOriginError::InvalidTtl)?;
    if ttl <= 0 {
        return Err(ContentOriginError::Expired);
    }
    if ttl > MAX_PREVIEW_TTL_SECONDS {
        return Err(ContentOriginError::TtlTooLong);
    }

    let sig = preview_hmac(secret, &canonical_preview_string(params))?;
    let sig_b64url = URL_SAFE_NO_PAD.encode(sig);
    Ok(format!(
        "{base}/p/{}/v/{}?t={}&exp={}&sig={sig_b64url}",
        params.prism_id, params.version, params.tenant_id, params.expires_at_unix
    ))
}

/// Verifies a preview signature in constant time, binding the signature to the
/// exact tenant, prism, version, and expiry carried by the request.
pub fn verify_preview_signature(
    secret: &[u8],
    params: &SignedPreviewParams,
    sig_b64url: &str,
    now_unix: i64,
) -> Result<(), ContentOriginError> {
    if now_unix >= params.expires_at_unix {
        return Err(ContentOriginError::Expired);
    }
    let ttl = params
        .expires_at_unix
        .checked_sub(now_unix)
        .ok_or(ContentOriginError::InvalidTtl)?;
    if ttl > MAX_PREVIEW_TTL_SECONDS {
        return Err(ContentOriginError::TtlTooLong);
    }

    let provided = URL_SAFE_NO_PAD
        .decode(sig_b64url)
        .map_err(|_| ContentOriginError::InvalidSignature)?;
    let expected = preview_hmac(secret, &canonical_preview_string(params))?;
    if expected.as_slice().ct_eq(provided.as_slice()).into() {
        Ok(())
    } else {
        Err(ContentOriginError::InvalidSignature)
    }
}

/// Creates a 256-bit URL-safe public share token plus the SHA-256 hash to store.
///
/// The token is random bytes encoded as base64url (43 characters, no padding);
/// it is never a predictable UUID v7. Only `hash` is persisted, so a database
/// leak cannot be replayed as a bearer token.
#[must_use]
pub fn generate_public_share_token() -> (String, [u8; 32]) {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let raw_token = URL_SAFE_NO_PAD.encode(bytes);
    let digest = Sha256::digest(raw_token.as_bytes());
    let mut hash = [0u8; 32];
    hash.copy_from_slice(digest.as_slice());
    (raw_token, hash)
}

/// Constant-time verification of a presented share token against its stored hash.
#[must_use]
pub fn verify_public_share_token(raw_token: &str, expected_hash: &[u8; 32]) -> bool {
    let digest = Sha256::digest(raw_token.as_bytes());
    let mut computed = [0u8; 32];
    computed.copy_from_slice(digest.as_slice());
    computed.as_slice().ct_eq(expected_hash.as_slice()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"test-content-origin-signing-key";
    const NOW: i64 = 1_800_000_000;
    const BASE: &str = "https://rantaiusercontent.com";

    fn params() -> SignedPreviewParams {
        SignedPreviewParams {
            tenant_id: TenantId::new(),
            prism_id: PrismId::new(),
            version: 3,
            expires_at_unix: NOW + 120,
        }
    }

    // The workspace denies `unwrap`/`expect`/indexing, so tests assert the
    // preconditions explicitly and fall back to empty values on the impossible path.
    fn signed_url(p: &SignedPreviewParams) -> String {
        let result = sign_preview_url(BASE, SECRET, p, NOW);
        assert!(result.is_ok(), "signing should succeed");
        result.unwrap_or_default()
    }

    fn sig_of(url: &str) -> String {
        let split = url.rsplit_once("sig=");
        assert!(split.is_some(), "url carries a signature");
        split.map(|(_, sig)| sig.to_owned()).unwrap_or_default()
    }

    #[test]
    fn csp_header_is_sandboxed_without_same_origin() {
        let csp = content_origin_csp_header();
        assert!(csp.contains("sandbox allow-scripts"), "CSP: {csp}");
        assert!(!csp.contains("allow-same-origin"), "CSP: {csp}");
        assert!(csp.contains("connect-src 'none'"), "CSP: {csp}");
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let p = params();
        let url = signed_url(&p);

        assert!(url.starts_with(&format!(
            "{BASE}/p/{}/v/{}?t={}&exp={}&sig=",
            p.prism_id, p.version, p.tenant_id, p.expires_at_unix
        )));

        let sig = sig_of(&url);
        assert_eq!(
            verify_preview_signature(SECRET, &p, &sig, NOW),
            Ok(()),
            "valid signature must verify"
        );
    }

    #[test]
    fn a_wrong_secret_is_rejected() {
        let p = params();
        let sig = sig_of(&signed_url(&p));
        assert_eq!(
            verify_preview_signature(b"wrong-secret", &p, &sig, NOW),
            Err(ContentOriginError::InvalidSignature)
        );
    }

    #[test]
    fn an_expired_preview_is_rejected() {
        let p = params();
        let sig = sig_of(&signed_url(&p));

        assert_eq!(
            verify_preview_signature(SECRET, &p, &sig, p.expires_at_unix),
            Err(ContentOriginError::Expired),
            "verify rejects at the expiry instant"
        );
        assert_eq!(
            verify_preview_signature(SECRET, &p, &sig, p.expires_at_unix + 1),
            Err(ContentOriginError::Expired)
        );
    }

    #[test]
    fn signing_an_expired_or_zero_lifetime_is_rejected() {
        let p = params();
        assert_eq!(
            sign_preview_url(BASE, SECRET, &p, p.expires_at_unix),
            Err(ContentOriginError::Expired)
        );
        assert_eq!(
            sign_preview_url(BASE, SECRET, &p, p.expires_at_unix + 1),
            Err(ContentOriginError::Expired)
        );
    }

    #[test]
    fn ttl_over_the_five_minute_cap_is_rejected() {
        let mut p = params();
        p.expires_at_unix = NOW + MAX_PREVIEW_TTL_SECONDS;
        assert!(
            sign_preview_url(BASE, SECRET, &p, NOW).is_ok(),
            "exactly 300s is permitted"
        );

        p.expires_at_unix = NOW + MAX_PREVIEW_TTL_SECONDS + 1;
        assert_eq!(
            sign_preview_url(BASE, SECRET, &p, NOW),
            Err(ContentOriginError::TtlTooLong)
        );
    }

    #[test]
    fn tampering_with_any_bound_field_is_rejected() {
        let p = params();
        let sig = sig_of(&signed_url(&p));

        let mut tampered = p;
        tampered.tenant_id = TenantId::new();
        assert_eq!(
            verify_preview_signature(SECRET, &tampered, &sig, NOW),
            Err(ContentOriginError::InvalidSignature),
            "tenant_id is bound"
        );

        tampered = p;
        tampered.prism_id = PrismId::new();
        assert_eq!(
            verify_preview_signature(SECRET, &tampered, &sig, NOW),
            Err(ContentOriginError::InvalidSignature),
            "prism_id is bound"
        );

        tampered = p;
        tampered.version = p.version + 1;
        assert_eq!(
            verify_preview_signature(SECRET, &tampered, &sig, NOW),
            Err(ContentOriginError::InvalidSignature),
            "version is bound"
        );

        tampered = p;
        tampered.expires_at_unix = p.expires_at_unix + 1;
        assert_eq!(
            verify_preview_signature(SECRET, &tampered, &sig, NOW),
            Err(ContentOriginError::InvalidSignature),
            "expiry is bound"
        );
    }

    #[test]
    fn malformed_signature_is_rejected() {
        let p = params();
        assert_eq!(
            verify_preview_signature(SECRET, &p, "not*valid*base64url", NOW),
            Err(ContentOriginError::InvalidSignature)
        );
        let short_sig = URL_SAFE_NO_PAD.encode([0u8; 31]);
        assert_eq!(
            verify_preview_signature(SECRET, &p, &short_sig, NOW),
            Err(ContentOriginError::InvalidSignature)
        );
    }

    #[test]
    fn invalid_origins_are_rejected() {
        let p = params();
        for base in [
            "",
            "   ",
            "ftp://example.com",
            "example.com",
            "//example.com",
        ] {
            assert_eq!(
                sign_preview_url(base, SECRET, &p, NOW),
                Err(ContentOriginError::InvalidOrigin),
                "origin {base:?} must be rejected"
            );
        }
        assert!(
            sign_preview_url("https://uc.example.com/", SECRET, &p, NOW).is_ok(),
            "a trailing slash is tolerated"
        );
    }

    #[test]
    fn public_share_token_has_256_bits_of_entropy_and_is_unique() {
        let (token_a, hash_a) = generate_public_share_token();
        let (token_b, hash_b) = generate_public_share_token();

        assert_eq!(token_a.len(), 43, "32 bytes base64url-no-pad is 43 chars");
        assert_eq!(token_b.len(), 43);
        assert!(
            token_a
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "token must be URL-safe base64url"
        );
        let decoded = URL_SAFE_NO_PAD.decode(&token_a).unwrap_or_default();
        assert_eq!(decoded.len(), 32, "token decodes to 32 random bytes");
        assert_ne!(token_a, token_b, "two calls must not collide");
        assert_ne!(hash_a, hash_b);
    }

    #[test]
    fn public_share_token_verifies_and_fails_on_a_one_bit_flip() {
        let (token, hash) = generate_public_share_token();
        assert!(verify_public_share_token(&token, &hash));

        let mut flipped_hash = hash;
        if let Some(first) = flipped_hash.first_mut() {
            *first ^= 0b0000_0001;
        }
        assert_ne!(flipped_hash, hash, "flip actually changed the hash");
        assert!(
            !verify_public_share_token(&token, &flipped_hash),
            "a single-bit hash change must fail"
        );

        let mut flipped_token = token.clone().into_bytes();
        if let Some(first) = flipped_token.first_mut() {
            *first ^= 0b0000_0001;
        }
        assert_ne!(flipped_token, token.as_bytes(), "flip changed the token");
        let flipped = String::from_utf8(flipped_token).unwrap_or_default();
        assert!(
            !verify_public_share_token(&flipped, &hash),
            "a single-bit token change must fail"
        );
    }
}
