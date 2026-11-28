//! Opaque, high-entropy session tokens and RFC 7636 PKCE helpers.
//!
//! Prefixes make token-type confusion impossible at the HTTP boundary; the `SECURITY DEFINER`
//! lookup additionally pins each hash to one transport and one token kind.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::AuthError;

pub const ACCESS_PREFIX: &str = "rsa";
pub const REFRESH_PREFIX: &str = "rsr";
pub const COOKIE_PREFIX: &str = "rsc";
pub const PKCE_CODE_PREFIX: &str = "rpc";

const TOKEN_BYTES: usize = 32;

/// Creates `prefix_<base64url(32 random bytes)>` with 256 bits of entropy.
#[must_use]
pub fn new_opaque_token(prefix: &str) -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}_{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// Hashes a raw token once with SHA-256 for pre-tenant lookups.
#[must_use]
pub fn hash_token(raw: &str) -> [u8; 32] {
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// RFC 7636 `S256` challenge: base64url(SHA-256(verifier)) without padding.
#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Constant-time RFC 7636 `S256` verification. Accepts padded or unpadded challenges.
#[must_use]
pub fn verify_pkce(verifier: &str, challenge: &str) -> bool {
    let challenge = challenge.trim_end_matches('=');
    let Ok(expected) = URL_SAFE_NO_PAD.decode(challenge) else {
        return false;
    };
    let actual = Sha256::digest(verifier.as_bytes());
    bool::from(actual.as_slice().ct_eq(expected.as_slice()))
}

/// Enforces the token prefix before any database lookup (defence in depth against confusion).
pub fn require_prefix(raw: &str, prefix: &str) -> Result<(), AuthError> {
    let expected = format!("{prefix}_");
    if raw.starts_with(&expected) && raw.len() > expected.len() {
        Ok(())
    } else {
        Err(AuthError::InvalidToken)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_prefix_and_256_bits_of_entropy() {
        let access = new_opaque_token(ACCESS_PREFIX);
        let refresh = new_opaque_token(REFRESH_PREFIX);
        assert!(access.starts_with("rsa_"));
        assert!(refresh.starts_with("rsr_"));
        assert_ne!(access, refresh);
        let encoded = access.strip_prefix("rsa_").unwrap_or_default();
        assert_eq!(URL_SAFE_NO_PAD.decode(encoded).map(|b| b.len()), Ok(32));
        assert_eq!(hash_token(&access), hash_token(&access));
        assert_ne!(hash_token(&access), hash_token(&refresh));
    }

    #[test]
    fn pkce_matches_rfc_7636_test_vector_in_constant_time() {
        // Appendix B of RFC 7636.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_challenge(verifier), challenge);
        assert!(verify_pkce(verifier, challenge));
        assert!(verify_pkce(verifier, &format!("{challenge}==")));
        assert!(!verify_pkce(
            "wrong-verifier-that-is-long-enough-for-s256",
            challenge
        ));
        assert!(!verify_pkce(verifier, "!!!not-base64!!!"));
    }

    #[test]
    fn prefixes_are_distinct() {
        assert!(require_prefix(&new_opaque_token(ACCESS_PREFIX), ACCESS_PREFIX).is_ok());
        assert!(require_prefix(&new_opaque_token(REFRESH_PREFIX), ACCESS_PREFIX).is_err());
        assert!(require_prefix(&new_opaque_token(COOKIE_PREFIX), REFRESH_PREFIX).is_err());
    }
}
