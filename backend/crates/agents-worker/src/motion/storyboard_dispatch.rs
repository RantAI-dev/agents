//! One consistent storyboard-draft snapshot before model dispatch (§3, addendum 13–14).
//!
//! Revalidates the claimed storyboard, its chat, the acting owner and every referenced file, and
//! projects only allowlisted metadata and design tokens into the prompt.

use std::collections::{BTreeMap, BTreeSet};

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_storage::ObjectStore;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::storyboard_generate::StoryboardClaim;
use super::switches::MotionSwitches;

#[derive(Debug)]
pub(crate) struct AssetMeta {
    pub(crate) filename: String,
    pub(crate) mime: String,
    pub(crate) bytes: i64,
    pub(crate) sha256: String,
    pub(crate) object_key: String,
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// `Some((asset_id, rendition_id))` for shared assets; `None` for legacy attachments.
    pub(crate) shared: Option<(Uuid, Uuid)>,
}

#[derive(Debug)]
pub(crate) enum SnapshotError {
    Stale {
        code: &'static str,
        diagnostic: &'static str,
    },
    Paused,
    Internal,
}

pub(crate) struct StoryboardDispatch {
    pub(crate) owner_user_id: Uuid,
    pub(crate) title: String,
    pub(crate) design_system_id: Option<Uuid>,
    pub(crate) design_snapshot_json: Option<Value>,
    pub(crate) model: Option<String>,
    pub(crate) assets: BTreeMap<Uuid, AssetMeta>,
    /// Turn-local `asset:aN` handles from the storyboard message mapped to resolved asset ids.
    pub(crate) handles: BTreeMap<String, Uuid>,
    pub(crate) context_text: String,
}

pub(crate) fn storyboard_file_ids(shots: &Value, audio: &Value) -> BTreeSet<Uuid> {
    let mut out = BTreeSet::new();
    if let Some(items) = shots.as_array() {
        for shot in items {
            if let Some(refs) = shot.get("assetRefs").and_then(Value::as_array) {
                for value in refs {
                    if let Some(id) = value.as_str().and_then(|text| Uuid::parse_str(text).ok()) {
                        out.insert(id);
                    }
                }
            }
        }
    }
    if audio.get("choice").and_then(Value::as_str) == Some("licensed")
        && let Some(id) = audio
            .get("fileId")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok())
    {
        out.insert(id);
    }
    out
}

pub(crate) fn normalize_hash(raw: &str) -> Option<String> {
    let value = raw.trim().strip_prefix("sha256:").unwrap_or(raw.trim());
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

async fn shared_asset_exists(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<bool, &'static str> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE tenant_id = $1 AND id = $2)")
        .bind(tenant_id)
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| "internal")
}

async fn load_shared_asset_meta(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    asset_id: Uuid,
) -> Result<AssetMeta, &'static str> {
    let file = super::files::authorize_asset_for_actor(conn, tenant_id, actor, asset_id, None)
        .await
        .map_err(|_| "not_found")?;
    let label: Option<String> =
        sqlx::query_scalar("SELECT label FROM assets WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_id)
            .bind(asset_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|_| "internal")?;
    let rendition_id = file.asset_rendition_id.ok_or("not_found")?;
    let width = i32::try_from(file.width.ok_or("not_found")?).map_err(|_| "not_found")?;
    let height = i32::try_from(file.height.ok_or("not_found")?).map_err(|_| "not_found")?;
    Ok(AssetMeta {
        filename: label.unwrap_or_else(|| "Approved image".to_owned()),
        mime: file.mime,
        bytes: file.byte_size,
        sha256: normalize_hash(file.stored_sha256.as_deref().unwrap_or_default())
            .unwrap_or_default(),
        object_key: file.object_key,
        width,
        height,
        shared: Some((asset_id, rendition_id)),
    })
}

async fn load_legacy_asset_meta(
    conn: &mut PgConnection,
    store: &ObjectStore,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
) -> Result<AssetMeta, &'static str> {
    type Row = (String, String, i64, String, String);
    let row: Option<Row> = sqlx::query_as(
        "SELECT filename, mime_type, byte_size, sha256, object_key FROM chat_attachments \
         WHERE tenant_id = $1 AND id = $2 AND user_id = $3 \
           AND NOT is_incognito AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(tenant_id)
    .bind(file_id)
    .bind(actor)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    let Some((filename, mime, bytes, sha256, object_key)) = row else {
        return Err("not_found");
    };
    let dimensions = store
        .get(&object_key)
        .await
        .ok()
        .and_then(|data| {
            agents_motion::image_normalize::inspect_image(&data)
                .ok()
                .map(|header| (header.width, header.height))
        })
        .unwrap_or((1, 1));
    let width = i32::try_from(dimensions.0).unwrap_or(1);
    let height = i32::try_from(dimensions.1).unwrap_or(1);
    Ok(AssetMeta {
        filename,
        mime,
        bytes,
        sha256: normalize_hash(&sha256).unwrap_or(sha256),
        object_key,
        width,
        height,
        shared: None,
    })
}

/// Loads actor-authorized metadata for shared assets and legacy attachments.
pub(crate) async fn load_asset_meta_actor(
    conn: &mut PgConnection,
    store: &ObjectStore,
    tenant_id: Uuid,
    user_id: Uuid,
    ids: &BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, AssetMeta>, &'static str> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut out = BTreeMap::new();
    for id in ids {
        let is_shared = shared_asset_exists(conn, tenant_id, *id).await?;
        let meta = if is_shared {
            load_shared_asset_meta(conn, tenant_id, user_id, *id).await?
        } else {
            load_legacy_asset_meta(conn, store, tenant_id, user_id, *id).await?
        };
        out.insert(*id, meta);
    }
    Ok(out)
}

pub(crate) fn approved_assets_prompt(meta: &BTreeMap<Uuid, AssetMeta>) -> Vec<Value> {
    meta.iter()
        .map(|(id, asset)| {
            let hash =
                normalize_hash(&asset.sha256).unwrap_or_else(|| asset.sha256.trim().to_owned());
            json!({
                "fileId": id,
                "filename": asset.filename,
                "mime": asset.mime,
                "bytes": asset.bytes,
                "hash": format!("sha256:{hash}"),
                "width": asset.width,
                "height": asset.height,
            })
        })
        .collect()
}

async fn load_storyboard_handles(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    chat_id: Uuid,
    message_id: Uuid,
) -> Result<BTreeMap<String, Uuid>, &'static str> {
    let rows: Vec<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT handle, asset_id FROM turn_assets \
         WHERE tenant_id = $1 AND actor_user_id = $2 AND chat_id = $3 \
           AND allowed_use = 'place' \
           AND (message_id IS NULL OR message_id = $4) \
         ORDER BY created_at DESC, id DESC",
    )
    .bind(tenant_id)
    .bind(actor)
    .bind(chat_id)
    .bind(message_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    let mut map = BTreeMap::new();
    for (handle, asset_id) in rows {
        if let Some(asset_id) = asset_id {
            map.entry(handle).or_insert(asset_id);
        }
    }
    Ok(map)
}

pub(crate) async fn load_storyboard_snapshot(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
) -> Result<StoryboardDispatch, SnapshotError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool
        .begin_tenant_snapshot(tenant, Some(user))
        .await
        .map_err(|_| SnapshotError::Internal)?;
    type Row = (
        Uuid,
        Uuid,
        Uuid,
        String,
        Value,
        Value,
        Value,
        Option<Uuid>,
        Option<Value>,
        Option<String>,
        String,
        i32,
        Option<DateTime<Utc>>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT chat_id, owner_user_id, message_id, title, shots_json, audio_json, \
                assumptions_json, design_system_id, design_snapshot_json, model, state, \
                attempts, claimed_at \
         FROM prism_motion_storyboards WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_uuid)
    .bind(storyboard_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| SnapshotError::Internal)?;
    let Some((
        chat_id,
        owner_user_id,
        message_id,
        title,
        mut shots_json,
        audio_json,
        assumptions_json,
        design_system_id,
        design_snapshot_json,
        model,
        state,
        attempts,
        claimed_at,
    )) = row
    else {
        return Err(SnapshotError::Stale {
            code: "not_found",
            diagnostic: "The storyboard is no longer available.",
        });
    };
    if state != "building"
        || owner_user_id != user.as_uuid()
        || attempts != claim.attempts
        || claimed_at != Some(claim.claimed_at)
    {
        return Err(SnapshotError::Stale {
            code: "conflict",
            diagnostic: "The storyboard changed while its draft was being built.",
        });
    }
    let chat_live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL \
           AND NOT is_incognito)",
    )
    .bind(tenant_uuid)
    .bind(chat_id)
    .bind(user.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| SnapshotError::Internal)?;
    if !chat_live {
        return Err(SnapshotError::Stale {
            code: "not_found",
            diagnostic: "The storyboard chat is no longer available.",
        });
    }
    let file_ids = storyboard_file_ids(&shots_json, &audio_json);
    let assets = load_asset_meta_actor(tx.conn(), store, tenant_uuid, user.as_uuid(), &file_ids)
        .await
        .map_err(|code| {
            if code == "not_found" {
                SnapshotError::Stale {
                    code: "not_found",
                    diagnostic: "An approved asset is no longer available.",
                }
            } else {
                SnapshotError::Internal
            }
        })?;
    let handles =
        load_storyboard_handles(tx.conn(), tenant_uuid, user.as_uuid(), chat_id, message_id)
            .await
            .map_err(|_| SnapshotError::Internal)?;
    if !MotionSwitches::from_env(tenant_uuid).authoring {
        tx.rollback().await.map_err(|_| SnapshotError::Internal)?;
        return Err(SnapshotError::Paused);
    }
    // The editor approves durations. Supply exact offsets so the model never has to sum them.
    let mut duration: i64 = 0;
    for shot in shots_json.as_array_mut().ok_or(SnapshotError::Internal)? {
        let frames = shot
            .get("durationFrames")
            .and_then(Value::as_i64)
            .ok_or(SnapshotError::Internal)?;
        shot.as_object_mut()
            .ok_or(SnapshotError::Internal)?
            .insert("startFrame".to_owned(), json!(duration));
        duration = duration
            .checked_add(frames)
            .ok_or(SnapshotError::Internal)?;
    }
    let context = json!({
        "storyboard": {
            "title": title,
            "shots": shots_json,
            "durationFrames": duration,
            "audio": audio_json,
            "assumptions": assumptions_json,
        },
        "design": agents_sandbox::project_design_tokens(design_snapshot_json.as_ref()),
        "approvedAssets": approved_assets_prompt(&assets),
    });
    let context_text = serde_json::to_string(&context).map_err(|_| SnapshotError::Internal)?;
    tx.commit().await.map_err(|_| SnapshotError::Internal)?;
    Ok(StoryboardDispatch {
        owner_user_id,
        title,
        design_system_id,
        design_snapshot_json,
        model,
        assets,
        handles,
        context_text,
    })
}
