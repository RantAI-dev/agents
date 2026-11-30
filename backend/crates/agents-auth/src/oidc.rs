//! Pure OIDC ID-token verification and DNS-TXT domain ownership helpers.
//!
//! Only asymmetric algorithms are accepted (`none` and every `HS*` variant are rejected before
//! key selection). Callers fetch JWKS through the SSRF-hardened egress client and pass the parsed
//! `JwkSet` here; this module performs no network I/O.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use jsonwebtoken::jwk::{AlgorithmParameters, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::AuthError;

/// Clock skew tolerated for `exp`, `iat`, and `nbf` (seconds).
pub const LEEWAY_SECONDS: i64 = 60;

const ALLOWED_ALGORITHMS: &[Algorithm] = &[
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
];

/// Claims a caller may trust after [`verify_id_token`] succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifiedIdToken {
    pub subject: String,
    pub issuer: String,
    pub audience: String,
    pub nonce: String,
    /// `email` when the IdP asserted one. Never used as an identity key.
    pub email: Option<String>,
    /// Strictly parsed `email_verified`: `true` (bool) or Apple's `"true"` string only.
    pub email_verified: bool,
}

/// The three values bound to the sign-in attempt started by the browser/client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdTokenVerification<'a> {
    pub issuer: &'a str,
    pub audience: &'a str,
    pub nonce: &'a str,
}

/// Verifies an OIDC ID token against a trusted JWKS and the per-attempt expected values.
///
/// # Errors
/// Returns a generic [`AuthError`] for any malformed, unsigned, symmetric, expired, or mismatched
/// token. Claim details are never exposed to the caller.
pub fn verify_id_token(
    raw_token: &str,
    jwks: &JwkSet,
    expected: IdTokenVerification<'_>,
) -> Result<VerifiedIdToken, AuthError> {
    let header = decode_header(raw_token).map_err(|_| AuthError::InvalidToken)?;
    if !ALLOWED_ALGORITHMS.contains(&header.alg) {
        return Err(AuthError::InvalidAlgorithm);
    }

    let jwk = match header.kid.as_deref() {
        Some(kid) => jwks.find(kid).ok_or(AuthError::InvalidKey)?,
        None if jwks.keys.len() == 1 => jwks.keys.first().ok_or(AuthError::InvalidKey)?,
        None => return Err(AuthError::InvalidKey),
    };
    if !matches!(
        jwk.algorithm,
        AlgorithmParameters::RSA(_) | AlgorithmParameters::EllipticCurve(_)
    ) {
        return Err(AuthError::InvalidAlgorithm);
    }
    if jwk
        .common
        .key_algorithm
        .is_some_and(|claimed| claimed.to_string() != format!("{:?}", header.alg))
    {
        return Err(AuthError::InvalidAlgorithm);
    }
    let key = DecodingKey::from_jwk(jwk).map_err(|_| AuthError::InvalidKey)?;

    let mut validation = Validation::new(header.alg);
    validation.validate_nbf = true;
    validation.leeway = LEEWAY_SECONDS.unsigned_abs();
    validation.set_issuer(&[expected.issuer]);
    validation.set_audience(&[expected.audience]);
    // `iss` is required explicitly: a token that omits it must never be accepted just because
    // `set_issuer` only checks the claim when present.
    validation.set_required_spec_claims(&["exp", "iat", "iss"]);
    let data = decode::<serde_json::Value>(raw_token, &key, &validation)
        .map_err(|_| AuthError::InvalidToken)?;
    let claims = data.claims;
    let now = Utc::now().timestamp();

    let iat = claims
        .get("iat")
        .and_then(serde_json::Value::as_i64)
        .ok_or(AuthError::InvalidClaims)?;
    if iat > now.saturating_add(LEEWAY_SECONDS) {
        return Err(AuthError::InvalidClaims);
    }
    if let Some(nbf) = claims.get("nbf").and_then(serde_json::Value::as_i64)
        && nbf > now.saturating_add(LEEWAY_SECONDS)
    {
        return Err(AuthError::InvalidClaims);
    }

    check_audience(&claims, expected.audience)?;

    let subject = claims
        .get("sub")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if subject.is_empty() {
        return Err(AuthError::InvalidClaims);
    }
    let nonce = claims
        .get("nonce")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if nonce.is_empty() || !bool::from(nonce.as_bytes().ct_eq(expected.nonce.as_bytes())) {
        return Err(AuthError::InvalidNonce);
    }
    let issuer = claims
        .get("iss")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    // Defence in depth: the library validates the claim, but the caller must be able to trust that
    // the returned issuer is byte-identical to the one it pinned for this attempt.
    if issuer.is_empty() || !bool::from(issuer.as_bytes().ct_eq(expected.issuer.as_bytes())) {
        return Err(AuthError::InvalidClaims);
    }

    Ok(VerifiedIdToken {
        subject: subject.to_owned(),
        issuer: issuer.to_owned(),
        audience: expected.audience.to_owned(),
        nonce: nonce.to_owned(),
        email: claims
            .get("email")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .map(str::to_owned),
        email_verified: parse_email_verified(claims.get("email_verified")),
    })
}

/// Strict `email_verified` parsing. Google sends a boolean, Apple sends the string `"true"`.
/// Everything else (including a missing claim) is unverified.
fn parse_email_verified(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(verified)) => *verified,
        Some(serde_json::Value::String(text)) => text.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Verifies an ID token against a raw JWKS document, so callers need no `jsonwebtoken` dependency.
///
/// # Errors
/// Returns a generic [`AuthError`] for an unparsable JWKS or any token failure.
pub fn verify_id_token_json(
    raw_token: &str,
    jwks_json: &str,
    expected: IdTokenVerification<'_>,
) -> Result<VerifiedIdToken, AuthError> {
    let jwks: JwkSet = serde_json::from_str(jwks_json).map_err(|_| AuthError::InvalidKey)?;
    verify_id_token(raw_token, &jwks, expected)
}

/// Mints the short-lived Apple `client_secret` JWT (ES256) used at the token endpoint.
///
/// # Errors
/// Returns [`AuthError::InvalidKey`] when the PEM cannot be used for ES256 signing.
pub fn apple_client_secret_jwt(
    team_id: &str,
    client_id: &str,
    key_id: &str,
    private_key_pem: &str,
) -> Result<String, AuthError> {
    #[derive(Serialize)]
    struct AppleClaims<'a> {
        iss: &'a str,
        iat: i64,
        exp: i64,
        aud: &'a str,
        sub: &'a str,
    }

    let key = jsonwebtoken::EncodingKey::from_ec_pem(private_key_pem.as_bytes())
        .map_err(|_| AuthError::InvalidKey)?;
    let mut header = jsonwebtoken::Header::new(Algorithm::ES256);
    header.kid = Some(key_id.to_owned());
    let now = Utc::now().timestamp();
    let claims = AppleClaims {
        iss: team_id,
        iat: now,
        exp: now.saturating_add(300),
        aud: "https://appleid.apple.com",
        sub: client_id,
    };
    jsonwebtoken::encode(&header, &claims, &key).map_err(|_| AuthError::InvalidKey)
}

fn check_audience(claims: &serde_json::Value, expected_audience: &str) -> Result<(), AuthError> {
    let aud = claims.get("aud").ok_or(AuthError::InvalidClaims)?;
    let audience_count = match aud {
        serde_json::Value::String(value) => {
            if !value.eq(expected_audience) {
                return Err(AuthError::InvalidClaims);
            }
            1
        }
        serde_json::Value::Array(values) => {
            let contains = values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .any(|value| value == expected_audience);
            if !contains {
                return Err(AuthError::InvalidClaims);
            }
            values.len()
        }
        _ => return Err(AuthError::InvalidClaims),
    };
    match claims.get("azp").and_then(serde_json::Value::as_str) {
        Some(azp) if azp == expected_audience => {}
        Some(_) => return Err(AuthError::InvalidClaims),
        None if audience_count > 1 => return Err(AuthError::InvalidClaims),
        None => {}
    }
    Ok(())
}

/// Generates the random token placed in a DNS TXT record to prove domain ownership.
///
/// The `rantai-verify=` prefix matches tokens already stored by earlier releases, so a provider
/// created before this migration still verifies with the same comparison.
#[must_use]
pub fn generate_dns_txt_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    format!("rantai-verify={}", URL_SAFE_NO_PAD.encode(bytes))
}

/// Constant-time comparison of a pending DNS token against the TXT records for a domain.
#[must_use]
pub fn dns_txt_record_matches(expected: &str, txt_records: &[String]) -> bool {
    if expected.is_empty() {
        return false;
    }
    txt_records.iter().any(|record| {
        let candidate = record.trim();
        !candidate.is_empty() && bool::from(candidate.as_bytes().ct_eq(expected.as_bytes()))
    })
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use jsonwebtoken::{EncodingKey, Header};
    use serde_json::json;

    use super::*;

    const PRIVATE_KEY: &[u8] = include_bytes!("../tests/it/fixtures/oidc_test_rsa_private.pem");
    const JWKS: &str = include_str!("../tests/it/fixtures/oidc_test_jwks.json");
    const EC_PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgi4GuQVckuqyDRL+9\n\
yk1W7Wb+6QhJwl3yz65f5bM62duhRANCAARs4PFA0PGqcl+/aTvo2aKj7PMFjESy\n\
oQ3dhTvoRVcYoHYanbNCwF2AQu+uNW8nElJKhx9qOrAB/jqip+kYS9/A\n\
-----END PRIVATE KEY-----\n";

    fn jwks() -> Result<JwkSet, Box<dyn std::error::Error>> {
        Ok(serde_json::from_str(JWKS)?)
    }

    fn signed_token(
        alg: Algorithm,
        claims: serde_json::Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut header = Header::new(alg);
        header.kid = Some("m1-test-key".to_owned());
        let key = match alg {
            Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512 => {
                EncodingKey::from_secret(b"test-hmac-secret")
            }
            _ => EncodingKey::from_rsa_pem(PRIVATE_KEY)?,
        };
        Ok(jsonwebtoken::encode(&header, &claims, &key)?)
    }

    fn claims(nonce: &str, issuer: &str, audience: serde_json::Value) -> serde_json::Value {
        let now = Utc::now().timestamp();
        json!({
            "sub": "user-oidc-1",
            "iss": issuer,
            "aud": audience,
            "nonce": nonce,
            "exp": now + 300,
            "iat": now,
            "nbf": now - 5,
        })
    }

    fn with_claim(
        mut base: serde_json::Value,
        key: &str,
        value: serde_json::Value,
    ) -> serde_json::Value {
        if let Some(map) = base.as_object_mut() {
            map.insert(key.to_owned(), value);
        }
        base
    }

    fn expected() -> IdTokenVerification<'static> {
        IdTokenVerification {
            issuer: "https://idp.rantai.ai",
            audience: "rantai-web",
            nonce: "nonce-abc123",
        }
    }

    #[test]
    fn valid_rs256_token_is_verified() -> Result<(), Box<dyn std::error::Error>> {
        let token = signed_token(
            Algorithm::RS256,
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
        )?;
        let verified = verify_id_token(&token, &jwks()?, expected())?;
        assert_eq!(verified.subject, "user-oidc-1");
        assert_eq!(verified.nonce, "nonce-abc123");
        assert_eq!(verified.audience, "rantai-web");
        Ok(())
    }

    #[test]
    fn hs256_and_none_are_rejected_before_key_selection() -> Result<(), Box<dyn std::error::Error>>
    {
        let hs = signed_token(
            Algorithm::HS256,
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
        )?;
        assert!(matches!(
            verify_id_token(&hs, &jwks()?, expected()),
            Err(AuthError::InvalidAlgorithm)
        ));
        let none = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"m1-test-key"}"#),
            URL_SAFE_NO_PAD.encode(
                claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")).to_string()
            )
        );
        assert!(verify_id_token(&none, &jwks()?, expected()).is_err());
        Ok(())
    }

    #[test]
    fn wrong_nonce_issuer_or_audience_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let cases = [
            claims("wrong-nonce", "https://idp.rantai.ai", json!("rantai-web")),
            claims("nonce-abc123", "https://evil.example", json!("rantai-web")),
            claims(
                "nonce-abc123",
                "https://idp.rantai.ai",
                json!("other-client"),
            ),
        ];
        for claim_set in cases {
            let token = signed_token(Algorithm::RS256, claim_set)?;
            assert!(verify_id_token(&token, &jwks()?, expected()).is_err());
        }
        Ok(())
    }

    #[test]
    fn azp_is_bound_to_client_and_multi_audience_requires_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let single_audience = claims(
            "nonce-abc123",
            "https://idp.rantai.ai",
            json!(["rantai-web"]),
        );
        let token = signed_token(Algorithm::RS256, single_audience)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_ok());

        let multi_audience = claims(
            "nonce-abc123",
            "https://idp.rantai.ai",
            json!(["rantai-web", "second-client"]),
        );
        let token = signed_token(Algorithm::RS256, multi_audience)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_err());

        let with_azp = with_claim(
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
            "azp",
            json!("rantai-web"),
        );
        let token = signed_token(Algorithm::RS256, with_azp)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_ok());

        let wrong_azp = with_claim(
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
            "azp",
            json!("other-client"),
        );
        let token = signed_token(Algorithm::RS256, wrong_azp)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_err());
        Ok(())
    }

    #[test]
    fn expired_token_is_rejected_outside_leeway() -> Result<(), Box<dyn std::error::Error>> {
        let now = Utc::now().timestamp();
        let expired = with_claim(
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
            "exp",
            json!(now - Duration::seconds(LEEWAY_SECONDS + 10).num_seconds()),
        );
        let token = signed_token(Algorithm::RS256, expired)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_err());
        Ok(())
    }

    #[test]
    fn future_iat_is_rejected_outside_leeway() -> Result<(), Box<dyn std::error::Error>> {
        let now = Utc::now().timestamp();
        let future = with_claim(
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
            "iat",
            json!(now + Duration::seconds(LEEWAY_SECONDS + 10).num_seconds()),
        );
        let token = signed_token(Algorithm::RS256, future)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_err());
        Ok(())
    }

    #[test]
    fn email_claims_are_optional_and_email_verified_is_strict()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web"));

        let without = signed_token(Algorithm::RS256, base.clone())?;
        let verified = verify_id_token(&without, &jwks()?, expected())?;
        assert_eq!(verified.email, None);
        assert!(!verified.email_verified);

        let google = with_claim(
            with_claim(base.clone(), "email", json!("User@Example.test")),
            "email_verified",
            json!(true),
        );
        let verified = verify_id_token(
            &signed_token(Algorithm::RS256, google)?,
            &jwks()?,
            expected(),
        )?;
        assert_eq!(verified.email.as_deref(), Some("User@Example.test"));
        assert!(verified.email_verified);

        let apple = with_claim(
            with_claim(
                base.clone(),
                "email",
                json!("relay@privaterelay.appleid.com"),
            ),
            "email_verified",
            json!("true"),
        );
        let verified = verify_id_token(
            &signed_token(Algorithm::RS256, apple)?,
            &jwks()?,
            expected(),
        )?;
        assert!(verified.email_verified);

        for value in [json!("false"), json!(false), json!("TRUEISH"), json!(1)] {
            let token = with_claim(
                with_claim(base.clone(), "email", json!("x@example.test")),
                "email_verified",
                value,
            );
            let verified = verify_id_token(
                &signed_token(Algorithm::RS256, token)?,
                &jwks()?,
                expected(),
            )?;
            assert!(!verified.email_verified);
        }
        Ok(())
    }

    #[test]
    fn missing_issuer_is_rejected_even_when_everything_else_matches()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut missing = claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web"));
        if let Some(map) = missing.as_object_mut() {
            map.remove("iss");
        }
        let token = signed_token(Algorithm::RS256, missing)?;
        assert!(verify_id_token(&token, &jwks()?, expected()).is_err());
        Ok(())
    }

    #[test]
    fn raw_jwks_entry_point_matches_the_typed_one() -> Result<(), Box<dyn std::error::Error>> {
        let token = signed_token(
            Algorithm::RS256,
            claims("nonce-abc123", "https://idp.rantai.ai", json!("rantai-web")),
        )?;
        let verified = verify_id_token_json(&token, JWKS, expected())?;
        assert_eq!(verified.subject, "user-oidc-1");
        assert!(verify_id_token_json(&token, "not-json", expected()).is_err());
        Ok(())
    }

    #[test]
    fn apple_client_secret_is_a_short_lived_es256_jwt() -> Result<(), Box<dyn std::error::Error>> {
        let token =
            apple_client_secret_jwt("TEAMID1234", "ai.rantai.web", "KEYID12345", EC_PRIVATE_KEY)?;
        let header = decode_header(&token)?;
        assert_eq!(header.alg, Algorithm::ES256);
        assert_eq!(header.kid.as_deref(), Some("KEYID12345"));
        assert_eq!(token.split('.').count(), 3);
        assert!(matches!(
            apple_client_secret_jwt("TEAMID1234", "ai.rantai.web", "KEYID12345", "not-a-pem"),
            Err(AuthError::InvalidKey)
        ));
        Ok(())
    }

    #[test]
    fn dns_txt_tokens_are_random_and_constant_time_compared() {
        let first = generate_dns_txt_token();
        let second = generate_dns_txt_token();
        assert_ne!(first, second);
        assert!(dns_txt_record_matches(
            &first,
            &["other".to_owned(), first.clone()]
        ));
        assert!(dns_txt_record_matches(&first, &[format!(" {first} ")]));
        assert!(!dns_txt_record_matches(&first, &[format!("{first}-extra")]));
        assert!(!dns_txt_record_matches("", &["".to_owned()]));
    }
}
