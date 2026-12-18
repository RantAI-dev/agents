//! Pre-publication render proof for Motion storyboard drafts (§3, §7.5).
//!
//! A draft is only saved after its scene has rendered through the isolated prepare child, its
//! assets were decoded and normalized, and the proof bytes are stored. Unavailable or corrupt
//! media therefore leaves no Prism version behind.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::{ErrorCode, TenantId, UserId};
use agents_motion::{Scene, Stills};
use agents_prism::{motion_poster_object_key, motion_still_object_key, scene_build_key};
use agents_storage::ObjectStore;
use uuid::Uuid;

use super::artifacts::{normalize_declared_hash, poster_dimensions, sha256_bytes_hex};
use super::render::render_prepare;
use super::storyboard_dispatch::AssetMeta;

#[derive(Debug)]
pub(crate) struct StoryboardMediaProof {
    pub(crate) poster_sha256: String,
    pub(crate) poster_width: u32,
    pub(crate) poster_height: u32,
    pub(crate) still_rows: Vec<(String, String, String, i64, i64, i64)>,
    pub(crate) build_key: String,
}

pub(crate) async fn revalidate_assets(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    scene: &Scene,
    assets: &BTreeMap<Uuid, AssetMeta>,
) -> Result<(), &'static str> {
    let mut tx = pool
        .begin_tenant_snapshot(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    for asset in &scene.assets {
        let file_id = Uuid::parse_str(asset.file_id.trim()).map_err(|_| "asset_unavailable")?;
        let Some(expected) = assets.get(&file_id) else {
            return Err("asset_unavailable");
        };
        if let Some((asset_id, rendition_id)) = expected.shared {
            let file = super::files::authorize_asset_for_actor(
                tx.conn(),
                tenant.as_uuid(),
                user.as_uuid(),
                asset_id,
                Some(rendition_id),
            )
            .await
            .map_err(|_| "asset_unavailable")?;
            let stored = file
                .stored_sha256
                .as_deref()
                .and_then(normalize_declared_hash)
                .ok_or("asset_unavailable")?;
            let expected_sha =
                normalize_declared_hash(&expected.sha256).ok_or("asset_unavailable")?;
            if file.file_id != file_id
                || file.asset_rendition_id != Some(rendition_id)
                || !file.mime.eq_ignore_ascii_case(&expected.mime)
                || file.byte_size != expected.bytes
                || stored != expected_sha
                || file.width != u32::try_from(expected.width).ok()
                || file.height != u32::try_from(expected.height).ok()
            {
                return Err("asset_unavailable");
            }
            continue;
        }
        let row: Option<(String, String, i64, String)> = sqlx::query_as(
            "SELECT filename, mime_type, byte_size, sha256 FROM chat_attachments \
             WHERE tenant_id = $1 AND id = $2 AND user_id = $3 \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(tenant.as_uuid())
        .bind(file_id)
        .bind(user.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        let Some((filename, mime, bytes, sha)) = row else {
            return Err("asset_unavailable");
        };
        if filename != expected.filename
            || mime != expected.mime
            || bytes != expected.bytes
            || normalize_declared_hash(&sha).as_deref() != Some(expected.sha256.as_str())
        {
            return Err("asset_unavailable");
        }
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "draft media proof needs the tenant actor, parsed scene, pinned assets and attempt id"
)]
pub(crate) async fn prepare_storyboard_media(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    attempt: i32,
    body: &str,
    scene: &Scene,
    assets: &BTreeMap<Uuid, AssetMeta>,
    design_snapshot: Option<&serde_json::Value>,
) -> Result<StoryboardMediaProof, &'static str> {
    revalidate_assets(pool, tenant, user, scene, assets).await?;
    let Some((poster_width, poster_height)) = poster_dimensions(scene.width, scene.height) else {
        return Err("invalid_render_target");
    };
    let mut sources = Vec::with_capacity(scene.assets.len());
    for asset in &scene.assets {
        let file_id = Uuid::parse_str(asset.file_id.trim()).map_err(|_| "asset_unavailable")?;
        let meta = assets.get(&file_id).ok_or("asset_unavailable")?;
        let expected_hash = normalize_declared_hash(&asset.hash).ok_or("asset_unavailable")?;
        let meta_hash = normalize_declared_hash(&meta.sha256).ok_or("asset_unavailable")?;
        if asset.mime != meta.mime
            || i64::try_from(asset.bytes).ok() != Some(meta.bytes)
            || meta_hash != expected_hash
            || i32::try_from(asset.width).ok() != Some(meta.width)
            || i32::try_from(asset.height).ok() != Some(meta.height)
        {
            return Err("asset_unavailable");
        }
        let bytes = store.get(&meta.object_key).await.map_err(|error| {
            if error.code == ErrorCode::NotFound {
                "asset_unavailable"
            } else {
                "internal"
            }
        })?;
        if bytes.len() as u64 != asset.bytes || sha256_bytes_hex(&bytes) != expected_hash {
            return Err("asset_unavailable");
        }
        sources.push((asset.id.clone(), bytes));
    }
    let prepared = render_prepare(
        body.as_bytes(),
        &sources,
        &format!("storyboard-{storyboard_id}"),
        attempt,
        agents_motion::ENGINE_FINGERPRINT,
    )
    .await
    .map_err(|failure| failure.code)?;
    if prepared.stills.len() != scene.assets.len() {
        return Err("verify_failed");
    }
    let mut check_stills = Stills::new();
    let mut still_hashes = BTreeMap::new();
    let mut still_rows = Vec::new();
    let mut put_stills: Vec<(String, Vec<u8>)> = Vec::new();
    let tenant_text = tenant.as_uuid().to_string();
    for (asset, normalized) in scene.assets.iter().zip(prepared.stills.iter()) {
        if normalized.asset_id != asset.id {
            return Err("verify_failed");
        }
        if check_stills
            .insert_png(&asset.id, &normalized.png, asset.width, asset.height)
            .is_err()
        {
            return Err("asset_unavailable");
        }
        let sha = sha256_bytes_hex(&normalized.png);
        still_hashes.insert(asset.id.clone(), sha.clone());
        still_rows.push((
            asset.id.clone(),
            asset.hash.clone(),
            sha.clone(),
            i64::from(asset.width),
            i64::from(asset.height),
            i64::try_from(normalized.png.len()).unwrap_or(0),
        ));
        put_stills.push((
            motion_still_object_key(&tenant_text, &sha),
            normalized.png.clone(),
        ));
    }
    if check_stills
        .insert_png("__poster__", &prepared.poster, poster_width, poster_height)
        .is_err()
    {
        return Err("verify_failed");
    }
    for (key, png) in &put_stills {
        store
            .put(key, png, "image/png")
            .await
            .map_err(|_| "internal")?;
    }
    let poster_sha256 = sha256_bytes_hex(&prepared.poster);
    store
        .put(
            &motion_poster_object_key(&tenant_text, &poster_sha256),
            &prepared.poster,
            "image/png",
        )
        .await
        .map_err(|_| "internal")?;
    let build_key = scene_build_key(scene, body.as_bytes(), &still_hashes, design_snapshot);
    Ok(StoryboardMediaProof {
        poster_sha256,
        poster_width,
        poster_height,
        still_rows,
        build_key,
    })
}
