//! Durable Motion MP4 export jobs: fair claims, fenced leases, cancellation, retries and output
//! verification (§7.6–§7.9, §8). The API creates jobs; this module and the worker sweep own every
//! claim, heartbeat and terminal write.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use agents_db::DbPool;
use agents_kernel::{ErrorCode, TenantId};
use agents_motion::{ValidateOptions, validate_scene};
use agents_prism::motion_still_object_key;
use agents_storage::ObjectStore;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use uuid::Uuid;

use super::artifacts::sha256_bytes_hex;
use super::due::export_tenants;
use super::export_cleanup as cleanup;
use super::export_verify::{
    JobFailure, VerifiedReport, failure_from_code, failure_from_render, profile_dimensions,
    verify_output_files,
};
use super::render::{render_audio_normalize, render_command, set_permissions, timeout_duration};
use crate::WorkerError;

/// A running export lease longer than this is abandoned and may be reclaimed by recovery.
pub const EXPORT_CLAIM_LEASE_SECS: i64 = 120;
/// Initial attempt plus two retries for transient failures.
pub const EXPORT_ATTEMPT_CAP: i32 = 3;
/// Base retry delay; the SQL retry adds random jitter up to [`EXPORT_RETRY_JITTER_SECS`].
pub const EXPORT_RETRY_BACKOFF_SECS: i64 = 60;
pub const EXPORT_RETRY_JITTER_SECS: i64 = 15;
/// Heartbeat/cancel poll cadence while the isolated child runs.
pub const EXPORT_HEARTBEAT_INTERVAL_MS: u64 = 250;
/// Supervisor cap for one encoded MP4; larger files fail verification.
pub const EXPORT_MAX_OUTPUT_BYTES: usize = 512 * 1024 * 1024;
const EXPORT_OUTPUT_TTL_SECS: i64 = 7 * 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportOutcome {
    Succeeded,
    Failed,
    Retried,
    Cancelled,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportSweepReport {
    pub succeeded: u64,
    pub failed: u64,
    pub retried: u64,
    pub cancelled: u64,
    pub superseded: u64,
}

impl ExportSweepReport {
    fn record(&mut self, outcome: ExportOutcome) {
        match outcome {
            ExportOutcome::Succeeded => self.succeeded += 1,
            ExportOutcome::Failed => self.failed += 1,
            ExportOutcome::Retried => self.retried += 1,
            ExportOutcome::Cancelled => self.cancelled += 1,
            ExportOutcome::Superseded => self.superseded += 1,
        }
    }

    #[must_use]
    pub const fn total(&self) -> u64 {
        self.succeeded + self.failed + self.retried + self.cancelled + self.superseded
    }
}

/// One claimed job. Every worker write fences on `attempts`, `lease_token` and a live lease.
#[derive(Debug, Clone)]
pub struct MotionExportClaim {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub prism_id: Uuid,
    pub version: i32,
    pub requester_user_id: Uuid,
    pub request_id: String,
    pub profile: String,
    pub audio_config: String,
    pub audio_object_key: Option<String>,
    pub audio_mime: Option<String>,
    pub audio_byte_size: Option<i64>,
    pub audio_sha256: Option<String>,
    pub manifest_sha256: String,
    pub build_key: String,
    pub engine_fingerprint: String,
    pub total_frames: i32,
    pub attempts: i32,
    pub lease_token: Uuid,
}

#[derive(Debug, sqlx::FromRow)]
struct ClaimRow {
    id: Uuid,
    prism_id: Uuid,
    version: i32,
    requester_user_id: Uuid,
    request_id: String,
    profile: String,
    audio_config: String,
    audio_object_key: Option<String>,
    audio_mime: Option<String>,
    audio_byte_size: Option<i64>,
    audio_sha256: Option<String>,
    manifest_sha256: String,
    build_key: String,
    engine_fingerprint: String,
    total_frames: i32,
    attempts: i32,
    lease_token: Uuid,
}

impl ClaimRow {
    fn into_claim(self, tenant_id: TenantId) -> MotionExportClaim {
        MotionExportClaim {
            id: self.id,
            tenant_id,
            prism_id: self.prism_id,
            version: self.version,
            requester_user_id: self.requester_user_id,
            request_id: self.request_id,
            profile: self.profile,
            audio_config: self.audio_config,
            audio_object_key: self.audio_object_key,
            audio_mime: self.audio_mime,
            audio_byte_size: self.audio_byte_size,
            audio_sha256: self.audio_sha256,
            manifest_sha256: self.manifest_sha256,
            build_key: self.build_key,
            engine_fingerprint: self.engine_fingerprint,
            total_frames: self.total_frames,
            attempts: self.attempts,
            lease_token: self.lease_token,
        }
    }
}

async fn mark_exhausted_and_cancelled_queued(
    pool: &DbPool,
    tenant: TenantId,
) -> Result<(), WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET status = 'failed', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
             error_code = 'timeout', error_reason = 'timeout', completed_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND status = 'running' \
           AND (lease_expires_at IS NULL OR lease_expires_at <= now()) AND attempts >= $2",
    )
    .bind(tenant_uuid)
    .bind(EXPORT_ATTEMPT_CAP)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET status = 'cancelled', cancel_requested = true, stage = NULL, lease_token = NULL, \
             lease_expires_at = NULL, completed_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND status = 'queued' AND cancel_requested = true",
    )
    .bind(tenant_uuid)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Claims one due or stale-lease export for a tenant under `SKIP LOCKED`. Every claim gets a new
/// attempt number and lease token, which all later writes fence on.
pub async fn claim_motion_export(
    pool: &DbPool,
    tenant: TenantId,
) -> Result<Option<MotionExportClaim>, WorkerError> {
    mark_exhausted_and_cancelled_queued(pool, tenant).await?;
    let tenant_uuid = tenant.as_uuid();
    let token = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let row: Option<ClaimRow> = sqlx::query_as(
        "WITH candidate AS ( \
           SELECT id FROM prism_motion_exports \
           WHERE tenant_id = $1 AND cancel_requested = false AND ( \
             (status = 'queued' AND run_after <= now()) \
             OR (status = 'running' AND attempts < $2 \
                 AND (lease_expires_at IS NULL OR lease_expires_at <= now())) \
           ) \
           ORDER BY created_at ASC, id ASC \
           FOR UPDATE SKIP LOCKED LIMIT 1 \
         ) \
         UPDATE prism_motion_exports e \
         SET status = 'running', stage = 'preparing', cancel_requested = false, \
             attempts = e.attempts + 1, lease_token = $3, \
             lease_expires_at = now() + make_interval(secs => $4), \
             heartbeat_at = now(), started_at = COALESCE(e.started_at, now()), \
             completed_frames = 0, error_code = NULL, error_reason = NULL, updated_at = now() \
         FROM candidate c \
         WHERE e.tenant_id = $1 AND e.id = c.id \
         RETURNING e.id, e.prism_id, e.version, e.requester_user_id, e.request_id, e.profile, \
                   e.audio_config, e.audio_object_key, e.audio_mime, e.audio_byte_size, \
                   e.audio_sha256, e.manifest_sha256, e.build_key, e.engine_fingerprint, \
                   e.total_frames, e.attempts, e.lease_token",
    )
    .bind(tenant_uuid)
    .bind(EXPORT_ATTEMPT_CAP)
    .bind(token)
    .bind(EXPORT_CLAIM_LEASE_SECS)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    if let Some(row) = &row {
        tracing::info!(
            tenant_id = %tenant_uuid,
            export_id = %row.id,
            prism_id = %row.prism_id,
            version = row.version,
            profile = %row.profile,
            attempts = row.attempts,
            "motion export claimed"
        );
    }
    Ok(row.map(|row| row.into_claim(tenant)))
}

async fn heartbeat_export(pool: &DbPool, claim: &MotionExportClaim) -> Result<bool, WorkerError> {
    let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
    let updated = sqlx::query(
        "UPDATE prism_motion_exports \
         SET lease_expires_at = now() + make_interval(secs => $6), heartbeat_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND status = 'running' \
           AND attempts = $4 AND lease_token = $5 AND cancel_requested = false \
           AND lease_expires_at > now() \
         RETURNING id",
    )
    .bind(claim.tenant_id.as_uuid())
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.attempts)
    .bind(claim.lease_token)
    .bind(EXPORT_CLAIM_LEASE_SECS)
    .fetch_optional(tx.conn())
    .await?
    .is_some();
    tx.commit().await?;
    Ok(updated)
}

async fn update_progress(pool: &DbPool, claim: &MotionExportClaim, stage: &str, completed: i32) {
    if !matches!(stage, "preparing" | "rendering" | "encoding" | "verifying") {
        return;
    }
    let Ok(mut tx) = pool.begin_tenant(claim.tenant_id, None).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE prism_motion_exports \
         SET stage = $6, completed_frames = $7, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND status = 'running' \
           AND attempts = $4 AND lease_token = $5 AND cancel_requested = false \
           AND lease_expires_at > now()",
    )
    .bind(claim.tenant_id.as_uuid())
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.attempts)
    .bind(claim.lease_token)
    .bind(stage)
    .bind(completed.clamp(0, claim.total_frames))
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

async fn classify_lost_claim(
    pool: &DbPool,
    tenant: TenantId,
    export_id: Uuid,
) -> Result<ExportOutcome, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(export_id)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(if status.as_deref() == Some("cancelled") {
        ExportOutcome::Cancelled
    } else {
        ExportOutcome::Superseded
    })
}

async fn finish_export_failure(
    pool: &DbPool,
    claim: &MotionExportClaim,
    failure: JobFailure,
) -> Result<ExportOutcome, WorkerError> {
    let tenant_uuid = claim.tenant_id.as_uuid();
    let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
    let outcome = if failure.retryable && claim.attempts < EXPORT_ATTEMPT_CAP {
        let updated = sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'queued', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
                 heartbeat_at = NULL, cancel_requested = false, error_code = NULL, error_reason = NULL, \
                 completed_frames = 0, \
                 run_after = now() + make_interval(secs => $7) \
                   + make_interval(secs => random() * $8), \
                 updated_at = now() \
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
        .bind(EXPORT_RETRY_BACKOFF_SECS)
        .bind(EXPORT_RETRY_JITTER_SECS)
        .execute(tx.conn())
        .await?
        .rows_affected();
        if updated == 1 {
            Some(ExportOutcome::Retried)
        } else {
            None
        }
    } else {
        let updated = sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'failed', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
                 error_code = $7, error_reason = $8, completed_at = now(), updated_at = now() \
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
        .bind(failure.envelope)
        .bind(failure.reason)
        .execute(tx.conn())
        .await?
        .rows_affected();
        if updated == 1 {
            Some(ExportOutcome::Failed)
        } else {
            None
        }
    };
    let status: Option<String> = if outcome.is_none() {
        sqlx::query_scalar(
            "SELECT status FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_uuid)
        .bind(claim.id)
        .fetch_optional(tx.conn())
        .await?
    } else {
        None
    };
    tx.commit().await?;
    let resolved = outcome.unwrap_or_else(|| {
        if status.as_deref() == Some("cancelled") {
            ExportOutcome::Cancelled
        } else {
            ExportOutcome::Superseded
        }
    });
    tracing::warn!(
        tenant_id = %tenant_uuid,
        export_id = %claim.id,
        prism_id = %claim.prism_id,
        version = claim.version,
        profile = %claim.profile,
        attempts = claim.attempts,
        code = failure.envelope,
        reason = failure.reason,
        outcome = ?resolved,
        "motion export attempt failed"
    );
    Ok(resolved)
}

struct LoadedExport {
    scene_bytes: Vec<u8>,
    width: u32,
    height: u32,
    stills: Vec<(String, Vec<u8>)>,
    audio_wav: Option<Vec<u8>>,
}

async fn load_export_inputs(
    pool: &DbPool,
    store: &ObjectStore,
    claim: &MotionExportClaim,
) -> Result<Result<LoadedExport, JobFailure>, WorkerError> {
    let tenant_uuid = claim.tenant_id.as_uuid();
    let tenant_text = tenant_uuid.to_string();
    let row: Option<(String, String, String)> = {
        let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
        let row = sqlx::query_as(
            "SELECT p.kind, v.body_content, v.content_sha256 \
             FROM prisms p \
             JOIN prism_versions v \
               ON v.tenant_id = p.tenant_id AND v.prism_id = p.id AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
        )
        .bind(tenant_uuid)
        .bind(claim.prism_id)
        .bind(claim.version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    let Some((kind, body, content_sha)) = row else {
        return Ok(Err(JobFailure::new(
            "motion_invalid",
            "motion_invalid",
            false,
        )));
    };
    if kind != "motion" || content_sha != claim.manifest_sha256 {
        return Ok(Err(JobFailure::new(
            "motion_invalid",
            "motion_invalid",
            false,
        )));
    }
    let scene_bytes = body.into_bytes();
    let scene = match validate_scene(&scene_bytes, ValidateOptions { max_schema: 2 }) {
        Ok(scene) => scene,
        Err(_) => {
            return Ok(Err(JobFailure::new(
                "motion_invalid",
                "motion_invalid",
                false,
            )));
        }
    };
    match u32::try_from(scene.duration_frames) {
        Ok(frames) if frames > 0 && i32::try_from(frames).ok() == Some(claim.total_frames) => {}
        _ => {
            return Ok(Err(JobFailure::new(
                "motion_invalid",
                "motion_invalid",
                false,
            )));
        }
    }
    let Some((width, height)) = profile_dimensions(&claim.profile, scene.width, scene.height)
    else {
        return Ok(Err(JobFailure::new(
            "motion_invalid",
            "invalid_render_target",
            false,
        )));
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
    let mut still_hashes: BTreeMap<String, String> = still_rows.into_iter().collect();
    let mut stills = Vec::with_capacity(scene.assets.len());
    for asset in &scene.assets {
        let Some(sha) = still_hashes.remove(&asset.id) else {
            return Ok(Err(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        };
        let key = motion_still_object_key(&tenant_text, &sha);
        let bytes = match store.get(&key).await {
            Ok(bytes) => bytes,
            Err(err) if err.code == ErrorCode::NotFound => {
                return Ok(Err(JobFailure::new(
                    "motion_invalid",
                    "asset_unavailable",
                    false,
                )));
            }
            Err(_) => {
                return Ok(Err(JobFailure::new("internal", "encode_failed", true)));
            }
        };
        if sha256_bytes_hex(&bytes) != sha {
            return Ok(Err(JobFailure::new(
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
            return Ok(Err(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        };
        let raw = match store.get(audio_key).await {
            Ok(bytes) => bytes,
            Err(err) if err.code == ErrorCode::NotFound => {
                return Ok(Err(JobFailure::new(
                    "motion_invalid",
                    "asset_unavailable",
                    false,
                )));
            }
            Err(_) => return Ok(Err(JobFailure::new("internal", "encode_failed", true))),
        };
        if claim
            .audio_byte_size
            .is_some_and(|size| i64::try_from(raw.len()).ok() != Some(size))
        {
            return Ok(Err(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        }
        if let Some(expected) = claim.audio_sha256.as_deref()
            && sha256_bytes_hex(&raw) != expected
        {
            return Ok(Err(JobFailure::new(
                "motion_invalid",
                "asset_unavailable",
                false,
            )));
        }
        match render_audio_normalize(&scene_bytes, &raw, &claim.id.to_string(), claim.attempts)
            .await
        {
            Ok(wav) => audio_wav = Some(wav),
            Err(failure) => return Ok(Err(failure_from_render(&failure))),
        }
    }
    Ok(Ok(LoadedExport {
        scene_bytes,
        width,
        height,
        stills,
        audio_wav,
    }))
}

enum ChildRun {
    Exited {
        success: bool,
        code: i32,
        stderr: String,
    },
    CancelledOrLost,
    TimedOut,
}

async fn run_export_child(
    pool: &DbPool,
    claim: &MotionExportClaim,
    in_dir: &Path,
    out_dir: &Path,
) -> Result<ChildRun, WorkerError> {
    let mut render = match render_command(in_dir, out_dir, &claim.id.to_string(), claim.attempts) {
        Ok(command) => command,
        Err(failure) => {
            return Ok(ChildRun::Exited {
                success: false,
                code: 3,
                stderr: failure.code.to_owned(),
            });
        }
    };
    render
        .command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match render.command.spawn() {
        Ok(child) => child,
        Err(_) => {
            return Ok(ChildRun::Exited {
                success: false,
                code: 3,
                stderr: "sandbox_unavailable".to_owned(),
            });
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let progress_task = stdout.map(|stdout| {
        let pool = pool.clone();
        let claim = claim.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut parts = line.split_whitespace();
                let (Some("progress"), Some(stage), Some(done), Some(total)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                if parts.next().is_some() {
                    continue;
                }
                let Ok(done) = done.parse::<i32>() else {
                    continue;
                };
                let Ok(total) = total.parse::<i32>() else {
                    continue;
                };
                if total == claim.total_frames && (0..=total).contains(&done) {
                    update_progress(&pool, &claim, stage, done).await;
                }
            }
        })
    });
    let stderr_task = stderr.map(|stderr| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut collected = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if collected.len() < 4_096 {
                    collected.push_str(&line);
                    collected.push('\n');
                }
            }
            collected
        })
    });
    let mut interval = tokio::time::interval(Duration::from_millis(EXPORT_HEARTBEAT_INTERVAL_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let sleep = tokio::time::sleep(timeout_duration());
    tokio::pin!(sleep);
    let result = loop {
        tokio::select! {
            waited = child.wait() => {
                let (success, code) = match waited {
                    Ok(status) => (status.success(), status.code().unwrap_or(-1)),
                    Err(_) => (false, -1),
                };
                break ChildRun::Exited { success, code, stderr: String::new() };
            }
            _ = interval.tick() => {
                match heartbeat_export(pool, claim).await {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        render.remove_container().await;
                        break ChildRun::CancelledOrLost;
                    }
                }
            }
            () = &mut sleep => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                render.remove_container().await;
                break ChildRun::TimedOut;
            }
        }
    };
    if let Some(task) = progress_task {
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    let stderr = match stderr_task {
        Some(task) => tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    };
    Ok(match result {
        ChildRun::Exited { success, code, .. } => ChildRun::Exited {
            success,
            code,
            stderr,
        },
        other => other,
    })
}

fn prepare_render_dirs(
    root: &Path,
    claim: &MotionExportClaim,
    inputs: &LoadedExport,
) -> Result<(std::path::PathBuf, std::path::PathBuf), JobFailure> {
    let in_dir = root.join("in");
    let out_dir = root.join("out");
    let stills_dir = in_dir.join("stills");
    std::fs::create_dir_all(&stills_dir)
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    std::fs::create_dir_all(&out_dir)
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    std::fs::write(in_dir.join("scene.json"), &inputs.scene_bytes)
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    for (asset_id, png) in &inputs.stills {
        std::fs::write(stills_dir.join(format!("{asset_id}.png")), png)
            .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    }
    if let Some(wav) = inputs.audio_wav.as_deref() {
        std::fs::write(in_dir.join("audio.wav"), wav)
            .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    }
    let job = json!({
        "profile": claim.profile,
        "frames": [0, claim.total_frames],
        "audio": inputs.audio_wav.is_some(),
        "outputs": ["film.mp4", "report.json"],
    });
    std::fs::write(in_dir.join("job.json"), job.to_string())
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    set_permissions(root, 0o755);
    set_permissions(&in_dir, 0o755);
    set_permissions(&stills_dir, 0o755);
    set_permissions(&out_dir, 0o777);
    Ok((in_dir, out_dir))
}

/// Fenced terminal success write shared by the worker and the lease tests. Returns false when the
/// caller no longer owns a live, uncancelled lease; nothing is written and usage is not charged.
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
    let updated = sqlx::query(
        "UPDATE prism_motion_exports \
         SET status = 'succeeded', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
             completed_frames = total_frames, error_code = NULL, error_reason = NULL, \
             output_object_key = $7, output_sha256 = $8, output_bytes = $9, \
             output_duration_ms = $10, verification_json = $11, completed_at = now(), \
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
    if updated == 0 {
        tx.rollback().await?;
        return Ok(false);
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

/// Executes one claimed job, fenced on its lease. All temporary host files are removed on every
/// exit path, including cancellation, timeout and lost-lease supersession.
pub async fn process_claimed_motion_export(
    pool: &DbPool,
    store: &ObjectStore,
    claim: MotionExportClaim,
) -> Result<ExportOutcome, WorkerError> {
    let root =
        std::env::temp_dir().join(format!("rantai-motion-export-{}", Uuid::now_v7().simple()));
    if std::fs::create_dir_all(&root).is_err() {
        return finish_export_failure(
            pool,
            &claim,
            JobFailure::new("internal", "encode_failed", true),
        )
        .await;
    }
    let outcome = process_in_root(pool, store, &claim, &root).await;
    let _ = std::fs::remove_dir_all(&root);
    outcome
}

async fn process_in_root(
    pool: &DbPool,
    store: &ObjectStore,
    claim: &MotionExportClaim,
    root: &Path,
) -> Result<ExportOutcome, WorkerError> {
    let loaded = match load_export_inputs(pool, store, claim).await? {
        Ok(loaded) => loaded,
        Err(failure) => return finish_export_failure(pool, claim, failure).await,
    };
    let (in_dir, out_dir) = match prepare_render_dirs(root, claim, &loaded) {
        Ok(dirs) => dirs,
        Err(failure) => return finish_export_failure(pool, claim, failure).await,
    };
    let run = run_export_child(pool, claim, &in_dir, &out_dir).await?;
    match run {
        ChildRun::CancelledOrLost => classify_lost_claim(pool, claim.tenant_id, claim.id).await,
        ChildRun::TimedOut => {
            finish_export_failure(pool, claim, JobFailure::new("timeout", "timeout", false)).await
        }
        ChildRun::Exited {
            success: false,
            code,
            stderr,
        } => {
            let failure = if code == 3 {
                JobFailure::new("sandbox_unavailable", "sandbox_unavailable", false)
            } else {
                let first = stderr.lines().next().unwrap_or("").trim();
                failure_from_code(if first.is_empty() { "internal" } else { first })
            };
            finish_export_failure(pool, claim, failure).await
        }
        ChildRun::Exited { success: true, .. } => {
            let (film, verified) = match verify_output_files(
                &out_dir,
                claim,
                loaded.width,
                loaded.height,
                loaded.audio_wav.is_some(),
            ) {
                Ok(output) => output,
                Err(failure) => return finish_export_failure(pool, claim, failure).await,
            };
            let sha = sha256_bytes_hex(&film);
            let key = agents_prism::motion_export_object_key(
                &claim.tenant_id.as_uuid().to_string(),
                &claim.id.to_string(),
                &sha,
            );
            let Ok(bytes) = i64::try_from(film.len()) else {
                return finish_export_failure(
                    pool,
                    claim,
                    JobFailure::new("internal", "verify_failed", false),
                )
                .await;
            };
            if store.put(&key, &film, "video/mp4").await.is_err() {
                return finish_export_failure(
                    pool,
                    claim,
                    JobFailure::new("internal", "encode_failed", true),
                )
                .await;
            }
            let completed =
                complete_motion_export_success(pool, claim, &key, &sha, bytes, &verified).await?;
            if completed {
                tracing::info!(
                    tenant_id = %claim.tenant_id.as_uuid(),
                    export_id = %claim.id,
                    prism_id = %claim.prism_id,
                    version = claim.version,
                    profile = %claim.profile,
                    attempts = claim.attempts,
                    frames = claim.total_frames,
                    output_bytes = bytes,
                    render_ms = verified.render_ms,
                    "motion export succeeded"
                );
                Ok(ExportOutcome::Succeeded)
            } else {
                cleanup::discard_unrecorded_output(pool, store, claim.tenant_id, &key).await;
                classify_lost_claim(pool, claim.tenant_id, claim.id).await
            }
        }
    }
}

/// Claims and processes at most one export for one tenant. `Ok(None)` means nothing is due.
pub async fn process_next_motion_export(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
) -> Result<Option<ExportOutcome>, WorkerError> {
    let Some(claim) = claim_motion_export(pool, tenant).await? else {
        return Ok(None);
    };
    Ok(Some(
        process_claimed_motion_export(pool, store, claim).await?,
    ))
}

/// One bounded tick for one tenant: retries queued work, reclaims stale leases and resumes them.
pub async fn sweep_motion_exports_tenant(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<ExportSweepReport, WorkerError> {
    let _ = cleanup::sweep_motion_export_cleanup_tenant(pool, tenant, batch_limit).await?;
    let mut report = ExportSweepReport::default();
    for _ in 0..batch_limit {
        match process_next_motion_export(pool, store, tenant).await? {
            Some(outcome) => report.record(outcome),
            None => break,
        }
    }
    Ok(report)
}

/// Sweeps all tenants in round-robin order; one tenant's failure does not stop the others.
pub async fn sweep_motion_exports(
    pool: &DbPool,
    store: &ObjectStore,
    batch_limit: usize,
) -> Result<ExportSweepReport, WorkerError> {
    if batch_limit == 0 {
        return Ok(ExportSweepReport::default());
    }
    let _ = cleanup::sweep_motion_export_cleanup(pool, batch_limit).await?;
    let tenants = export_tenants(pool).await?;
    let mut report = ExportSweepReport::default();
    let mut remaining = batch_limit;
    while remaining > 0 {
        let mut progressed = false;
        for tenant in &tenants {
            if remaining == 0 {
                break;
            }
            match process_next_motion_export(pool, store, *tenant).await {
                Ok(Some(outcome)) => {
                    report.record(outcome);
                    remaining -= 1;
                    progressed = true;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(
                        tenant_id = %tenant,
                        error = %error,
                        "motion export sweep failed for a tenant"
                    );
                }
            }
        }
        if !progressed {
            break;
        }
    }
    Ok(report)
}
