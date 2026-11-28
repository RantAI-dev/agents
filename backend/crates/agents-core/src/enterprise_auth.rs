//! Pure zero-I/O enterprise identity guards: SAML structural anti-XSW verification, WebAuthn
//! client-data verification, and SCIM 2.0 offboarding decisions.
//!
//! The SAML verifier is a *structural* guard: it rejects document shapes that let a signature be
//! wrapped around an attacker-controlled assertion. Cryptographic signature verification and
//! credential storage stay in `agents-auth`, which owns the IdP keys and the relying-party ID.
//! Nothing here performs I/O, uses randomness, or trusts caller-supplied strings as log output.

mod passkey;
mod saml;
mod scim;

pub use passkey::{PasskeyCeremony, PasskeyVerificationInput, verify_passkey_client_data};
pub use saml::{SamlVerificationInput, VerifiedSamlSubject, validate_saml_envelope};
pub use scim::{ScimAction, ScimPatchRequest, validate_scim_patch};

use agents_kernel::FieldError;

fn invalid(field: &'static str, code: &'static str, message: &'static str) -> FieldError {
    FieldError::new(field, code, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    use agents_kernel::TenantId;
    use chrono::{DateTime, Utc};
    use std::collections::BTreeMap;

    const ISSUER: &str = "https://idp.corp.example";
    const AUDIENCE: &str = "https://app.rantai.ai";
    const SIGNATURE: &str = r##"<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#"><ds:SignedInfo><ds:Reference URI="#_a1"/></ds:SignedInfo></ds:Signature>"##;

    fn instant(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(|_| DateTime::<Utc>::MIN_UTC)
    }

    fn noon() -> DateTime<Utc> {
        instant("2026-01-01T12:00:00Z")
    }

    fn valid_envelope() -> String {
        format!(
            r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_r1" Version="2.0">
  <saml:Issuer>{ISSUER}</saml:Issuer>
  <samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>
  <saml:Assertion ID="_a1" Version="2.0">
    <saml:Issuer>{ISSUER}</saml:Issuer>
    {SIGNATURE}
    <saml:Subject><saml:NameID>admin@corp.example</saml:NameID></saml:Subject>
    <saml:Conditions NotBefore="2026-01-01T00:00:00Z" NotOnOrAfter="2026-01-02T00:00:00Z">
      <saml:AudienceRestriction><saml:Audience>{AUDIENCE}</saml:Audience></saml:AudienceRestriction>
    </saml:Conditions>
    <saml:AttributeStatement>
      <saml:Attribute Name="department"><saml:AttributeValue>engineering</saml:AttributeValue></saml:Attribute>
    </saml:AttributeStatement>
  </saml:Assertion>
</samlp:Response>"#
        )
    }

    fn verify(envelope: &str, now: DateTime<Utc>) -> Result<VerifiedSamlSubject, FieldError> {
        validate_saml_envelope(SamlVerificationInput {
            envelope,
            expected_issuer: ISSUER,
            expected_audience: AUDIENCE,
            now,
        })
    }

    fn error_code<T>(result: Result<T, FieldError>) -> Option<&'static str> {
        result.err().map(|error| error.code)
    }

    #[test]
    fn valid_envelope_is_accepted_with_normalized_subject() {
        let verified = match verify(&valid_envelope(), noon()) {
            Ok(subject) => subject,
            Err(error) => {
                assert_eq!(error.code, "none");
                VerifiedSamlSubject {
                    issuer: String::new(),
                    subject: String::new(),
                    attributes: BTreeMap::new(),
                }
            }
        };
        assert_eq!(verified.issuer, ISSUER);
        assert_eq!(verified.subject, "admin@corp.example");
        assert_eq!(
            verified.attributes.get("department").map(String::as_str),
            Some("engineering")
        );
    }

    #[test]
    fn rejects_doctype_and_entity_declarations() {
        let envelope = valid_envelope();
        let with_doctype = format!(
            "<!DOCTYPE samlp:Response [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]>\n{envelope}"
        );
        assert_eq!(
            error_code(verify(&with_doctype, noon())),
            Some("saml_dtd_forbidden")
        );
        let with_entity = format!("<!ENTITY xxe \"admin@evil.example\">\n{envelope}");
        assert_eq!(
            error_code(verify(&with_entity, noon())),
            Some("saml_dtd_forbidden")
        );
    }

    #[test]
    fn rejects_name_id_comment_splitting_attack() {
        let envelope = valid_envelope().replace("admin@corp.example", "admin<!-- -->@corp.example");
        assert_eq!(
            error_code(verify(&envelope, noon())),
            Some("saml_name_id_comment")
        );
    }

    #[test]
    fn rejects_duplicate_assertion_elements() {
        let envelope = valid_envelope().replace(
            "</samlp:Response>",
            r#"<saml:Assertion ID="_a2"><saml:Issuer>https://evil.example</saml:Issuer></saml:Assertion></samlp:Response>"#,
        );
        assert_eq!(
            error_code(verify(&envelope, noon())),
            Some("saml_assertion_count")
        );
    }

    #[test]
    fn rejects_duplicate_id_attribute_values() {
        let envelope = valid_envelope().replace("ID=\"_r1\"", "ID=\"_a1\"");
        assert_eq!(
            error_code(verify(&envelope, noon())),
            Some("saml_duplicate_id")
        );
    }

    #[test]
    fn rejects_assertion_wrapped_below_top_level() {
        let envelope = valid_envelope()
            .replace("<saml:Assertion ", "<samlp:Extensions><saml:Assertion ")
            .replace("</saml:Assertion>", "</saml:Assertion></samlp:Extensions>");
        assert_eq!(
            error_code(verify(&envelope, noon())),
            Some("saml_assertion_wrapped")
        );
    }

    #[test]
    fn rejects_detached_signature() {
        let envelope = valid_envelope().replace(SIGNATURE, "").replace(
            "<samlp:Status>",
            &format!("<samlp:Extensions>{SIGNATURE}</samlp:Extensions><samlp:Status>"),
        );
        assert_eq!(
            error_code(verify(&envelope, noon())),
            Some("saml_signature_detached")
        );
    }

    #[test]
    fn rejects_signature_reference_to_foreign_id() {
        let envelope = valid_envelope().replace("URI=\"#_a1\"", "URI=\"#_attacker\"");
        assert_eq!(
            error_code(verify(&envelope, noon())),
            Some("saml_reference_mismatch")
        );
    }

    #[test]
    fn rejects_wrong_issuer_and_audience() {
        let wrong_issuer = valid_envelope().replace(ISSUER, "https://evil.example");
        assert_eq!(
            error_code(verify(&wrong_issuer, noon())),
            Some("saml_issuer_mismatch")
        );
        let wrong_audience = valid_envelope().replace(AUDIENCE, "https://evil.example");
        assert_eq!(
            error_code(verify(&wrong_audience, noon())),
            Some("saml_audience_mismatch")
        );
    }

    #[test]
    fn rejects_expired_and_not_yet_valid_assertions() {
        let envelope = valid_envelope();
        assert_eq!(
            error_code(verify(&envelope, instant("2026-01-03T00:00:00Z"))),
            Some("saml_expired")
        );
        assert_eq!(
            error_code(verify(&envelope, instant("2025-12-30T00:00:00Z"))),
            Some("saml_not_yet_valid")
        );
    }

    #[test]
    fn accepts_assertion_within_clock_skew() {
        let envelope = valid_envelope().replace(
            "NotOnOrAfter=\"2026-01-02T00:00:00Z\"",
            "NotOnOrAfter=\"2026-01-01T12:00:30Z\"",
        );
        assert!(verify(&envelope, noon()).is_ok());
    }

    fn passkey_input<'a>(
        client_data_type: &'a str,
        challenge: &'a str,
        expected_challenge: &'a str,
        origin: &'a str,
        allowed_origins: &'a [&'a str],
        cross_origin: bool,
    ) -> PasskeyVerificationInput<'a> {
        PasskeyVerificationInput {
            client_data_type,
            challenge,
            expected_challenge,
            origin,
            allowed_origins,
            cross_origin,
            ceremony: PasskeyCeremony::Registration,
        }
    }

    #[test]
    fn accepts_valid_passkey_client_data() {
        let allowed = ["https://app.rantai.ai"];
        let result = verify_passkey_client_data(passkey_input(
            "webauthn.create",
            "Y2hhbGxlbmdlLTAxMjM0NTY3ODk",
            "Y2hhbGxlbmdlLTAxMjM0NTY3ODk",
            "https://app.rantai.ai",
            &allowed,
            false,
        ));
        assert_eq!(result.ok(), Some(PasskeyCeremony::Registration));
    }

    #[test]
    fn rejects_wrong_passkey_origin_challenge_type_and_cross_origin() {
        let allowed = ["https://app.rantai.ai"];
        assert_eq!(
            error_code(verify_passkey_client_data(passkey_input(
                "webauthn.create",
                "challenge",
                "challenge",
                "https://evil.example",
                &allowed,
                false,
            ))),
            Some("passkey_origin_mismatch")
        );
        assert_eq!(
            error_code(verify_passkey_client_data(passkey_input(
                "webauthn.create",
                "wrong-challenge",
                "expected-challenge",
                "https://app.rantai.ai",
                &allowed,
                false,
            ))),
            Some("passkey_challenge_mismatch")
        );
        assert_eq!(
            error_code(verify_passkey_client_data(passkey_input(
                "webauthn.get",
                "challenge",
                "challenge",
                "https://app.rantai.ai",
                &allowed,
                false,
            ))),
            Some("passkey_type_mismatch")
        );
        assert_eq!(
            error_code(verify_passkey_client_data(passkey_input(
                "webauthn.create",
                "challenge",
                "challenge",
                "https://app.rantai.ai",
                &allowed,
                true,
            ))),
            Some("passkey_cross_origin")
        );
    }

    fn scim_request<'a>(tenant: TenantId, body: &'a str) -> ScimPatchRequest<'a> {
        ScimPatchRequest {
            token_tenant_id: tenant,
            target_tenant_id: tenant,
            body,
        }
    }

    #[test]
    fn scim_active_false_triggers_full_offboarding() {
        let tenant = TenantId::default();
        let body = r#"{"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"active","value":false}]}"#;
        let action = match validate_scim_patch(scim_request(tenant, body)) {
            Ok(action) => action,
            Err(error) => {
                assert_eq!(error.code, "none");
                ScimAction::UpdateProfile
            }
        };
        assert_eq!(
            action,
            ScimAction::Offboard {
                bump_authz_epoch: true,
                revoke_sessions: true,
                revoke_push_devices: true,
                revoke_delegated_mcp: true,
            }
        );
    }

    #[test]
    fn scim_inline_active_false_also_triggers_offboarding() {
        let tenant = TenantId::default();
        let body =
            r#"{"Operations":[{"op":"replace","value":{"active":false,"externalId":"emp-42"}}]}"#;
        assert_eq!(
            validate_scim_patch(scim_request(tenant, body)).ok(),
            Some(ScimAction::Offboard {
                bump_authz_epoch: true,
                revoke_sessions: true,
                revoke_push_devices: true,
                revoke_delegated_mcp: true,
            })
        );
    }

    #[test]
    fn scim_profile_updates_do_not_offboard() {
        let tenant = TenantId::default();
        let body = r#"{"Operations":[{"op":"replace","path":"emails[type eq \"work\"].value","value":"new@corp.example"},{"op":"replace","path":"externalId","value":"emp-42"}]}"#;
        assert_eq!(
            validate_scim_patch(scim_request(tenant, body)).ok(),
            Some(ScimAction::UpdateProfile)
        );
    }

    #[test]
    fn scim_rejects_cross_tenant_patch() {
        let body = r#"{"Operations":[{"op":"replace","path":"active","value":false}]}"#;
        let request = ScimPatchRequest {
            token_tenant_id: TenantId::default(),
            target_tenant_id: TenantId::default(),
            body,
        };
        assert_eq!(
            error_code(validate_scim_patch(request)),
            Some("scim_cross_tenant_denied")
        );
    }

    #[test]
    fn scim_rejects_malformed_ambiguous_and_privilege_patches() {
        let tenant = TenantId::default();
        let non_boolean = r#"{"Operations":[{"op":"replace","path":"active","value":"false"}]}"#;
        assert_eq!(
            error_code(validate_scim_patch(scim_request(tenant, non_boolean))),
            Some("scim_active_not_boolean")
        );
        // Two operations on `active` are legal; the final value is false, so offboarding wins.
        let sequential_active = r#"{"Operations":[{"op":"replace","path":"active","value":true},{"op":"replace","path":"active","value":false}]}"#;
        assert_eq!(
            validate_scim_patch(scim_request(tenant, sequential_active)).ok(),
            Some(ScimAction::Offboard {
                bump_authz_epoch: true,
                revoke_sessions: true,
                revoke_push_devices: true,
                revoke_delegated_mcp: true,
            })
        );
        let duplicate_key =
            r#"{"Operations":[],"Operations":[{"op":"replace","path":"externalId","value":"x"}]}"#;
        assert_eq!(
            error_code(validate_scim_patch(scim_request(tenant, duplicate_key))),
            Some("scim_duplicate_key")
        );
        let malformed = r#"{"Operations":[{"op":"replace","path":"active","value":false}"#;
        assert_eq!(
            error_code(validate_scim_patch(scim_request(tenant, malformed))),
            Some("scim_invalid_json")
        );
        let privilege = r#"{"Operations":[{"op":"add","path":"entitlements","value":["admin"]}]}"#;
        assert_eq!(
            error_code(validate_scim_patch(scim_request(tenant, privilege))),
            Some("scim_path_not_allowed")
        );
    }
}
