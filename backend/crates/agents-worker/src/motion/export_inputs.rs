//! Loads and rechecks the immutable inputs of one claimed Motion export attempt (§7, §7.5).

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::ErrorCode;
use agents_motion::{ENGINE_FINGERPRINT, ValidateOptions, validate_scene};
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256, motion_still_object_key,
};
use agents_storage::ObjectStore;
use serde_json::Value;

use super::artifacts::sha256_bytes_hex;
use super::export::MotionExportClaim;
use super::export_claim::{AttemptControl, AttemptPoll, stage_gate};
use super::export_verify::{JobFailure, failure_from_render, profile_dimensions};
use super::render::{RenderFailure, render_audio_normalize};
use crate::WorkerError;

pub(crate) struct LoadedExport {
    pub(crate) scene_bytes: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stills: Vec<(String, Vec<u8>)>,
    pub(crate) audio_wav: Option<Vec<u8>>,
}

pub(crate) enum InputLoad {
    Loaded(LoadedExport),
    Failure(JobFailure),
    CancelledOrLost,
}

fn load_failure() -> InputLoad {
    InputLoad::Failure(JobFailure::new("motion_invalid", "motion_invalid", false))
}

pub(crate) async fn load_export_inputs(
    pool: &DbPool,
    store: &ObjectStore,
    claim: &MotionExportClaim,
    control: &AttemptControl<'_>,
) -> Result<InputLoad, WorkerError> {
    let tenant_uuid = claim.tenant_id.as_uuid();
    let tenant_text = tenant_uuid.to_string();
    type VersionRow = (
        String,
        Option<chrono::DateTime<chrono::Utc>>,
        String,
        String,
        Option<Value>,
        String,
    );
    let row: Option<VersionRow> = {
        let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
        let row = sqlx::query_as(
            "SELECT p.kind, p.deleted_at, v.body_content, v.content_sha256, v.design_snapshot_json, \
                    v.validation_status \
             FROM prisms p \
             JOIN prism_versions v \
               ON v.tenant_id = p.tenant_id AND v.prism_id = p.id AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2",
        )
        .bind(tenant_uuid)
        .bind(claim.prism_id)
        .bind(claim.version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    let Some((kind, deleted_at, body, content_sha, design_snapshot, validation_status)) = row
    else {
        return Ok(load_failure());
    };
    if kind != "motion"
        || deleted_at.is_some()
        || content_sha != claim.manifest_sha256
        || validation_status != "ok"
    {
        return Ok(load_failure());
    }
    let scene_bytes = body.into_bytes();
    let scene = match validate_scene(&scene_bytes, ValidateOptions { max_schema: 2 }) {
        Ok(scene) => scene,
        Err(_) => return Ok(load_failure()),
    };
    match u32::try_from(scene.duration_frames) {
        Ok(frames) if frames > 0 && i32::try_from(frames).ok() == Some(claim.total_frames) => {}
        _ => return Ok(load_failure()),
    }
    let Some((width, height)) = profile_dimensions(&claim.profile, scene.width, scene.height)
    else {
        return Ok(InputLoad::Failure(JobFailure::new(
            "motion_invalid",
            "invalid_render_target",
            false,
        )));
    };
    type ArtifactRow = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    );
    let artifact: Option<ArtifactRow> = {
        let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
        let row = sqlx::query_as(
            "SELECT state, source_sha256, font_manifest_hash, normalized_media_sha256, \
                    build_key, engine_fingerprint \
             FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant_uuid)
        .bind(claim.prism_id)
        .bind(claim.version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    let (font_manifest, saved_media) = match artifact {
        Some((state, source_sha, font, media, build, engine)) if state == "ready" => {
            if source_sha != claim.manifest_sha256
                || engine != claim.engine_fingerprint
                || build.as_deref() != Some(claim.build_key.as_str())
                || font.is_empty()
            {
                return Ok(load_failure());
            }
            (font, media)
        }
        Some(_) | None => {
            if claim.engine_fingerprint != ENGINE_FINGERPRINT {
                return Ok(load_failure());
            }
            (agents_motion::font_manifest_hash(), None)
        }
    };
    let still_rows: Vec<(String, String)> = {
        let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
        let rows = sqlx::query_as(
            "SELECT asset_id, sha256 FROM prism_motion_stills \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant_uuid)
        .bind(claim.prism_id)
        .bind(claim.version)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        rows
    };
    let still_hashes: BTreeMap<String, String> = still_rows.into_iter().collect();
    let mut remaining_hashes = still_hashes.clone();
    let mut stills = Vec::with_capacity(scene.assets.len());
    for asset in &scene.assets {
        let Some(sha) = remaining_hashes.remove(&asset.id) else {
            return Ok(InputLoad::Failure(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        };
        let key = motion_still_object_key(&tenant_text, &sha);
        let bytes = match store.get(&key).await {
            Ok(bytes) => bytes,
            Err(err) if err.code == ErrorCode::NotFound => {
                return Ok(InputLoad::Failure(JobFailure::new(
                    "motion_invalid",
                    "asset_unavailable",
                    false,
                )));
            }
            Err(_) => {
                return Ok(InputLoad::Failure(JobFailure::new(
                    "internal",
                    "encode_failed",
                    true,
                )));
            }
        };
        if sha256_bytes_hex(&bytes) != sha {
            return Ok(InputLoad::Failure(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        }
        stills.push((asset.id.clone(), bytes));
    }
    let media_sha = motion_media_manifest_sha256(&still_hashes);
    let recomputed = motion_build_key(
        &scene_bytes,
        &scene.assets,
        &still_hashes,
        &font_manifest,
        &motion_design_revision(design_snapshot.as_ref()),
        &claim.engine_fingerprint,
    );
    if recomputed != claim.build_key
        || saved_media
            .as_deref()
            .is_some_and(|saved| saved != media_sha)
    {
        return Ok(load_failure());
    }
    let mut audio_wav = None;
    if claim.audio_config != "none" {
        let Some(audio_key) = claim.audio_object_key.as_deref() else {
            return Ok(InputLoad::Failure(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        };
        let raw = match store.get(audio_key).await {
            Ok(bytes) => bytes,
            Err(err) if err.code == ErrorCode::NotFound => {
                return Ok(InputLoad::Failure(JobFailure::new(
                    "motion_invalid",
                    "asset_unavailable",
                    false,
                )));
            }
            Err(_) => {
                return Ok(InputLoad::Failure(JobFailure::new(
                    "internal",
                    "encode_failed",
                    true,
                )));
            }
        };
        if claim
            .audio_byte_size
            .is_some_and(|size| i64::try_from(raw.len()).ok() != Some(size))
        {
            return Ok(InputLoad::Failure(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        }
        if let Some(expected) = claim.audio_sha256.as_deref()
            && sha256_bytes_hex(&raw) != expected
        {
            return Ok(InputLoad::Failure(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        }
        match stage_gate("normalize", control).await? {
            AttemptPoll::Live => {}
            AttemptPoll::CancelledOrLost => return Ok(InputLoad::CancelledOrLost),
            AttemptPoll::TimedOut => {
                return Ok(InputLoad::Failure(JobFailure::new(
                    "timeout", "timeout", false,
                )));
            }
        }
        match render_audio_normalize(
            &scene_bytes,
            &raw,
            &claim.id.to_string(),
            claim.attempts,
            &claim.engine_fingerprint,
            control,
        )
        .await
        {
            Ok(wav) => audio_wav = Some(wav),
            Err(RenderFailure { code: "cancelled" }) => return Ok(InputLoad::CancelledOrLost),
            Err(RenderFailure { code: "timeout" }) => {
                return Ok(InputLoad::Failure(JobFailure::new(
                    "timeout", "timeout", false,
                )));
            }
            Err(failure) => return Ok(InputLoad::Failure(failure_from_render(&failure))),
        }
    }
    Ok(InputLoad::Loaded(LoadedExport {
        scene_bytes,
        width,
        height,
        stills,
        audio_wav,
    }))
}
