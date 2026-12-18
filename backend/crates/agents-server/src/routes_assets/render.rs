//! Resolve a saved version's pinned assets into server-produced offline media (spec §5, §8).
//!
//! Pins are immutable; revocation state lives on assets/renditions. Every render/validation
//! re-reads the exact pinned rendition, verifies its digest, checks current liveness and allowed
//! use, and injects only used, deduplicated data URIs. No raw uploads, storage keys or signed
//! URLs enter the model or compiled output.

use std::collections::HashMap;

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode};
use agents_storage::{ObjectStore, sha256_hex};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use uuid::Uuid;

use super::catalog;
use super::dto::internal;
use super::pins::{MAX_STILL_PIXELS, MAX_VERSION_ENCODED_BYTES, MAX_VERSION_PIXELS};
use super::source_refs;

#[derive(Debug, Clone)]
pub struct VersionPinMedia {
    pub handle: String,
    pub allowed_use: String,
    pub digest: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub byte_size: i64,
    pub asset_id: Option<Uuid>,
    pub object_key: Option<String>,
    pub live: bool,
}

type PinRow = (
    String,
    String,
    Option<String>,
    String,
    String,
    i32,
    i32,
    i64,
    Option<Uuid>,
    bool,
    Option<String>,
);

/// Loads one version's pins with current liveness. Caller must have authorized view of the
/// version; a revoked asset or rendition sets `live = false` rather than being hidden here.
pub(crate) async fn load_version_pin_media(
    tx: &mut TenantTx<'_>,
    prism_id: Uuid,
    version: i32,
) -> Result<Vec<VersionPinMedia>, ApiError> {
    let rows: Vec<PinRow> = sqlx::query_as(
        "SELECT p.handle, p.allowed_use, p.built_in_revision, p.digest, p.mime, \
                p.width, p.height, p.byte_size, p.asset_id, \
                CASE WHEN p.asset_id IS NULL THEN p.built_in_revision IS NOT NULL \
                     ELSE (a.id IS NOT NULL AND a.status = 'ready' AND a.revoked_at IS NULL \
                           AND r.id IS NOT NULL AND r.revoked_at IS NULL \
                           AND r.sha256 = p.digest AND r.byte_size = p.byte_size) \
                END AS live, \
                r.object_key \
         FROM prism_version_assets p \
         LEFT JOIN assets a ON a.tenant_id = p.tenant_id AND a.id = p.asset_id \
         LEFT JOIN asset_renditions r ON r.tenant_id = p.tenant_id AND r.id = p.rendition_id \
         WHERE p.tenant_id = $1 AND p.prism_id = $2 AND p.version = $3 \
         ORDER BY p.handle",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(prism_id)
    .bind(version)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .map(
            |(
                handle,
                allowed_use,
                built_in_revision,
                digest,
                mime,
                width,
                height,
                byte_size,
                asset_id,
                live,
                object_key,
            )| {
                let live = if asset_id.is_none() {
                    builtin_live(&handle, built_in_revision.as_deref(), &digest)
                } else {
                    live && object_key.is_some()
                };
                VersionPinMedia {
                    handle,
                    allowed_use,
                    digest,
                    mime,
                    width,
                    height,
                    byte_size,
                    asset_id,
                    object_key,
                    live,
                }
            },
        )
        .collect())
}

/// Loads one version's pin media in its own short tenant transaction.
pub(crate) async fn load_pins_for_principal(
    state: &crate::AppState,
    principal: &agents_auth::sessions::Principal,
    prism_id: Uuid,
    version: i32,
) -> Result<Vec<VersionPinMedia>, ApiError> {
    let mut tx = crate::routes_prisms_billing::shared::tenant_tx(state, principal).await?;
    let pins = load_version_pin_media(&mut tx, prism_id, version).await?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(pins)
}

/// Loads one version's pin media for a token-scoped viewer. The token resolver returned the
/// prism's tenant id, so the read runs inside that tenant's transaction and only sees its pins.
pub(crate) async fn load_pins_for_tenant(
    db: &agents_db::DbPool,
    tenant_id: agents_kernel::TenantId,
    prism_id: Uuid,
    version: i32,
) -> Result<Vec<VersionPinMedia>, ApiError> {
    let mut tx = db
        .begin_tenant(tenant_id, None)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let pins = load_version_pin_media(&mut tx, prism_id, version).await?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(pins)
}

fn builtin_live(handle: &str, built_in_revision: Option<&str>, digest: &str) -> bool {
    let Some(entry) = catalog::lookup(handle) else {
        return false;
    };
    let expected_revision = format!("{}:{}", entry.source_revision, entry.key);
    built_in_revision == Some(expected_revision.as_str()) && entry.digest == digest
}

fn valid_image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/svg+xml"
    )
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PreparedArtifactSource {
    /// Source with every literal handle replaced by its resolved data URI when no diagnostics
    /// were produced; unchanged source otherwise.
    pub source: String,
    pub diagnostics: Vec<String>,
    /// Resolved data URIs keyed by handle. Decks consume this map at render time so their JSON
    /// remains valid against `validate_deck` and never stores resolved bytes.
    pub media: HashMap<String, String>,
}

fn push_diag(diagnostics: &mut Vec<String>, message: String) {
    if !diagnostics.iter().any(|existing| existing == &message) {
        diagnostics.push(message);
    }
}

fn pin_media_error(pin: &VersionPinMedia, handle: &str) -> Option<String> {
    if pin.allowed_use != "place" {
        return Some(format!(
            "Asset reference is reference-only and cannot be placed: {handle}"
        ));
    }
    if !pin.live {
        return Some(format!(
            "Asset reference is unavailable or revoked: {handle}"
        ));
    }
    if !valid_image_mime(&pin.mime) {
        return Some(format!(
            "Asset reference has an unsupported media type: {handle}"
        ));
    }
    None
}

/// Reads one live pin's exact normalized bytes, enforcing digest, size and pixel ceilings.
/// Used by both the render hydration path and the version-scoped media delivery route so they
/// always serve identical pixels.
pub(crate) async fn load_pin_media_bytes(
    storage: &ObjectStore,
    pin: &VersionPinMedia,
) -> Result<(String, Vec<u8>), String> {
    let handle = pin.handle.as_str();
    if let Some(error) = pin_media_error(pin, handle) {
        return Err(error);
    }
    if pin.asset_id.is_none() {
        let Some(entry) = catalog::lookup(handle) else {
            return Err(format!(
                "Built-in asset is not in the local catalog: {handle}"
            ));
        };
        return Ok((entry.mime.clone(), entry.svg.as_bytes().to_vec()));
    }
    let Some(object_key) = pin.object_key.as_deref() else {
        return Err(format!("Asset reference has no stored rendition: {handle}"));
    };
    let bytes = storage
        .get(object_key)
        .await
        .map_err(|_| format!("Pinned media bytes are unavailable: {handle}"))?;
    let actual_sha = sha256_hex(&bytes);
    let actual_size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    if actual_sha != pin.digest || actual_size != pin.byte_size {
        return Err(format!("Pinned media integrity check failed: {handle}"));
    }
    let pixels = u64::from(u32::try_from(pin.width).unwrap_or(0))
        .saturating_mul(u64::from(u32::try_from(pin.height).unwrap_or(0)));
    if pixels > MAX_STILL_PIXELS {
        return Err(format!(
            "Pinned media exceeds the per-still pixel limit: {handle}"
        ));
    }
    Ok((pin.mime.clone(), bytes))
}

async fn hydrate_media(
    storage: &ObjectStore,
    pins: &[VersionPinMedia],
    wanted: &[String],
) -> Result<HashMap<String, String>, Vec<String>> {
    let mut errors: Vec<String> = Vec::new();
    let mut data_uris: HashMap<String, String> = HashMap::new();
    let mut by_digest: HashMap<String, String> = HashMap::new();
    let mut seen_digests: Vec<String> = Vec::new();
    let mut total_bytes: i64 = 0;
    let mut total_pixels: u64 = 0;
    for handle in wanted {
        let Some(pin) = pins.iter().find(|pin| &pin.handle == handle) else {
            push_diag(
                &mut errors,
                format!("Asset reference is not pinned for this version: {handle}"),
            );
            continue;
        };
        if let Some(error) = pin_media_error(pin, handle) {
            push_diag(&mut errors, error);
            continue;
        }
        if let Some(existing) = by_digest.get(&pin.digest) {
            data_uris.insert(handle.clone(), existing.clone());
            continue;
        }
        let (mime, bytes) = match load_pin_media_bytes(storage, pin).await {
            Ok(media) => media,
            Err(error) => {
                push_diag(&mut errors, error);
                continue;
            }
        };
        if pin.asset_id.is_some() && !seen_digests.contains(&pin.digest) {
            seen_digests.push(pin.digest.clone());
            let actual_size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
            let pixels = u64::from(u32::try_from(pin.width).unwrap_or(0))
                .saturating_mul(u64::from(u32::try_from(pin.height).unwrap_or(0)));
            total_bytes = total_bytes.saturating_add(actual_size);
            total_pixels = total_pixels.saturating_add(pixels);
            if total_bytes > MAX_VERSION_ENCODED_BYTES || total_pixels > MAX_VERSION_PIXELS {
                push_diag(
                    &mut errors,
                    "Pinned media exceed the per-version pilot limits".to_owned(),
                );
                continue;
            }
        }
        let uri = format!("data:{mime};base64,{}", STANDARD.encode(&bytes));
        by_digest.insert(pin.digest.clone(), uri.clone());
        data_uris.insert(handle.clone(), uri);
    }
    if errors.is_empty() {
        Ok(data_uris)
    } else {
        Err(errors)
    }
}

fn without_media(body: &str, diagnostics: Vec<String>) -> PreparedArtifactSource {
    PreparedArtifactSource {
        source: body.to_owned(),
        diagnostics,
        media: HashMap::new(),
    }
}

/// Scans and resolves one artifact source for validation or rendering.
pub(crate) async fn resolve_artifact_source(
    storage: &ObjectStore,
    pins: &[VersionPinMedia],
    kind: &str,
    body: &str,
) -> PreparedArtifactSource {
    if !matches!(kind, "html" | "react" | "markdown" | "deck") {
        return without_media(body, Vec::new());
    }
    let scan = source_refs::scan_kind(kind, body);
    let mut diagnostics = scan.errors.clone();
    let mut wanted: Vec<String> = Vec::new();
    for found in &scan.refs {
        let handle = found.handle().to_owned();
        if !wanted.iter().any(|existing| existing == &handle) {
            wanted.push(handle);
        }
    }
    for icon in &scan.imported_icons {
        if !wanted.iter().any(|existing| existing == icon) {
            wanted.push(icon.clone());
        }
    }
    let mut hydratable: Vec<String> = Vec::new();
    let mut unpinned_builtins: HashMap<String, String> = HashMap::new();
    for handle in &wanted {
        let Some(pin) = pins.iter().find(|pin| &pin.handle == handle) else {
            if handle.starts_with("icon:lucide/")
                && let Some(uri) = catalog::icon_data_uri(handle)
            {
                unpinned_builtins.insert(handle.clone(), uri);
                continue;
            }
            push_diag(
                &mut diagnostics,
                format!("Asset reference is not available in this version: {handle}"),
            );
            continue;
        };
        if pin.allowed_use != "place" {
            push_diag(
                &mut diagnostics,
                format!("Asset reference is reference-only and cannot be placed: {handle}"),
            );
            continue;
        }
        if !pin.live {
            push_diag(
                &mut diagnostics,
                format!("Asset reference is unavailable or revoked: {handle}"),
            );
            continue;
        }
        hydratable.push(handle.clone());
    }
    if !diagnostics.is_empty() {
        return without_media(body, diagnostics);
    }
    let mut data_uris = if hydratable.is_empty() {
        HashMap::new()
    } else {
        match hydrate_media(storage, pins, &hydratable).await {
            Ok(map) => map,
            Err(errors) => return without_media(body, errors),
        }
    };
    data_uris.extend(unpinned_builtins);
    if kind == "deck" {
        return PreparedArtifactSource {
            source: body.to_owned(),
            diagnostics: Vec::new(),
            media: data_uris,
        };
    }
    match source_refs::apply_resolved_refs(kind, body, &scan, &data_uris) {
        Ok(source) => PreparedArtifactSource {
            source,
            diagnostics: Vec::new(),
            media: data_uris,
        },
        Err(errors) => without_media(body, errors),
    }
}

/// Render-time resolver: returns a source and media ready for the sandbox or a fail-closed `404`.
pub(crate) async fn resolve_for_render(
    storage: &ObjectStore,
    pins: &[VersionPinMedia],
    kind: &str,
    body: &str,
) -> Result<PreparedArtifactSource, ApiError> {
    let prepared = resolve_artifact_source(storage, pins, kind, body).await;
    if !prepared.diagnostics.is_empty() {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn builtin_icons_resolve_offline_and_unknown_handles_fail() {
        let storage = ObjectStore::default();
        let builtin = resolve_artifact_source(
            &storage,
            &[],
            "html",
            "<img src=\"icon:lucide/search\" alt=\"\">",
        )
        .await;
        assert!(builtin.diagnostics.is_empty(), "{:?}", builtin.diagnostics);
        assert!(builtin.source.contains("data:image/svg+xml;base64,"));

        let missing =
            resolve_artifact_source(&storage, &[], "html", "<img src=\"asset:a1\">").await;
        assert!(
            missing
                .diagnostics
                .iter()
                .any(|line| line.contains("asset:a1")),
            "{:?}",
            missing.diagnostics
        );

        let react = resolve_artifact_source(
            &storage,
            &[],
            "react",
            "import { Search } from \"lucide-react\"; export default () => <div><Search/><img src=\"asset:a2\"/></div>;",
        )
        .await;
        assert!(
            react
                .diagnostics
                .iter()
                .any(|line| line.contains("asset:a2")),
            "{:?}",
            react.diagnostics
        );
    }

    #[tokio::test]
    async fn markdown_and_deck_resolution_respect_pins_literals_and_fail_closed() {
        let storage = ObjectStore::default();
        let Some(entry) = catalog::lookup("icon:lucide/search") else {
            return;
        };
        let icon_pin = VersionPinMedia {
            handle: "icon:lucide/search".to_owned(),
            allowed_use: "place".to_owned(),
            digest: entry.digest.clone(),
            mime: entry.mime.clone(),
            width: entry.width,
            height: entry.height,
            byte_size: entry.byte_size,
            asset_id: None,
            object_key: None,
            live: true,
        };
        let markdown = "![Find](icon:lucide/search)\n\n`![literal](icon:lucide/search)`\n";
        let prepared = resolve_artifact_source(
            &storage,
            std::slice::from_ref(&icon_pin),
            "markdown",
            markdown,
        )
        .await;
        assert!(
            prepared.diagnostics.is_empty(),
            "{:?}",
            prepared.diagnostics
        );
        assert!(prepared.source.contains("data:image/svg+xml;base64,"));
        assert!(prepared.source.contains("`![literal](icon:lucide/search)`"));
        assert!(prepared.media.contains_key("icon:lucide/search"));

        let deck = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,"visual":{"ref":"icon:lucide/search","alt":"","fit":"contain","position":"right"}}]}"#;
        let prepared =
            resolve_artifact_source(&storage, std::slice::from_ref(&icon_pin), "deck", deck).await;
        assert!(
            prepared.diagnostics.is_empty(),
            "{:?}",
            prepared.diagnostics
        );
        assert_eq!(prepared.source, deck, "deck source must stay intact");
        assert!(
            prepared
                .media
                .get("icon:lucide/search")
                .is_some_and(|uri| uri.starts_with("data:image/svg+xml;base64,"))
        );

        let missing = resolve_artifact_source(
            &storage,
            &[],
            "deck",
            r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,"visual":{"ref":"asset:a9","alt":""}}]}"#,
        )
        .await;
        assert!(
            missing
                .diagnostics
                .iter()
                .any(|line| line.contains("asset:a9"))
        );

        let reference_only = VersionPinMedia {
            handle: "asset:a1".to_owned(),
            allowed_use: "reference_only".to_owned(),
            digest: "0".repeat(64),
            mime: "image/png".to_owned(),
            width: 1,
            height: 1,
            byte_size: 1,
            asset_id: Some(Uuid::now_v7()),
            object_key: Some("k".to_owned()),
            live: true,
        };
        let refused = resolve_artifact_source(
            &storage,
            std::slice::from_ref(&reference_only),
            "markdown",
            "![x](asset:a1)\n",
        )
        .await;
        assert!(
            refused
                .diagnostics
                .iter()
                .any(|line| line.contains("reference-only"))
        );

        let mut revoked = reference_only;
        revoked.allowed_use = "place".to_owned();
        revoked.live = false;
        let closed =
            resolve_artifact_source(&storage, &[revoked], "markdown", "![x](asset:a1)\n").await;
        assert!(
            closed
                .diagnostics
                .iter()
                .any(|line| line.contains("unavailable or revoked"))
        );
    }
}
