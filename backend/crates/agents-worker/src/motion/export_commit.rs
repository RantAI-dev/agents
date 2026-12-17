//! Fenced terminal publication of one verified Motion export attempt (§7.9, addendum 19-20).
//!
//! The uploaded staging object becomes visible only in this live transaction, after rechecking
//! the request, requester access, Prism liveness, immutable version, current assets and the
//! recomputed build key. A losing or revoked attempt writes no reference and no usage.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::UserId;
use agents_motion::{ValidateOptions, validate_scene};
use agents_prism::motion_export_staging_object_key;
use serde_json::Value;

use super::export::{EXPORT_OUTPUT_TTL_SECS, MotionExportClaim};
use super::export_audio::{FrozenExportAudio, verify_export_audio_grant};
use super::export_identity::{ExportArtifactRow, resolve_saved_export_identity};
use super::export_verify::VerifiedReport;
use super::files::revalidate_version_files;
use crate::WorkerError;

async fn refuse(tx: agents_db::TenantTx<'_>) -> Result<bool, WorkerError> {
    tx.rollback().await?;
    Ok(false)
}

/// Publishes one verified attempt's output only if it still owns a live, uncancelled lease and
/// every authorization, liveness, input and build identity recheck passes.
///
/// # Errors
/// Returns a database error without publishing; teardown is the caller's responsibility.
pub async fn complete_motion_export_success(
    pool: &DbPool,
    claim: &MotionExportClaim,
    output_key: &str,
    output_sha256: &str,
    output_bytes: i64,
    report: &VerifiedReport,
) -> Result<bool, WorkerError> {
    let tenant_uuid = claim.tenant_id.as_uuid();
    let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
    let fence: Option<(Option<chrono::DateTime<chrono::Utc>>,)> = sqlx::query_as(
        "SELECT lease_expires_at FROM prism_motion_exports \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
           AND status = 'running' AND attempts = $5 AND lease_token = $6 \
           AND cancel_requested = false \
         FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.version)
    .bind(claim.attempts)
    .bind(claim.lease_token)
    .fetch_optional(tx.conn())
    .await?;
    let Some((Some(lease_expires_at),)) = fence else {
        return refuse(tx).await;
    };
    let live: bool = sqlx::query_scalar("SELECT $1::timestamptz > clock_timestamp()")
        .bind(lease_expires_at)
        .fetch_one(tx.conn())
        .await?;
    if !live {
        return refuse(tx).await;
    }
    let expected_key = motion_export_staging_object_key(
        &tenant_uuid.to_string(),
        &claim.id.to_string(),
        &claim.lease_token.to_string(),
        output_sha256,
    );
    if output_key != expected_key || output_sha256.len() != 64 || output_bytes <= 0 {
        return refuse(tx).await;
    }
    let staged: Option<Option<String>> = sqlx::query_scalar(
        "SELECT object_key FROM prism_motion_export_staging \
         WHERE tenant_id = $1 AND lease_token = $2 AND export_id = $3 \
           AND prism_id = $4 AND attempt = $5 AND state IN ('active', 'uploading') \
         FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(claim.lease_token)
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.attempts)
    .fetch_optional(tx.conn())
    .await?;
    if staged.flatten().as_deref() != Some(output_key) {
        return refuse(tx).await;
    }
    let request_live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM prism_motion_export_requests \
         WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3 \
           AND cancelled_at IS NULL)",
    )
    .bind(tenant_uuid)
    .bind(claim.id)
    .bind(claim.requester_user_id)
    .fetch_one(tx.conn())
    .await?;
    if !request_live {
        return refuse(tx).await;
    }
    let authz = AuthzRequest {
        user_id: UserId::from_uuid(claim.requester_user_id),
        feature_key: "prisms".to_owned(),
        permission: "prism.edit".to_owned(),
        resource_kind: "prism".to_owned(),
        resource_id: claim.prism_id,
        required_level: AccessLevel::Edit,
        target_org_unit_id: None,
    };
    if !RbacStore::authorize_allowed(&mut tx, &authz)
        .await
        .map_err(WorkerError::Db)?
    {
        return refuse(tx).await;
    }
    type VersionRow = (
        String,
        Option<chrono::DateTime<chrono::Utc>>,
        String,
        String,
        Option<Value>,
        String,
    );
    let version: Option<VersionRow> = sqlx::query_as(
        "SELECT p.kind, p.deleted_at, v.body_content, v.content_sha256, v.design_snapshot_json, \
                v.validation_status \
         FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2",
    )
    .bind(tenant_uuid)
    .bind(claim.prism_id)
    .bind(claim.version)
    .fetch_optional(tx.conn())
    .await?;
    let Some((kind, deleted_at, body, content_sha, design_snapshot, validation_status)) = version
    else {
        return refuse(tx).await;
    };
    if kind != "motion"
        || deleted_at.is_some()
        || content_sha != claim.manifest_sha256
        || validation_status != "ok"
        || validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 }).is_err()
    {
        return refuse(tx).await;
    }
    let still_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT asset_id, sha256 FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_uuid)
    .bind(claim.prism_id)
    .bind(claim.version)
    .fetch_all(tx.conn())
    .await?;
    let still_hashes: BTreeMap<String, String> = still_rows.into_iter().collect();
    let scene = match validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 }) {
        Ok(scene) => scene,
        Err(_) => return refuse(tx).await,
    };
    if scene
        .assets
        .iter()
        .any(|asset| !still_hashes.contains_key(&asset.id))
    {
        return refuse(tx).await;
    }
    if revalidate_version_files(
        tx.conn(),
        tenant_uuid,
        claim.prism_id,
        claim.version,
        &scene,
    )
    .await
    .is_err()
    {
        return refuse(tx).await;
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
            return refuse(tx).await;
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
        if verify_export_audio_grant(tx.conn(), tenant_uuid, &frozen)
            .await
            .is_err()
        {
            return refuse(tx).await;
        }
    }
    type ArtifactRow = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    );
    let artifact: Option<ArtifactRow> = sqlx::query_as(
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
        &body,
        &scene,
        &still_hashes,
        design_snapshot.as_ref(),
    ) {
        Ok(identity) => identity,
        Err(_) => return refuse(tx).await,
    };
    if resolved.build_key != claim.build_key
        || resolved.engine_fingerprint != claim.engine_fingerprint
    {
        return refuse(tx).await;
    }
    let updated = sqlx::query(
        "UPDATE prism_motion_exports \
         SET status = 'succeeded', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
             completed_frames = total_frames, error_code = NULL, error_reason = NULL, \
             output_object_key = $7, output_sha256 = $8, output_bytes = $9, \
             output_duration_ms = $10, verification_json = $11, completed_at = clock_timestamp(), \
             output_expired_at = NULL, \
             expires_at = clock_timestamp() + make_interval(secs => $12), \
             updated_at = clock_timestamp() \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
           AND status = 'running' AND attempts = $5 AND lease_token = $6 \
           AND cancel_requested = false AND lease_expires_at > clock_timestamp()",
    )
    .bind(tenant_uuid)
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.version)
    .bind(claim.attempts)
    .bind(claim.lease_token)
    .bind(output_key)
    .bind(output_sha256)
    .bind(output_bytes)
    .bind(report.duration_ms)
    .bind(&report.sanitized)
    .bind(EXPORT_OUTPUT_TTL_SECS)
    .execute(tx.conn())
    .await?
    .rows_affected();
    if updated != 1 {
        return refuse(tx).await;
    }
    let published = sqlx::query(
        "UPDATE prism_motion_export_staging SET state = 'published', updated_at = clock_timestamp() \
         WHERE tenant_id = $1 AND lease_token = $2 AND export_id = $3 AND object_key = $4 \
           AND state IN ('active', 'uploading')",
    )
    .bind(tenant_uuid)
    .bind(claim.lease_token)
    .bind(claim.id)
    .bind(output_key)
    .execute(tx.conn())
    .await?
    .rows_affected();
    if published != 1 {
        return refuse(tx).await;
    }
    let render_seconds = (report.render_ms + 999) / 1000;
    sqlx::query(
        "INSERT INTO prism_motion_export_usage \
           (tenant_id, export_id, prism_id, version, profile, audio_config, manifest_sha256, \
            build_key, engine_fingerprint, render_ms, render_seconds, output_bytes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant_uuid)
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.version)
    .bind(&claim.profile)
    .bind(&claim.audio_config)
    .bind(&claim.manifest_sha256)
    .bind(&claim.build_key)
    .bind(&claim.engine_fingerprint)
    .bind(report.render_ms)
    .bind(render_seconds)
    .bind(output_bytes)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(true)
}
