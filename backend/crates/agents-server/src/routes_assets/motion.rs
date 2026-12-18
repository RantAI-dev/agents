//! Motion adapter for shared assets (spec §5): resolve storyboard references, turn approved
//! catalog icons into deterministic stills, and authorize exact normalized renditions.

use agents_auth::sessions::{ActorRef, Principal};
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, FieldError, TenantId, UserId};
use agents_storage::{ObjectStore, sha256_hex};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use super::access::source_access;
use super::catalog;
use super::dto::internal;
use super::pins::{MAX_STILL_PIXELS, is_valid_asset_handle};

pub(crate) const CATALOG_ICON_SOURCE_KIND: &str = "catalog_icon";

/// Scope that binds a turn-local handle to one turn's persisted `turn_assets` rows.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MotionTurnScope {
    pub run_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    pub message_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
#[allow(
    dead_code,
    reason = "media view shared by Motion storyboard resolution and later adapter paths"
)]
pub(crate) struct MotionAssetMedia {
    pub asset_id: Uuid,
    pub rendition_id: Uuid,
    pub sha256: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub byte_size: i64,
    pub label: String,
}

fn background_principal(tenant: Uuid, user: Uuid) -> Principal {
    Principal::background(ActorRef::new(
        TenantId::from_uuid(tenant),
        UserId::from_uuid(user),
    ))
}

fn invalid_ref(field: &str, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

fn map_ref_error(err: ApiError, field: &str, raw: &str) -> ApiError {
    match err.code {
        ErrorCode::InvalidRequest => invalid_ref(
            field,
            "invalid_value",
            format!("Unknown asset reference: {raw}"),
        ),
        ErrorCode::PermissionDenied => invalid_ref(
            field,
            "invalid_value",
            "This asset is reference-only and cannot be placed in Motion.",
        ),
        ErrorCode::Conflict => invalid_ref(
            field,
            "invalid_value",
            "This asset is still being processed for placement.",
        ),
        ErrorCode::UnsupportedMediaType => invalid_ref(
            field,
            "invalid_value",
            "A Motion shot asset must be a verified PNG, JPEG or WebP image.",
        ),
        ErrorCode::PayloadTooLarge => invalid_ref(
            field,
            "out_of_range",
            "This image exceeds the per-still pixel limit.",
        ),
        _ => invalid_ref(
            field,
            "not_found",
            "The asset is not available in this workspace.",
        ),
    }
}

/// Loads and authorizes one live shared asset rendition for placement by `actor`.
pub(crate) async fn load_motion_asset_media(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    actor: Uuid,
    asset_id: Uuid,
) -> Result<MotionAssetMedia, ApiError> {
    type Row = (
        String,
        String,
        Option<chrono::DateTime<chrono::Utc>>,
        String,
    );
    let asset: Option<Row> = sqlx::query_as(
        "SELECT source_kind, status, revoked_at, label FROM assets \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((source_kind, status, revoked_at, label)) = asset else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if revoked_at.is_some() || status == "revoked" {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    // Authorize before reporting processing state, so status never leaks to non-viewers.
    if source_kind != CATALOG_ICON_SOURCE_KIND {
        let principal = background_principal(tenant, actor);
        let access = source_access(tx, &principal, asset_id).await?;
        if !access.can_view {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if !access.can_place {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
    }
    if status == "failed" {
        return Err(ApiError::new(ErrorCode::UnsupportedMediaType)
            .message("This asset could not be verified for placement."));
    }
    if status != "ready" {
        return Err(
            ApiError::new(ErrorCode::Conflict).message("This asset is still being processed.")
        );
    }
    type RenditionRow = (
        Uuid,
        String,
        String,
        i32,
        i32,
        i64,
        Option<chrono::DateTime<chrono::Utc>>,
    );
    let rendition: Option<RenditionRow> = sqlx::query_as(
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
    if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
        return Err(ApiError::new(ErrorCode::UnsupportedMediaType));
    }
    let pixels = u64::from(u32::try_from(width).unwrap_or(0))
        .saturating_mul(u64::from(u32::try_from(height).unwrap_or(0)));
    if pixels > MAX_STILL_PIXELS {
        return Err(ApiError::new(ErrorCode::PayloadTooLarge));
    }
    Ok(MotionAssetMedia {
        asset_id,
        rendition_id,
        sha256,
        mime,
        width,
        height,
        byte_size,
        label,
    })
}

fn deterministic_uuid(parts: &[&str]) -> Uuid {
    let joined = parts.join(":");
    let digest = Sha256::digest(joined.as_bytes());
    let bytes: [u8; 32] = digest.into();
    let mut id = [0u8; 16];
    for (slot, byte) in id.iter_mut().zip(bytes.iter()) {
        *slot = *byte;
    }
    if let Some(byte) = id.get_mut(6) {
        *byte = (*byte & 0x0f) | 0x70;
    }
    if let Some(byte) = id.get_mut(8) {
        *byte = (*byte & 0x3f) | 0x80;
    }
    Uuid::from_bytes(id)
}

async fn ensure_catalog_icon_asset(
    tx: &mut TenantTx<'_>,
    storage: &ObjectStore,
    tenant: Uuid,
    actor: Uuid,
    key: &str,
) -> Result<Uuid, ApiError> {
    let Some(entry) = catalog::lookup(key) else {
        return Err(ApiError::invalid(vec![FieldError::new(
            "assetRefs",
            "invalid_value",
            format!("Unknown built-in icon: {key}"),
        )]));
    };
    let asset_id = deterministic_uuid(&[tenant.to_string().as_str(), "catalog-icon", key]);
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM assets WHERE tenant_id = $1 AND id = $2 AND source_kind = $3",
    )
    .bind(tenant)
    .bind(asset_id)
    .bind(CATALOG_ICON_SOURCE_KIND)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if existing.is_some() {
        return Ok(asset_id);
    }
    let raw_png =
        agents_motion::icon_raster::render_catalog_icon_png(&entry.svg).ok_or_else(internal)?;
    let normalized = agents_motion::image_normalize::normalize_png_rendition(&raw_png, 1)
        .map_err(|_| internal())?;
    let canonical_key = format!("tenants/{tenant}/assets/{asset_id}/catalog-canonical.png");
    let thumbnail_key = format!("tenants/{tenant}/assets/{asset_id}/catalog-thumbnail.png");
    storage
        .put(&canonical_key, &normalized.canonical_png, "image/png")
        .await
        .map_err(|_| internal())?;
    storage
        .put(&thumbnail_key, &normalized.thumbnail_png, "image/png")
        .await
        .map_err(|_| internal())?;
    let canonical_sha = sha256_hex(&normalized.canonical_png);
    let thumbnail_sha = sha256_hex(&normalized.thumbnail_png);
    let canonical_size = i64::try_from(normalized.canonical_png.len()).unwrap_or(i64::MAX);
    let thumbnail_size = i64::try_from(normalized.thumbnail_png.len()).unwrap_or(i64::MAX);
    let width = i32::try_from(normalized.width).unwrap_or(96);
    let height = i32::try_from(normalized.height).unwrap_or(96);
    let source_size = entry.byte_size;
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO assets \
           (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
            source_sha256, source_mime, source_byte_size, label, role, status) \
         VALUES ($1, $2, $3, 'generated', $4, $5, $6, $7, $8, $9, 'icon', 'ready') \
         ON CONFLICT (tenant_id, source_kind, source_id, source_revision) DO NOTHING \
         RETURNING id",
    )
    .bind(asset_id)
    .bind(tenant)
    .bind(actor)
    .bind(CATALOG_ICON_SOURCE_KIND)
    .bind(asset_id)
    .bind(&entry.digest)
    .bind(&entry.mime)
    .bind(source_size)
    .bind(&entry.label)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if inserted.is_none() {
        let existing_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM assets WHERE tenant_id = $1 AND source_kind = $2 AND source_id = $3 \
               AND source_revision = 1",
        )
        .bind(tenant)
        .bind(CATALOG_ICON_SOURCE_KIND)
        .bind(asset_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some(existing_id) = existing_id {
            // Another request created this tenant's builtin record concurrently.
            let _ = existing_id;
            return Ok(asset_id);
        }
    }
    for (variant, sha, size, width_, height_, key_) in [
        (
            "canonical",
            canonical_sha.as_str(),
            canonical_size,
            width,
            height,
            canonical_key.as_str(),
        ),
        (
            "thumbnail",
            thumbnail_sha.as_str(),
            thumbnail_size,
            width,
            height,
            thumbnail_key.as_str(),
        ),
    ] {
        sqlx::query(
            "INSERT INTO asset_renditions \
               (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height, \
                byte_size, sha256, object_key) \
             VALUES ($1, $2, $3, $4, 1, 'image/png', $5, $6, $7, $8, $9) \
             ON CONFLICT (tenant_id, asset_id, variant, normalization_revision) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(asset_id)
        .bind(variant)
        .bind(width_)
        .bind(height_)
        .bind(size)
        .bind(sha)
        .bind(key_)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
    }
    Ok(asset_id)
}

/// Resolves one model storyboard reference (`asset:aN`, `icon:lucide/...` or legacy UUID).
pub(crate) async fn resolve_storyboard_ref(
    tx: &mut TenantTx<'_>,
    storage: &ObjectStore,
    principal: &Principal,
    scope: MotionTurnScope,
    raw: &str,
    field: &str,
) -> Result<Uuid, ApiError> {
    let trimmed = raw.trim();
    if trimmed.starts_with("asset:") {
        if !is_valid_asset_handle(trimmed) {
            return Err(invalid_ref(
                field,
                "invalid_value",
                format!("Invalid asset handle: {trimmed}"),
            ));
        }
        if scope.run_id.is_none() && scope.chat_id.is_none() {
            return Err(invalid_ref(
                field,
                "invalid_value",
                "This asset handle has no active turn in this context.",
            ));
        }
        let resolved = super::turn::resolve_turn_handle(
            tx,
            principal,
            scope.run_id,
            scope.chat_id,
            scope.message_id,
            trimmed,
        )
        .await
        .map_err(|err| map_ref_error(err, field, trimmed))?;
        load_motion_asset_media(
            tx,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            resolved.asset_id,
        )
        .await
        .map_err(|err| map_ref_error(err, field, trimmed))?;
        return Ok(resolved.asset_id);
    }
    if trimmed.starts_with("icon:") {
        if !catalog::is_lucide_icon_key(trimmed) {
            return Err(invalid_ref(
                field,
                "invalid_value",
                format!("Unknown built-in icon: {trimmed}"),
            ));
        }
        let asset_id = ensure_catalog_icon_asset(
            tx,
            storage,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            trimmed,
        )
        .await?;
        load_motion_asset_media(
            tx,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            asset_id,
        )
        .await
        .map_err(|err| map_ref_error(err, field, trimmed))?;
        return Ok(asset_id);
    }
    if let Ok(id) = Uuid::parse_str(trimmed) {
        // A previously resolved shared asset id stays valid on edit; legacy file UUIDs are
        // validated by the existing attachment check after DTO parsing.
        let is_asset: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM assets WHERE tenant_id = $1 AND id = $2)",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if is_asset {
            load_motion_asset_media(
                tx,
                principal.tenant_id.as_uuid(),
                principal.user_id.as_uuid(),
                id,
            )
            .await
            .map_err(|err| map_ref_error(err, field, trimmed))?;
        }
        return Ok(id);
    }
    Err(invalid_ref(
        field,
        "invalid_value",
        format!("Unsupported asset reference: {trimmed}"),
    ))
}

/// Normalizes every `shots[].assetRefs` entry in a storyboard request JSON object.
pub(crate) async fn resolve_storyboard_value_refs(
    tx: &mut TenantTx<'_>,
    storage: &ObjectStore,
    principal: &Principal,
    scope: MotionTurnScope,
    value: &mut Value,
) -> Result<(), ApiError> {
    let Some(shots) = value.get_mut("shots").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for (shot_index, shot) in shots.iter_mut().enumerate() {
        let Some(refs) = shot.get_mut("assetRefs").and_then(Value::as_array_mut) else {
            continue;
        };
        for (ref_index, entry) in refs.iter_mut().enumerate() {
            let field = format!("/shots/{shot_index}/assetRefs/{ref_index}");
            let Some(raw) = entry.as_str() else {
                return Err(invalid_ref(
                    &field,
                    "invalid_value",
                    "Asset references must be strings.",
                ));
            };
            let resolved =
                resolve_storyboard_ref(tx, storage, principal, scope, raw, &field).await?;
            *entry = Value::String(resolved.to_string());
        }
    }
    Ok(())
}

/// Checks whether a UUID names a shared asset row (rather than a legacy chat attachment).
pub(crate) async fn is_shared_asset(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    asset_id: Uuid,
) -> Result<bool, ApiError> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE tenant_id = $1 AND id = $2)")
        .bind(tenant)
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())
}
