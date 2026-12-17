//! Loads and rechecks the immutable inputs of one claimed Motion export attempt (§7, §7.5).

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::ErrorCode;
use agents_motion::{ValidateOptions, validate_scene};
use agents_prism::motion_still_object_key;
use agents_storage::ObjectStore;
use serde_json::Value;

use super::artifacts::sha256_bytes_hex;
use super::export::MotionExportClaim;
use super::export_access::requester_may_access_export;
use super::export_audio::{FrozenExportAudio, verify_export_audio_grant};
use super::export_claim::{AttemptControl, AttemptPoll, stage_gate};
use super::export_identity::{ExportArtifactRow, resolve_saved_export_identity};
use super::export_verify::{JobFailure, failure_from_render, profile_dimensions};
use super::files::{MotionFileError, revalidate_version_files};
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
        // Requester edit access and the live request are required before reading any input.
        if !requester_may_access_export(&mut tx, claim).await? {
            tx.rollback().await?;
            return Ok(InputLoad::Failure(JobFailure::new(
                "motion_invalid",
                "motion_invalid",
                false,
            )));
        }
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
    let scene_bytes = body.as_bytes().to_vec();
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
    {
        let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
        match revalidate_version_files(
            tx.conn(),
            tenant_uuid,
            claim.prism_id,
            claim.version,
            &scene,
        )
        .await
        {
            Ok(_) => {}
            Err(MotionFileError::NotFound) => {
                tx.rollback().await?;
                return Ok(InputLoad::Failure(JobFailure::new(
                    "motion_invalid",
                    "asset_unavailable",
                    false,
                )));
            }
            Err(MotionFileError::Internal) => {
                tx.rollback().await?;
                return Ok(InputLoad::Failure(JobFailure::new(
                    "internal",
                    "encode_failed",
                    true,
                )));
            }
        }
        if claim.audio_config != "none" {
            let (
                Some(file_id),
                Some(source_kind),
                Some(authorized_user_id),
                Some(object_key),
                Some(mime),
                Some(byte_size),
            ) = (
                claim.audio_file_id,
                claim.audio_source_kind.as_deref(),
                claim.audio_authorized_user_id,
                claim.audio_object_key.as_deref(),
                claim.audio_mime.as_deref(),
                claim.audio_byte_size,
            )
            else {
                tx.rollback().await?;
                return Ok(InputLoad::Failure(JobFailure::new(
                    "motion_invalid",
                    "asset_unavailable",
                    false,
                )));
            };
            let frozen = FrozenExportAudio {
                file_id,
                source_kind,
                authorized_user_id,
                config: &claim.audio_config,
                object_key,
                mime,
                byte_size,
                sha256: claim.audio_sha256.as_deref(),
            };
            match verify_export_audio_grant(tx.conn(), tenant_uuid, &frozen).await {
                Ok(()) => {}
                Err(MotionFileError::NotFound) => {
                    tx.rollback().await?;
                    return Ok(InputLoad::Failure(JobFailure::new(
                        "motion_invalid",
                        "asset_unavailable",
                        false,
                    )));
                }
                Err(MotionFileError::Internal) => {
                    tx.rollback().await?;
                    return Ok(InputLoad::Failure(JobFailure::new(
                        "internal",
                        "encode_failed",
                        true,
                    )));
                }
            }
        }
        tx.commit().await?;
    }
    let mapped = artifact
        .as_ref()
        .map(
            |(state, source_sha, font, media, build, engine)| ExportArtifactRow {
                state: state.clone(),
                source_sha256: source_sha.clone(),
                font_manifest_hash: font.clone(),
                normalized_media_sha256: media.clone(),
                build_key: build.clone(),
                engine_fingerprint: engine.clone(),
            },
        );
    let resolved = match resolve_saved_export_identity(
        mapped.as_ref(),
        &claim.manifest_sha256,
        body.as_str(),
        &scene,
        &still_hashes,
        design_snapshot.as_ref(),
    ) {
        Ok(identity) => identity,
        Err(_) => return Ok(load_failure()),
    };
    if resolved.build_key != claim.build_key
        || resolved.engine_fingerprint != claim.engine_fingerprint
    {
        return Ok(load_failure());
    }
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
