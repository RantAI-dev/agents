//! Immutable version pins for saved Prism versions (spec §3, §5, §6).
//!
//! One resolver carries prior version pins forward and resolves the turn's selected handles into
//! exact normalized renditions. It rejects unknown handles, reference-only assets, foreign assets
//! and incognito inputs, and enforces the pilot per-version ceilings before inserting any row.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, FieldError};
use serde_json::json;
use uuid::Uuid;

use super::access::{load_asset, source_access};
use super::catalog;
use super::dto::internal;

pub const MAX_VERSION_IMAGES: usize = 24;
pub const MAX_STILL_PIXELS: u64 = 16_000_000;
pub const MAX_VERSION_PIXELS: u64 = 64_000_000;
pub const MAX_VERSION_ENCODED_BYTES: i64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct VersionPinRequest {
    pub prism_id: Uuid,
    pub version: i32,
    pub chat_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub message_id: Option<Uuid>,
    /// The prism whose pins seed this version (same prism on edit/restore; source prism on
    /// duplicate).
    pub base_prism_id: Option<Uuid>,
    pub base_version: Option<i32>,
    pub selected_handles: Vec<String>,
    /// True for copies to a new Prism, where prior pins also need live source reuse rights.
    pub require_source_access_for_base: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionAssetPin {
    pub handle: String,
    pub asset_id: Option<Uuid>,
    pub rendition_id: Option<Uuid>,
    pub digest: String,
    pub built_in_revision: Option<String>,
}

#[derive(Debug, Clone)]
struct Candidate {
    handle: String,
    asset_id: Option<Uuid>,
    rendition_id: Option<Uuid>,
    built_in_revision: Option<String>,
    digest: String,
    mime: String,
    width: i32,
    height: i32,
    byte_size: i64,
    allowed_use: String,
    placement: serde_json::Value,
    provenance: serde_json::Value,
}

pub fn is_valid_asset_handle(handle: &str) -> bool {
    let Some(rest) = handle.strip_prefix("asset:a") else {
        return false;
    };
    if rest.is_empty() || rest.len() > 6 {
        return false;
    }
    let mut bytes = rest.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_digit() && first != b'0' && bytes.all(|byte| byte.is_ascii_digit())
}

fn invalid_handle(handle: &str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(
        "handles",
        "invalid_value",
        format!("{message}: {handle}"),
    )])
}

#[allow(
    clippy::too_many_arguments,
    reason = "base pin filters belong beside the exact version they scope"
)]
async fn load_base_pins(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
    require_source_access: bool,
    only_handles: Option<&[String]>,
    ignore_invalid: bool,
) -> Result<Vec<Candidate>, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    type BasePinRow = (
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        String,
        String,
        i32,
        i32,
        i64,
        String,
        serde_json::Value,
        serde_json::Value,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
        Option<chrono::DateTime<chrono::Utc>>,
    );
    let rows: Vec<BasePinRow> = sqlx::query_as(
        "SELECT p.handle, p.asset_id, p.rendition_id, p.built_in_revision, p.digest, p.mime, \
                p.width, p.height, p.byte_size, p.allowed_use, p.placement, p.provenance, \
                a.status, a.revoked_at, r.revoked_at \
         FROM prism_version_assets p \
         LEFT JOIN assets a ON a.tenant_id = p.tenant_id AND a.id = p.asset_id \
         LEFT JOIN asset_renditions r ON r.tenant_id = p.tenant_id AND r.id = p.rendition_id \
         WHERE p.tenant_id = $1 AND p.prism_id = $2 AND p.version = $3 \
         ORDER BY p.handle",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut out = Vec::with_capacity(rows.len());
    for (
        handle,
        asset_id,
        rendition_id,
        built_in_revision,
        digest,
        mime,
        width,
        height,
        byte_size,
        allowed_use,
        placement,
        provenance,
        asset_status,
        asset_revoked,
        rendition_revoked,
    ) in rows
    {
        if let Some(allowed) = only_handles
            && !allowed.iter().any(|wanted| wanted == &handle)
        {
            continue;
        }
        if allowed_use == "reference_only" {
            if ignore_invalid {
                continue;
            }
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        if let Some(asset_id) = asset_id {
            let Some(rendition_id) = rendition_id else {
                if ignore_invalid {
                    continue;
                }
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            if asset_status.as_deref() != Some("ready")
                || asset_revoked.is_some()
                || rendition_revoked.is_some()
            {
                if ignore_invalid {
                    continue;
                }
                return Err(ApiError::new(ErrorCode::NotFound));
            }
            if require_source_access {
                let access = source_access(tx, principal, asset_id).await?;
                if !access.can_view || !access.can_place {
                    if ignore_invalid {
                        continue;
                    }
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
            }
            out.push(Candidate {
                handle,
                asset_id: Some(asset_id),
                rendition_id: Some(rendition_id),
                built_in_revision,
                digest,
                mime,
                width,
                height,
                byte_size,
                allowed_use,
                placement,
                provenance,
            });
        } else {
            out.push(Candidate {
                handle,
                asset_id: None,
                rendition_id: None,
                built_in_revision,
                digest,
                mime,
                width,
                height,
                byte_size,
                allowed_use,
                placement,
                provenance,
            });
        }
    }
    Ok(out)
}

async fn scoped_handles(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    request: &VersionPinRequest,
) -> Result<Vec<String>, ApiError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT handle FROM turn_assets \
         WHERE tenant_id = $1 AND actor_user_id = $2 \
           AND ($3::uuid IS NULL OR run_id = $3) \
           AND ($4::uuid IS NULL OR chat_id = $4) \
           AND ($5::uuid IS NULL OR message_id = $5) \
         ORDER BY handle",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(request.run_id)
    .bind(request.chat_id)
    .bind(request.message_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows)
}

async fn resolve_selected(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    request: &VersionPinRequest,
    handle: &str,
) -> Result<Candidate, ApiError> {
    if handle.starts_with("icon:") {
        let Some(entry) = catalog::lookup(handle) else {
            return Err(invalid_handle(handle, "Unknown built-in icon"));
        };
        return Ok(Candidate {
            handle: handle.to_owned(),
            asset_id: None,
            rendition_id: None,
            built_in_revision: Some(format!("{}:{}", entry.source_revision, entry.key)),
            digest: entry.digest.clone(),
            mime: entry.mime.clone(),
            width: entry.width,
            height: entry.height,
            byte_size: entry.byte_size,
            allowed_use: "place".to_owned(),
            placement: json!({}),
            provenance: json!({
                "source": "built_in",
                "revision": entry.source_revision,
                "license": entry.license,
                "attribution": entry.attribution,
            }),
        });
    }
    if !is_valid_asset_handle(handle) {
        return Err(invalid_handle(handle, "Unknown asset handle"));
    }
    let tenant = tx.tenant_id().as_uuid();
    let row: Option<(Option<Uuid>, String, Uuid, bool)> = sqlx::query_as(
        "SELECT t.asset_id, t.allowed_use, t.chat_id, s.is_incognito \
         FROM turn_assets t \
         JOIN chat_sessions s ON s.tenant_id = t.tenant_id AND s.id = t.chat_id \
         WHERE t.tenant_id = $1 AND t.handle = $2 AND t.actor_user_id = $3 \
           AND ($4::uuid IS NULL OR t.run_id = $4) \
           AND ($5::uuid IS NULL OR t.chat_id = $5) \
           AND ($6::uuid IS NULL OR t.message_id = $6) \
         ORDER BY t.created_at DESC, t.id DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(handle)
    .bind(principal.user_id.as_uuid())
    .bind(request.run_id)
    .bind(request.chat_id)
    .bind(request.message_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((asset_id, allowed_use, chat_id, is_incognito)) = row else {
        return Err(invalid_handle(handle, "Unknown asset handle"));
    };
    if is_incognito {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    if allowed_use != "place" {
        return Err(ApiError::new(ErrorCode::PermissionDenied));
    }
    let Some(asset_id) = asset_id else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let asset = load_asset(tx, asset_id)
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    if asset.revoked_at.is_some() || asset.status == "revoked" {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    let reference_only: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM asset_bindings b \
           WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.revoked_at IS NULL \
             AND b.scope_kind = 'chat_message' AND b.chat_id = $3 \
             AND b.allowed_use = 'reference_only')",
    )
    .bind(tenant)
    .bind(asset_id)
    .bind(chat_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if reference_only {
        return Err(ApiError::new(ErrorCode::PermissionDenied));
    }
    let incognito_source: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM chat_attachments c \
           WHERE c.tenant_id = $1 AND c.id = ( \
             SELECT a.source_id FROM assets a \
             WHERE a.tenant_id = $1 AND a.id = $2 AND a.source_kind = 'chat_attachment') \
             AND c.is_incognito)",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if incognito_source {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    if asset.status == "failed" {
        return Err(ApiError::new(ErrorCode::UnsupportedMediaType)
            .message("This asset could not be verified for placement."));
    }
    if asset.status != "ready" {
        return Err(
            ApiError::new(ErrorCode::Conflict).message("This asset is still being processed.")
        );
    }
    let access = source_access(tx, principal, asset_id).await?;
    if !access.can_view {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    if !access.can_place {
        return Err(ApiError::new(ErrorCode::PermissionDenied));
    }
    type CanonicalRenditionRow = (
        Uuid,
        String,
        String,
        i32,
        i32,
        i64,
        Option<chrono::DateTime<chrono::Utc>>,
    );
    let rendition: Option<CanonicalRenditionRow> = sqlx::query_as(
        "SELECT id, sha256, mime, width, height, byte_size, revoked_at \
             FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical' \
             ORDER BY normalization_revision DESC, id DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((rendition_id, sha256, mime, width, height, byte_size, revoked_at)) = rendition else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if revoked_at.is_some() {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    let pixels = u64::from(u32::try_from(width).unwrap_or(0))
        * u64::from(u32::try_from(height).unwrap_or(0));
    if pixels > MAX_STILL_PIXELS {
        return Err(ApiError::new(ErrorCode::PayloadTooLarge));
    }
    Ok(Candidate {
        handle: handle.to_owned(),
        asset_id: Some(asset_id),
        rendition_id: Some(rendition_id),
        built_in_revision: None,
        digest: sha256,
        mime,
        width,
        height,
        byte_size,
        allowed_use: "place".to_owned(),
        placement: json!({}),
        provenance: json!({
            "source": "turn",
            "chatId": chat_id,
            "runId": request.run_id,
            "messageId": request.message_id,
            "bindingId": null,
        }),
    })
}

/// One turn-local handle resolved for a non-pin consumer (image generation references).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTurnAsset {
    pub handle: String,
    pub asset_id: Uuid,
    pub rendition_id: Uuid,
    pub digest: String,
    pub mime: String,
}

/// Resolves a turn-local handle in one chat for the current actor, enforcing the same incarnate,
/// visibility, live-source and place-use checks as version pins.
///
/// # Errors
/// Returns the resolver's `400` / `403` / `404` / `409` / `413` error for an invalid, invisible,
/// reference-only, still-processing or oversized asset.
pub(crate) async fn resolve_turn_asset_for_chat(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat_id: Uuid,
    handle: &str,
) -> Result<ResolvedTurnAsset, ApiError> {
    let request = VersionPinRequest {
        chat_id: Some(chat_id),
        ..VersionPinRequest::default()
    };
    let candidate = resolve_selected(tx, principal, &request, handle).await?;
    let asset_id = candidate
        .asset_id
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    let rendition_id = candidate
        .rendition_id
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    Ok(ResolvedTurnAsset {
        handle: candidate.handle,
        asset_id,
        rendition_id,
        digest: candidate.digest,
        mime: candidate.mime,
    })
}

fn validate_limits(candidates: &[Candidate]) -> Result<(), ApiError> {
    let mut seen_renditions: Vec<Uuid> = Vec::new();
    let mut unique_assets: Vec<Uuid> = Vec::new();
    let mut total_pixels: u64 = 0;
    let mut total_bytes: i64 = 0;
    for candidate in candidates {
        if candidate.built_in_revision.is_some() {
            continue;
        }
        let Some(rendition_id) = candidate.rendition_id else {
            continue;
        };
        if seen_renditions.contains(&rendition_id) {
            continue;
        }
        seen_renditions.push(rendition_id);
        if let Some(asset_id) = candidate.asset_id
            && !unique_assets.contains(&asset_id)
        {
            unique_assets.push(asset_id);
        }
        let pixels = u64::from(u32::try_from(candidate.width).unwrap_or(0))
            .saturating_mul(u64::from(u32::try_from(candidate.height).unwrap_or(0)));
        if pixels > MAX_STILL_PIXELS {
            return Err(ApiError::new(ErrorCode::PayloadTooLarge));
        }
        total_pixels = total_pixels.saturating_add(pixels);
        total_bytes = total_bytes.saturating_add(candidate.byte_size.max(0));
        if unique_assets.len() > MAX_VERSION_IMAGES
            || total_pixels > MAX_VERSION_PIXELS
            || total_bytes > MAX_VERSION_ENCODED_BYTES
        {
            return Err(ApiError::new(ErrorCode::PayloadTooLarge));
        }
    }
    Ok(())
}

/// Resolves and writes immutable `prism_version_assets` rows for one saved version.
///
/// # Errors
/// `404` for revoked/invisible/incognito or foreign assets, `403` for reference-only placement,
/// `400` for an unknown handle, `409` for a still-processing asset or attempted handle rebinding,
/// and `413` when a per-version pilot ceiling is exceeded.
pub async fn resolve_and_pin_version_assets(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    request: &VersionPinRequest,
) -> Result<Vec<VersionAssetPin>, ApiError> {
    resolve_and_pin_inner(tx, principal, request, None).await
}

/// Pins only the handles an HTML or React artifact actually uses. Invalid references are left
/// unpinned for the source validator to report rather than aborting the saved version.
///
/// # Errors
/// Propagates database failures and a genuine handle rebinding conflict.
pub async fn resolve_and_pin_saved_artifact(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    request: &VersionPinRequest,
    kind: &str,
    body: &str,
) -> Result<Vec<VersionAssetPin>, ApiError> {
    if !matches!(kind, "html" | "react") {
        return resolve_and_pin_version_assets(tx, principal, request).await;
    }
    let used = super::source_refs::used_handles(kind, body);
    resolve_and_pin_inner(
        tx,
        principal,
        request,
        Some(UsedSelection {
            handles: &used.handles,
            ignore_invalid: true,
        }),
    )
    .await
}

struct UsedSelection<'a> {
    handles: &'a [String],
    ignore_invalid: bool,
}

async fn resolve_and_pin_inner(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    request: &VersionPinRequest,
    used: Option<UsedSelection<'_>>,
) -> Result<Vec<VersionAssetPin>, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2)")
            .bind(tenant)
            .bind(request.prism_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
    if !exists {
        return Err(ApiError::new(ErrorCode::NotFound));
    }

    let mut by_handle: Vec<Candidate> = Vec::new();
    let base_prism = request.base_prism_id.unwrap_or(request.prism_id);
    if let Some(base_version) = request.base_version {
        let base = load_base_pins(
            tx,
            principal,
            base_prism,
            base_version,
            request.require_source_access_for_base,
            used.as_ref().map(|selection| selection.handles),
            used.as_ref()
                .is_some_and(|selection| selection.ignore_invalid),
        )
        .await?;
        for candidate in base {
            by_handle.push(Candidate {
                provenance: json!({
                    "source": "base",
                    "basePrismId": base_prism,
                    "baseVersion": base_version,
                    "priorProvenance": candidate.provenance,
                }),
                ..candidate
            });
        }
    }

    let has_scope =
        request.chat_id.is_some() || request.run_id.is_some() || request.message_id.is_some();
    let handles: Vec<String> = if let Some(selection) = &used {
        selection.handles.to_vec()
    } else if !request.selected_handles.is_empty() {
        request.selected_handles.clone()
    } else if has_scope {
        scoped_handles(tx, principal, request).await?
    } else {
        Vec::new()
    };
    let ignore_invalid = used
        .as_ref()
        .is_some_and(|selection| selection.ignore_invalid);
    for handle in handles {
        let resolved = resolve_selected(tx, principal, request, &handle).await;
        if let Some(existing) = by_handle.iter().find(|entry| entry.handle == handle) {
            match resolved {
                Ok(candidate) => {
                    if existing.asset_id != candidate.asset_id
                        || existing.rendition_id != candidate.rendition_id
                        || existing.digest != candidate.digest
                    {
                        return Err(ApiError::new(ErrorCode::Conflict)
                            .message("An existing handle cannot be rebound to different bytes."));
                    }
                }
                Err(err) if ignore_invalid && err.code == ErrorCode::NotFound => {
                    // A manual save may use a base pin with no live turn mapping.
                }
                Err(_err) if ignore_invalid => {
                    // Do not pin a reference-only or otherwise unavailable handle.
                    by_handle.retain(|entry| entry.handle != handle);
                }
                Err(err) => return Err(err),
            }
            continue;
        }
        match resolved {
            Ok(candidate) => by_handle.push(candidate),
            Err(err) if ignore_invalid && err.code != ErrorCode::Internal => {}
            Err(err) => return Err(err),
        }
    }

    validate_limits(&by_handle)?;
    by_handle.sort_by(|left, right| left.handle.cmp(&right.handle));

    for candidate in &by_handle {
        sqlx::query(
            "INSERT INTO prism_version_assets \
               (id, tenant_id, prism_id, version, handle, asset_id, rendition_id, \
                built_in_revision, digest, mime, width, height, byte_size, allowed_use, \
                placement, authorizing_user_id, provenance) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17) \
             ON CONFLICT (tenant_id, prism_id, version, handle) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(request.prism_id)
        .bind(request.version)
        .bind(&candidate.handle)
        .bind(candidate.asset_id)
        .bind(candidate.rendition_id)
        .bind(&candidate.built_in_revision)
        .bind(&candidate.digest)
        .bind(&candidate.mime)
        .bind(candidate.width)
        .bind(candidate.height)
        .bind(candidate.byte_size)
        .bind(&candidate.allowed_use)
        .bind(&candidate.placement)
        .bind(principal.user_id.as_uuid())
        .bind(&candidate.provenance)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
    }

    Ok(by_handle
        .into_iter()
        .map(|candidate| VersionAssetPin {
            handle: candidate.handle,
            asset_id: candidate.asset_id,
            rendition_id: candidate.rendition_id,
            digest: candidate.digest,
            built_in_revision: candidate.built_in_revision,
        })
        .collect())
}

/// Copies one saved version's pins unchanged onto a new version (fixes, Motion revisions, direct
/// version writes and restores). No turn handles are discovered.
///
/// # Errors
/// Returns the resolver's error when the base version's pins are no longer available.
pub async fn carry_version_pins(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
    base_version: i32,
) -> Result<(), ApiError> {
    resolve_and_pin_version_assets(
        tx,
        principal,
        &VersionPinRequest {
            prism_id,
            version,
            chat_id: None,
            run_id: None,
            message_id: None,
            base_prism_id: None,
            base_version: Some(base_version),
            selected_handles: Vec::new(),
            require_source_access_for_base: false,
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_grammar_matches_the_contract() {
        assert!(is_valid_asset_handle("asset:a1"));
        assert!(is_valid_asset_handle("asset:a999999"));
        assert!(!is_valid_asset_handle("asset:a0"));
        assert!(!is_valid_asset_handle("asset:a01"));
        assert!(!is_valid_asset_handle("asset:a1000000"));
        assert!(!is_valid_asset_handle("asset:a"));
        assert!(!is_valid_asset_handle("icon:lucide/search"));
    }

    fn candidate(handle: &str, rendition: Uuid, width: i32, height: i32, bytes: i64) -> Candidate {
        Candidate {
            handle: handle.to_owned(),
            asset_id: Some(Uuid::now_v7()),
            rendition_id: Some(rendition),
            built_in_revision: None,
            digest: "0".repeat(64),
            mime: "image/png".to_owned(),
            width,
            height,
            byte_size: bytes,
            allowed_use: "place".to_owned(),
            placement: json!({}),
            provenance: json!({}),
        }
    }

    #[test]
    fn version_limits_are_exact_and_fail_one_over() {
        let mut pins: Vec<Candidate> = (1..=24)
            .map(|index| candidate(&format!("asset:a{index}"), Uuid::now_v7(), 1000, 1000, 1))
            .collect();
        assert!(
            validate_limits(&pins).is_ok(),
            "24 images at 24M pixels pass"
        );
        pins.push(candidate("asset:a25", Uuid::now_v7(), 10, 10, 1));
        assert_eq!(
            validate_limits(&pins).map_err(|error| error.code),
            Err(ErrorCode::PayloadTooLarge)
        );

        // 4 images at the 16M per-still ceiling = 64M total, inclusive.
        let at_total: Vec<Candidate> = (1..=4)
            .map(|index| candidate(&format!("asset:a{index}"), Uuid::now_v7(), 4000, 4000, 1))
            .collect();
        assert!(validate_limits(&at_total).is_ok());
        let mut over_total = at_total;
        over_total.push(candidate("asset:a5", Uuid::now_v7(), 1, 1, 1));
        assert_eq!(
            validate_limits(&over_total).map_err(|error| error.code),
            Err(ErrorCode::PayloadTooLarge)
        );

        // Total encoded media: 50 MiB inclusive, one byte over fails.
        let at_bytes = vec![candidate(
            "asset:a1",
            Uuid::now_v7(),
            10,
            10,
            MAX_VERSION_ENCODED_BYTES,
        )];
        assert!(validate_limits(&at_bytes).is_ok());
        let over_bytes = vec![candidate(
            "asset:a1",
            Uuid::now_v7(),
            10,
            10,
            MAX_VERSION_ENCODED_BYTES + 1,
        )];
        assert_eq!(
            validate_limits(&over_bytes).map_err(|error| error.code),
            Err(ErrorCode::PayloadTooLarge)
        );
    }
}
