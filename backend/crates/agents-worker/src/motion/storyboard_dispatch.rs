//! One consistent storyboard-draft snapshot before model dispatch (§3, addendum 13–14).
//!
//! Revalidates the claimed storyboard, its chat, the acting owner and every referenced file, and
//! projects only allowlisted metadata and design tokens into the prompt.

use std::collections::{BTreeMap, BTreeSet};

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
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

/// Loads actor-authorized, lifecycle-valid attachment metadata from the given connection.
pub(crate) async fn load_asset_meta_actor(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    user_id: Uuid,
    ids: &BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, AssetMeta>, &'static str> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let wanted: Vec<Uuid> = ids.iter().copied().collect();
    let rows: Vec<(Uuid, String, String, i64, String, String)> = sqlx::query_as(
        "SELECT id, filename, mime_type, byte_size, sha256, object_key FROM chat_attachments \
         WHERE tenant_id = $1 AND id = ANY($2) AND user_id = $3 \
           AND NOT is_incognito AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(tenant_id)
    .bind(&wanted)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    if rows.len() != wanted.len() {
        return Err("not_found");
    }
    Ok(rows
        .into_iter()
        .map(|(id, filename, mime, bytes, sha256, object_key)| {
            (
                id,
                AssetMeta {
                    filename,
                    mime,
                    bytes,
                    sha256,
                    object_key,
                },
            )
        })
        .collect())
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
            })
        })
        .collect()
}

pub(crate) async fn load_storyboard_snapshot(
    pool: &DbPool,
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
        "SELECT chat_id, owner_user_id, title, shots_json, audio_json, assumptions_json, \
                design_system_id, design_snapshot_json, model, state, attempts, claimed_at \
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
    let assets = load_asset_meta_actor(tx.conn(), tenant_uuid, user.as_uuid(), &file_ids)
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
        context_text,
    })
}
