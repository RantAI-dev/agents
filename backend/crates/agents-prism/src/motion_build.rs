//! Motion version build key and tenant-prefixed content-addressed artifact keys (§3, §7.5).

use std::collections::BTreeMap;

use agents_motion::schema::{Asset, Scene};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn feed(hasher: &mut Sha256, label: &str, value: &[u8]) {
    hasher.update(label.len().to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

/// SHA-256 over the scene bytes, ordered asset hashes, normalized still hashes, font manifest
/// hash, design revision and engine fingerprint. Stable for one immutable version's inputs.
#[must_use]
pub fn motion_build_key(
    scene_bytes: &[u8],
    assets: &[Asset],
    still_hashes: &BTreeMap<String, String>,
    font_manifest_hash: &str,
    design_revision: &str,
    engine_fingerprint: &str,
) -> String {
    let mut hasher = Sha256::new();
    feed(&mut hasher, "scene", scene_bytes);
    feed(&mut hasher, "assets", assets.len().to_string().as_bytes());
    for asset in assets {
        feed(&mut hasher, "asset.id", asset.id.as_bytes());
        feed(&mut hasher, "asset.hash", asset.hash.as_bytes());
        let still = still_hashes.get(&asset.id).map_or("", String::as_str);
        feed(&mut hasher, "asset.still", still.as_bytes());
    }
    feed(
        &mut hasher,
        "fontManifestHash",
        font_manifest_hash.as_bytes(),
    );
    feed(&mut hasher, "designRevision", design_revision.as_bytes());
    feed(
        &mut hasher,
        "engineFingerprint",
        engine_fingerprint.as_bytes(),
    );
    sha256_hex(hasher.finalize().as_slice())
}

/// SHA-256 over the ordered asset-id to normalized-still-hash manifest.
#[must_use]
pub fn motion_media_manifest_sha256(still_hashes: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (asset_id, sha) in still_hashes {
        feed(&mut hasher, "asset.id", asset_id.as_bytes());
        feed(&mut hasher, "asset.still", sha.as_bytes());
    }
    sha256_hex(hasher.finalize().as_slice())
}

/// Hash of the frozen design snapshot used as the version's design revision.
#[must_use]
pub fn motion_design_revision(design_snapshot: Option<&Value>) -> String {
    match design_snapshot {
        Some(value) => serde_json::to_vec(value)
            .map_or_else(|_| "design-none".to_owned(), |bytes| sha256_hex(&bytes)),
        None => "design-none".to_owned(),
    }
}

/// Computes the build key for a stored scene and its still hashes.
#[must_use]
pub fn scene_build_key(
    scene: &Scene,
    scene_bytes: &[u8],
    still_hashes: &BTreeMap<String, String>,
    design_snapshot: Option<&Value>,
) -> String {
    let design = motion_design_revision(design_snapshot);
    motion_build_key(
        scene_bytes,
        &scene.assets,
        still_hashes,
        &agents_motion::font_manifest_hash(),
        &design,
        agents_motion::ENGINE_FINGERPRINT,
    )
}

/// Tenant-prefixed content-addressed key for a normalized still PNG.
#[must_use]
pub fn motion_still_object_key(tenant_id: &str, sha256: &str) -> String {
    format!("tenants/{tenant_id}/motion/stills/{sha256}.png")
}

/// Tenant-prefixed content-addressed key for a version poster PNG.
#[must_use]
pub fn motion_poster_object_key(tenant_id: &str, sha256: &str) -> String {
    format!("tenants/{tenant_id}/motion/posters/{sha256}.png")
}

/// Tenant-private immutable key for one verified export MP4. The job segment keeps cleanup and
/// deletion scoped to one output even when two jobs encode byte-identical bytes.
#[must_use]
pub fn motion_export_object_key(tenant_id: &str, export_id: &str, sha256: &str) -> String {
    format!("tenants/{tenant_id}/motion/exports/{export_id}/{sha256}.mp4")
}

/// Tenant-private staging key for one attempt's uploaded MP4. The lease token makes every attempt
/// unique so loser cleanup can only ever remove its own unreferenced bytes.
#[must_use]
pub fn motion_export_staging_object_key(
    tenant_id: &str,
    export_id: &str,
    lease_token: &str,
    sha256: &str,
) -> String {
    format!("tenants/{tenant_id}/motion/exports/{export_id}/staging/{lease_token}/{sha256}.mp4")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(id: &str, hash: &str) -> Asset {
        Asset {
            id: id.to_owned(),
            file_id: "file".to_owned(),
            hash: hash.to_owned(),
            mime: "image/png".to_owned(),
            bytes: 10,
            width: 2,
            height: 2,
        }
    }

    #[test]
    fn build_key_changes_with_every_input() {
        let assets = vec![asset("pack", "hash-a")];
        let mut stills = BTreeMap::new();
        stills.insert("pack".to_owned(), "still-a".to_owned());
        let base = motion_build_key(b"scene", &assets, &stills, "fonts", "design", "engine");
        assert_eq!(base.len(), 64);
        assert_ne!(
            base,
            motion_build_key(b"scene2", &assets, &stills, "fonts", "design", "engine")
        );
        let mut changed = stills.clone();
        changed.insert("pack".to_owned(), "still-b".to_owned());
        assert_ne!(
            base,
            motion_build_key(b"scene", &assets, &changed, "fonts", "design", "engine")
        );
        assert_ne!(
            base,
            motion_build_key(
                b"scene",
                &[asset("pack", "hash-b")],
                &stills,
                "fonts",
                "design",
                "engine"
            )
        );
    }

    #[test]
    fn object_keys_are_tenant_prefixed_and_content_addressed() {
        assert_eq!(
            motion_still_object_key("t1", "abc"),
            "tenants/t1/motion/stills/abc.png"
        );
        assert_eq!(
            motion_poster_object_key("t1", "abc"),
            "tenants/t1/motion/posters/abc.png"
        );
        assert_eq!(
            motion_export_object_key("t1", "job1", "abc"),
            "tenants/t1/motion/exports/job1/abc.mp4"
        );
        assert_eq!(
            motion_export_staging_object_key("t1", "job1", "lease1", "abc"),
            "tenants/t1/motion/exports/job1/staging/lease1/abc.mp4"
        );
        assert_eq!(motion_design_revision(None), "design-none");
    }
}
