//! Signed air-gapped image bundle verification (blueprint §4.2, §7.7).
//!
//! Every tarball is SHA-256 checked against the manifest before `docker load`. Missing,
//! malformed, duplicated or tampered entries fail closed.

use std::collections::{HashMap, HashSet};
use std::path::Component;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::InstallerError;

pub const SHA256_HEX_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleImage {
    /// Image identifier, e.g. `agents-server`, `redis`, `postgres`.
    pub name: String,
    /// Lowercase hex SHA-256 of the tarball (without a `sha256:` prefix).
    pub digest_sha256: String,
    /// Tarball path relative to the bundle directory.
    pub tarball_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AirgappedBundleManifest {
    pub version: String,
    pub images: Vec<BundleImage>,
}

/// Reject absolute paths and `..` traversal in manifest-supplied tarball names.
pub fn is_safe_tarball_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && !std::path::Path::new(trimmed).is_absolute()
        && std::path::Path::new(trimmed)
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Fail closed unless every manifest entry has a matching, untampered tarball hash.
pub fn verify_bundle_checksums(
    manifest: &AirgappedBundleManifest,
    actual_hashes: &HashMap<String, String>,
) -> Result<(), InstallerError> {
    if manifest.version.trim().is_empty() {
        return Err(InstallerError::Bundle(
            "bundle manifest version must not be empty".to_owned(),
        ));
    }
    if manifest.images.is_empty() {
        return Err(InstallerError::Bundle(
            "bundle manifest contains no images".to_owned(),
        ));
    }

    let mut seen = HashSet::with_capacity(manifest.images.len());
    for image in &manifest.images {
        let tarball = image.tarball_file.trim();
        if !is_safe_tarball_name(tarball) {
            return Err(InstallerError::Bundle(format!(
                "unsafe tarball path '{}' for image '{}'",
                image.tarball_file, image.name
            )));
        }
        if !seen.insert(tarball.to_owned()) {
            return Err(InstallerError::Bundle(format!(
                "duplicate tarball '{tarball}' in bundle manifest"
            )));
        }

        let expected = image.digest_sha256.trim();
        let digest_valid = expected.len() == SHA256_HEX_LEN
            && expected.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !digest_valid {
            return Err(InstallerError::Bundle(format!(
                "image '{}' has an invalid sha256 digest (expected {SHA256_HEX_LEN} hex characters)",
                image.name
            )));
        }

        let actual = actual_hashes.get(tarball).ok_or_else(|| {
            InstallerError::Bundle(format!(
                "missing tarball '{tarball}' for image '{}'",
                image.name
            ))
        })?;
        if !actual.trim().eq_ignore_ascii_case(expected) {
            return Err(InstallerError::Bundle(format!(
                "checksum mismatch for tarball '{tarball}' (image '{}'): expected {expected}, got {actual}",
                image.name
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> AirgappedBundleManifest {
        AirgappedBundleManifest {
            version: "2.0.0".to_owned(),
            images: vec![
                BundleImage {
                    name: "agents-server".to_owned(),
                    digest_sha256: "a".repeat(SHA256_HEX_LEN),
                    tarball_file: "agents-server.tar".to_owned(),
                },
                BundleImage {
                    name: "redis".to_owned(),
                    digest_sha256: "b".repeat(SHA256_HEX_LEN),
                    tarball_file: "images/redis.tar".to_owned(),
                },
            ],
        }
    }

    fn hashes() -> HashMap<String, String> {
        HashMap::from([
            ("agents-server.tar".to_owned(), "A".repeat(SHA256_HEX_LEN)),
            ("images/redis.tar".to_owned(), "b".repeat(SHA256_HEX_LEN)),
        ])
    }

    fn failure(
        manifest: &AirgappedBundleManifest,
        hashes: &HashMap<String, String>,
    ) -> InstallerError {
        match verify_bundle_checksums(manifest, hashes) {
            Ok(()) => InstallerError::Bundle("verification unexpectedly succeeded".to_owned()),
            Err(error) => error,
        }
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn verifies_every_tarball_case_insensitively() {
        assert!(verify_bundle_checksums(&bundle(), &hashes()).is_ok());
    }

    #[test]
    fn missing_tarball_fails_closed() {
        let mut actual = hashes();
        actual.remove("images/redis.tar");
        assert!(
            failure(&bundle(), &actual)
                .to_string()
                .contains("missing tarball")
        );
    }

    #[test]
    fn tampered_tarball_fails_closed() {
        let mut actual = hashes();
        actual.insert("agents-server.tar".to_owned(), "c".repeat(SHA256_HEX_LEN));
        assert!(
            failure(&bundle(), &actual)
                .to_string()
                .contains("checksum mismatch")
        );
    }

    #[test]
    fn empty_manifest_fails_closed() {
        let empty = AirgappedBundleManifest {
            version: "2.0.0".to_owned(),
            images: Vec::new(),
        };
        assert!(failure(&empty, &hashes()).to_string().contains("no images"));
    }

    #[test]
    fn empty_version_fails_closed() {
        let mut manifest = bundle();
        manifest.version = String::new();
        assert!(
            failure(&manifest, &hashes())
                .to_string()
                .contains("version")
        );
    }

    #[test]
    fn malformed_digest_fails_closed() {
        let mut manifest = bundle();
        if let Some(first) = manifest.images.first_mut() {
            first.digest_sha256 = "xyz".to_owned();
        }
        assert!(
            failure(&manifest, &hashes())
                .to_string()
                .contains("invalid sha256 digest")
        );
    }

    #[test]
    fn duplicate_tarball_fails_closed() {
        let mut manifest = bundle();
        if let Some(first) = manifest.images.first().cloned() {
            manifest.images.push(first);
        }
        assert!(
            failure(&manifest, &hashes())
                .to_string()
                .contains("duplicate tarball")
        );
    }

    #[test]
    fn unsafe_tarball_path_fails_closed() {
        assert!(!is_safe_tarball_name("../../etc/passwd"));
        assert!(!is_safe_tarball_name("/absolute/image.tar"));
        assert!(is_safe_tarball_name("images/redis.tar"));

        let mut manifest = bundle();
        if let Some(first) = manifest.images.first_mut() {
            first.tarball_file = "../escape.tar".to_owned();
        }
        assert!(
            failure(&manifest, &hashes())
                .to_string()
                .contains("unsafe tarball path")
        );
    }

    #[test]
    fn manifest_json_round_trip() -> Result<(), serde_json::Error> {
        let manifest = bundle();
        let json = serde_json::to_string(&manifest)?;
        assert!(json.contains("\"digestSha256\""));
        let decoded: AirgappedBundleManifest = serde_json::from_str(&json)?;
        assert_eq!(decoded, manifest);
        Ok(())
    }
}
