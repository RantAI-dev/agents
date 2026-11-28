//! WebAuthn / Passkey client-data verifier. Pure zero-I/O.

use agents_kernel::FieldError;
use subtle::ConstantTimeEq;

use super::invalid;

// ---------------------------------------------------------------------------
// WebAuthn / Passkey client-data verifier.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasskeyCeremony {
    Registration,
    Authentication,
}

impl PasskeyCeremony {
    #[must_use]
    pub const fn client_data_type(self) -> &'static str {
        match self {
            Self::Registration => "webauthn.create",
            Self::Authentication => "webauthn.get",
        }
    }
}

pub struct PasskeyVerificationInput<'a> {
    pub client_data_type: &'a str,
    pub challenge: &'a str,
    pub expected_challenge: &'a str,
    pub origin: &'a str,
    pub allowed_origins: &'a [&'a str],
    pub cross_origin: bool,
    pub ceremony: PasskeyCeremony,
}

/// Verifies the WebAuthn client data only. The relying party must still verify the authenticator
/// signature over `clientDataJSON` and the RP ID hash before creating a session.
pub fn verify_passkey_client_data(
    input: PasskeyVerificationInput<'_>,
) -> Result<PasskeyCeremony, FieldError> {
    if input.cross_origin {
        return Err(invalid(
            "crossOrigin",
            "passkey_cross_origin",
            "Cross-origin WebAuthn client data is not trusted.",
        ));
    }
    if input.client_data_type != input.ceremony.client_data_type() {
        return Err(invalid(
            "type",
            "passkey_type_mismatch",
            "The WebAuthn ceremony type does not match the requested operation.",
        ));
    }
    if input.challenge.is_empty() || input.expected_challenge.is_empty() {
        return Err(invalid(
            "challenge",
            "passkey_challenge_missing",
            "A WebAuthn challenge must not be empty.",
        ));
    }
    if !bool::from(
        input
            .challenge
            .as_bytes()
            .ct_eq(input.expected_challenge.as_bytes()),
    ) {
        return Err(invalid(
            "challenge",
            "passkey_challenge_mismatch",
            "The WebAuthn challenge does not match the issued challenge.",
        ));
    }
    if input.origin.is_empty() || !input.allowed_origins.contains(&input.origin) {
        return Err(invalid(
            "origin",
            "passkey_origin_mismatch",
            "The WebAuthn origin is not an allowed origin.",
        ));
    }
    Ok(input.ceremony)
}
