//! Verifies the persisted build identity of a Motion version for export admission, load,
//! publication and delivery (re-audit N09).
//!
//! A saved artifact is authoritative. A non-ready artifact row is an explicit unavailable build
//! and never falls back to the running engine. Only a fresh source-only version with no artifact
//! row and no normalized media may use the current engine identity.

use std::collections::BTreeMap;

use agents_motion::schema::Scene;
use agents_prism::{motion_build_key, motion_media_manifest_sha256, scene_build_key};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportArtifactRow {
    pub state: String,
    pub source_sha256: String,
    pub font_manifest_hash: String,
    pub normalized_media_sha256: Option<String>,
    pub build_key: Option<String>,
    pub engine_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExportIdentity {
    pub build_key: String,
    pub engine_fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportIdentityError {
    Unavailable,
}

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Resolves the export identity from the persisted artifact row, rejecting any build that cannot
/// be verified against the immutable source, media hashes, fonts and saved engine.
///
/// # Errors
/// Returns [`ExportIdentityError::Unavailable`] when the saved build is missing, not ready,
/// inconsistent with its stored inputs, or when a non-source version has no saved artifact.
pub fn resolve_saved_export_identity(
    artifact: Option<&ExportArtifactRow>,
    manifest_sha256: &str,
    body: &str,
    scene: &Scene,
    still_hashes: &BTreeMap<String, String>,
    design_snapshot: Option<&Value>,
) -> Result<ResolvedExportIdentity, ExportIdentityError> {
    if !is_lower_hex_sha256(manifest_sha256) {
        return Err(ExportIdentityError::Unavailable);
    }
    match artifact {
        Some(row) => {
            if row.state != "ready" {
                return Err(ExportIdentityError::Unavailable);
            }
            if row.source_sha256 != manifest_sha256 || row.engine_fingerprint.trim().is_empty() {
                return Err(ExportIdentityError::Unavailable);
            }
            let saved_build = row
                .build_key
                .as_deref()
                .filter(|value| is_lower_hex_sha256(value))
                .ok_or(ExportIdentityError::Unavailable)?;
            let media_manifest = motion_media_manifest_sha256(still_hashes);
            if let Some(media) = row.normalized_media_sha256.as_deref()
                && media != media_manifest
            {
                return Err(ExportIdentityError::Unavailable);
            }
            // Legacy rows predating 0076 added empty font and media metadata. Recover only when
            // the stored build key verifies against the current packaged font and derived media;
            // otherwise the historical build is explicitly unavailable.
            let font_manifest = if row.font_manifest_hash.is_empty() {
                agents_motion::font_manifest_hash()
            } else {
                row.font_manifest_hash.clone()
            };
            let recomputed = motion_build_key(
                body.as_bytes(),
                &scene.assets,
                still_hashes,
                &font_manifest,
                &agents_prism::motion_design_revision(design_snapshot),
                &row.engine_fingerprint,
            );
            if recomputed != saved_build {
                return Err(ExportIdentityError::Unavailable);
            }
            Ok(ResolvedExportIdentity {
                build_key: saved_build.to_owned(),
                engine_fingerprint: row.engine_fingerprint.clone(),
            })
        }
        None => {
            if !scene.assets.is_empty() || !still_hashes.is_empty() {
                return Err(ExportIdentityError::Unavailable);
            }
            Ok(ResolvedExportIdentity {
                build_key: scene_build_key(scene, body.as_bytes(), still_hashes, design_snapshot),
                engine_fingerprint: agents_motion::ENGINE_FINGERPRINT.to_owned(),
            })
        }
    }
}
