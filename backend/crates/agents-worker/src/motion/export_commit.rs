//! Fenced terminal publication of one verified Motion export attempt (§7.9, addendum 19-20).
//!
//! The uploaded staging object becomes visible only in this live transaction, after rechecking
//! the request, requester access, Prism liveness, immutable version, current assets and the
//! recomputed build key. A losing or revoked attempt writes no reference and no usage.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::UserId;
use agents_motion::{ENGINE_FINGERPRINT, ValidateOptions, validate_scene};
use agents_prism::{
    motion_design_revision, motion_export_staging_object_key, motion_media_manifest_sha256,
};
use serde_json::Value;

use super::export::{EXPORT_OUTPUT_TTL_SECS, MotionExportClaim};
use super::export_verify::VerifiedReport;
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
    let fence: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM prism_motion_exports \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
           AND status = 'running' AND attempts = $5 AND lease_token = $6 \
           AND cancel_requested = false AND lease_expires_at > now() \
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
    if fence.is_none() {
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
    );
    let version: Option<VersionRow> = sqlx::query_as(
        "SELECT p.kind, p.deleted_at, v.body_content, v.content_sha256, v.design_snapshot_json \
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
    let Some((kind, deleted_at, body, content_sha, design_snapshot)) = version else {
        return refuse(tx).await;
    };
    if kind != "motion"
        || deleted_at.is_some()
        || content_sha != claim.manifest_sha256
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
    type ArtifactRow = (String, String, Option<String>, Option<String>, String);
    let artifact: Option<ArtifactRow> = sqlx::query_as(
        "SELECT state, font_manifest_hash, normalized_media_sha256, build_key, engine_fingerprint \
         FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_uuid)
    .bind(claim.prism_id)
    .bind(claim.version)
    .fetch_optional(tx.conn())
    .await?;
    let (font_manifest, expected_engine) = match artifact {
        Some((state, font, media, build, engine)) => {
            if state == "ready" {
                let media_ok =
                    media.as_deref() == Some(motion_media_manifest_sha256(&still_hashes).as_str());
                if !media_ok
                    || engine != claim.engine_fingerprint
                    || build.as_deref() != Some(claim.build_key.as_str())
                    || font.is_empty()
                {
                    return refuse(tx).await;
                }
                (font, engine)
            } else {
                (
                    agents_motion::font_manifest_hash(),
                    ENGINE_FINGERPRINT.to_owned(),
                )
            }
        }
        None => (
            agents_motion::font_manifest_hash(),
            ENGINE_FINGERPRINT.to_owned(),
        ),
    };
    if expected_engine != claim.engine_fingerprint {
        return refuse(tx).await;
    }
    let recomputed = agents_prism::motion_build_key(
        body.as_bytes(),
        &scene.assets,
        &still_hashes,
        &font_manifest,
        &motion_design_revision(design_snapshot.as_ref()),
        &claim.engine_fingerprint,
    );
    if recomputed != claim.build_key {
        return refuse(tx).await;
    }
    let updated = sqlx::query(
        "UPDATE prism_motion_exports \
         SET status = 'succeeded', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
             completed_frames = total_frames, error_code = NULL, error_reason = NULL, \
             output_object_key = $7, output_sha256 = $8, output_bytes = $9, \
             output_duration_ms = $10, verification_json = $11, completed_at = now(), \
             output_expired_at = NULL, \
             expires_at = now() + make_interval(secs => $12), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
           AND status = 'running' AND attempts = $5 AND lease_token = $6 \
           AND cancel_requested = false AND lease_expires_at > now()",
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
        "UPDATE prism_motion_export_staging SET state = 'published', updated_at = now() \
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
