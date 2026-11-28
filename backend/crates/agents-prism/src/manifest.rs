//! Immutable, content-addressed version manifests for Prism artifacts.
//!
//! Only metadata is stored in the manifest: the bytes live in S3 under a key
//! that is always prefixed by the tenant (blueprint §7.6 cell portability).

use std::collections::BTreeSet;

use agents_kernel::{PrismId, TenantId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use crate::{PrismError, PrismKind};

/// One file referenced by a version manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestFileEntry {
    pub path: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
}

/// An immutable description of one Prism version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismVersionManifest {
    pub prism_id: PrismId,
    pub tenant_id: TenantId,
    pub version: u32,
    pub kind: PrismKind,
    pub entry_file: String,
    pub files: Vec<ManifestFileEntry>,
    pub content_sha256: String,
}

impl PrismVersionManifest {
    /// Canonical S3 key for this manifest. The tenant prefix is part of the
    /// day-1 portability contract, so it is derived here and nowhere else.
    #[must_use]
    pub fn s3_object_key(&self) -> String {
        manifest_object_key(self.tenant_id, self.prism_id, self.version)
    }
}

/// Builds the canonical tenant-prefixed object key for a manifest.
#[must_use]
pub fn manifest_object_key(tenant_id: TenantId, prism_id: PrismId, version: u32) -> String {
    format!("{tenant_id}/prisms/{prism_id}/v{version}/manifest.json")
}

/// Validates, orders, and fingerprints the file set of a Prism version.
///
/// The aggregate digest is independent of the caller's file ordering: entries
/// are sorted by path and fed into SHA-256 with length-prefixed fields so no
/// two distinct file sets can produce the same byte stream.
pub fn build_manifest(
    prism_id: PrismId,
    tenant_id: TenantId,
    version: u32,
    kind: PrismKind,
    entry_file: String,
    files: Vec<ManifestFileEntry>,
) -> Result<PrismVersionManifest, PrismError> {
    validate_relative_path(&entry_file)?;

    let mut sorted = files;
    sorted.sort_by(|left, right| left.path.cmp(&right.path));

    let mut seen = BTreeSet::new();
    let mut digest = Sha256::new();
    for entry in &sorted {
        validate_relative_path(&entry.path)?;
        if !seen.insert(entry.path.as_str()) {
            return Err(PrismError::DuplicatePath(entry.path.clone()));
        }
        feed_field(&mut digest, &entry.path);
        feed_field(&mut digest, &entry.content_type);
        digest.update(entry.size_bytes.to_be_bytes());
        feed_field(&mut digest, &entry.sha256_hex);
    }

    let content_sha256 = hex::encode(digest.finalize());
    Ok(PrismVersionManifest {
        prism_id,
        tenant_id,
        version,
        kind,
        entry_file,
        files: sorted,
        content_sha256,
    })
}

/// Length-prefixed framing removes ambiguity between adjacent field values.
fn feed_field(digest: &mut Sha256, value: &str) {
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value.as_bytes());
}

fn validate_relative_path(path: &str) -> Result<(), PrismError> {
    let invalid = path.is_empty()
        || path.starts_with('/')
        || path.contains('\0')
        // A backslash is a separator on Windows hosts and must not smuggle a traversal.
        || path.contains('\\')
        || path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..");
    if invalid {
        return Err(PrismError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant() -> TenantId {
        TenantId::new()
    }

    fn prism() -> PrismId {
        PrismId::new()
    }

    fn file(path: &str, hash: &str) -> ManifestFileEntry {
        ManifestFileEntry {
            path: path.to_owned(),
            content_type: "text/html".to_owned(),
            size_bytes: 12,
            sha256_hex: hash.to_owned(),
        }
    }

    fn build(files: Vec<ManifestFileEntry>) -> Result<PrismVersionManifest, PrismError> {
        build_manifest(
            prism(),
            tenant(),
            7,
            PrismKind::Html,
            "index.html".to_owned(),
            files,
        )
    }

    // The workspace denies panic!/unwrap!, so tests assert the precondition and
    // use a let-else to obtain the value on the impossible failure path.
    fn valid(result: Result<PrismVersionManifest, PrismError>) -> Option<PrismVersionManifest> {
        assert!(result.is_ok(), "manifest build should succeed: {result:?}");
        result.ok()
    }

    #[test]
    fn manifest_carries_a_tenant_prefixed_s3_key() {
        let tenant_id = tenant();
        let prism_id = prism();
        let Some(manifest) = valid(build_manifest(
            prism_id,
            tenant_id,
            3,
            PrismKind::React,
            "index.html".to_owned(),
            vec![file("index.html", "abc")],
        )) else {
            return;
        };

        let expected = format!("{tenant_id}/prisms/{prism_id}/v3/manifest.json");
        assert_eq!(manifest.s3_object_key(), expected);
        assert_eq!(manifest_object_key(tenant_id, prism_id, 3), expected);
        assert_eq!(manifest.prism_id, prism_id);
        assert_eq!(manifest.tenant_id, tenant_id);
        assert_eq!(manifest.version, 3);
        assert_eq!(manifest.kind, PrismKind::React);
    }

    #[test]
    fn path_traversal_and_absolute_paths_are_rejected() {
        for bad in [
            "../etc/passwd",
            "a/../../b.html",
            "/etc/passwd",
            "index.html\0.txt",
            "dir\\..\\secret.html",
            "./index.html",
            "dir//index.html",
            "",
        ] {
            let err = build(vec![file(bad, "abc")]);
            assert_eq!(
                err,
                Err(PrismError::InvalidPath(bad.to_owned())),
                "path {bad:?}"
            );
        }
    }

    #[test]
    fn an_invalid_entry_file_path_is_rejected() {
        let err = build_manifest(
            prism(),
            tenant(),
            1,
            PrismKind::Html,
            "../escape.html".to_owned(),
            vec![file("index.html", "abc")],
        );
        assert_eq!(
            err,
            Err(PrismError::InvalidPath("../escape.html".to_owned()))
        );
    }

    #[test]
    fn duplicate_paths_are_rejected() {
        let err = build(vec![file("index.html", "a"), file("index.html", "b")]);
        assert_eq!(err, Err(PrismError::DuplicatePath("index.html".to_owned())));
    }

    #[test]
    fn the_aggregate_digest_is_order_independent_and_content_sensitive() {
        let Some(first) = valid(build(vec![
            file("a.html", "hash-a"),
            file("b.css", "hash-b"),
        ])) else {
            return;
        };
        let Some(second) = valid(build(vec![
            file("b.css", "hash-b"),
            file("a.html", "hash-a"),
        ])) else {
            return;
        };

        assert_eq!(first.content_sha256, second.content_sha256);
        assert_eq!(first.content_sha256.len(), 64);
        assert_eq!(first.files.first().map(|f| f.path.as_str()), Some("a.html"));

        let Some(changed) = valid(build(vec![
            file("a.html", "hash-changed"),
            file("b.css", "hash-b"),
        ])) else {
            return;
        };
        assert_ne!(first.content_sha256, changed.content_sha256);
    }

    #[test]
    fn length_framing_distinguishes_ambiguous_field_boundaries() {
        let Some(left) = valid(build(vec![file("ab", "c")])) else {
            return;
        };
        let Some(right) = valid(build(vec![file("a", "bc")])) else {
            return;
        };
        assert_ne!(left.content_sha256, right.content_sha256);
    }

    #[test]
    fn manifest_json_uses_camel_case_and_rejects_unknown_fields() {
        let Some(manifest) = valid(build(vec![file("index.html", "abc")])) else {
            return;
        };
        let json = serde_json::to_value(&manifest).unwrap_or_default();
        assert!(json.get("prismId").is_some());
        assert!(json.get("tenantId").is_some());
        assert!(json.get("contentSha256").is_some());
        assert!(json.get("sizeBytes").is_none());

        let altered = json
            .get("files")
            .and_then(|files| files.get(0))
            .cloned()
            .unwrap_or_default();
        let mut with_extra = altered.as_object().cloned().unwrap_or_default();
        with_extra.insert("unexpected".to_owned(), serde_json::json!(true));
        let result =
            serde_json::from_value::<ManifestFileEntry>(serde_json::Value::Object(with_extra));
        assert!(result.is_err(), "deny_unknown_fields must hold");
    }
}
