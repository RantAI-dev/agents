//! Export claim types and the fenced fair-claim selection for Motion MP4 jobs.

use agents_db::DbPool;
use agents_kernel::TenantId;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::export::{EXPORT_ATTEMPT_CAP, EXPORT_CLAIM_LEASE_SECS};
use crate::WorkerError;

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
    pub(super) fn record(&mut self, outcome: ExportOutcome) {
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
    pub audio_file_id: Option<Uuid>,
    pub audio_source_kind: Option<String>,
    pub audio_authorized_user_id: Option<Uuid>,
    pub manifest_sha256: String,
    pub build_key: String,
    pub engine_fingerprint: String,
    pub total_frames: i32,
    pub attempts: i32,
    pub lease_token: Uuid,
    /// Milliseconds from job creation to its first claim, for the pilot scorecard.
    pub queue_ms: i64,
}

/// Outcome of one lease heartbeat and cancellation poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttemptPoll {
    Live,
    CancelledOrLost,
    TimedOut,
}

/// One export attempt's single deadline, heartbeat and cancellation probe.
pub(crate) struct AttemptControl<'a> {
    pub(crate) pool: &'a DbPool,
    pub(crate) claim: &'a MotionExportClaim,
    pub(crate) deadline: tokio::time::Instant,
}

impl AttemptControl<'_> {
    pub(crate) async fn poll(&self) -> Result<AttemptPoll, WorkerError> {
        if tokio::time::Instant::now() >= self.deadline {
            return Ok(AttemptPoll::TimedOut);
        }
        if heartbeat_export(self.pool, self.claim).await? {
            Ok(AttemptPoll::Live)
        } else {
            Ok(AttemptPoll::CancelledOrLost)
        }
    }
}

/// Polls the single attempt deadline/heartbeat, with an optional debug-only stage barrier for
/// integration tests to cancel at a named phase boundary.
pub(crate) async fn stage_gate(
    stage: &str,
    control: &AttemptControl<'_>,
) -> Result<AttemptPoll, WorkerError> {
    #[cfg(debug_assertions)]
    {
        let pause_dir =
            std::env::var_os("MOTION_EXPORT_TEST_PAUSE_DIR").map(std::path::PathBuf::from);
        let pause_stage = std::env::var("MOTION_EXPORT_TEST_PAUSE_STAGE").ok();
        if let Some(dir) = pause_dir
            && pause_stage.as_deref() == Some(stage)
        {
            let marker = dir.join(format!("{stage}.reached"));
            let release = dir.join(format!("{stage}.release"));
            if !marker.exists() {
                let _ = std::fs::write(&marker, b"1");
                loop {
                    let poll = control.poll().await?;
                    if poll != AttemptPoll::Live {
                        return Ok(poll);
                    }
                    if release.exists() {
                        return Ok(poll);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = stage;
    control.poll().await
}

/// Locks one live attempt row, then asks the database wall clock whether its lease is still live
/// after any lock wait. `now()` is transaction-start time and would let a stalled transaction
/// publish or renew past expiry.
async fn lock_live_attempt(
    conn: &mut sqlx::PgConnection,
    claim: &MotionExportClaim,
) -> Result<bool, WorkerError> {
    let lease: Option<(Option<DateTime<Utc>>,)> = sqlx::query_as(
        "SELECT lease_expires_at FROM prism_motion_exports \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND status = 'running' \
           AND attempts = $4 AND lease_token = $5 AND cancel_requested = false \
         FOR UPDATE",
    )
    .bind(claim.tenant_id.as_uuid())
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.attempts)
    .bind(claim.lease_token)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((Some(lease_expires_at),)) = lease else {
        return Ok(false);
    };
    sqlx::query_scalar("SELECT $1::timestamptz > clock_timestamp()")
        .bind(lease_expires_at)
        .fetch_one(&mut *conn)
        .await
        .map_err(WorkerError::Sqlx)
}

/// Renews one live attempt's lease heartbeat; `false` means cancel, loss or wall-clock expiry.
pub async fn heartbeat_export(
    pool: &DbPool,
    claim: &MotionExportClaim,
) -> Result<bool, WorkerError> {
    let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
    if !lock_live_attempt(tx.conn(), claim).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE prism_motion_exports \
         SET lease_expires_at = clock_timestamp() + make_interval(secs => $6), \
             heartbeat_at = clock_timestamp(), updated_at = clock_timestamp() \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND status = 'running' \
           AND attempts = $4 AND lease_token = $5 AND cancel_requested = false \
           AND lease_expires_at > clock_timestamp() \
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

/// Records one live attempt's bounded progress under the same wall-clock lease fence.
pub async fn update_progress(
    pool: &DbPool,
    claim: &MotionExportClaim,
    stage: &str,
    completed: i32,
) {
    if !matches!(stage, "preparing" | "rendering" | "encoding" | "verifying") {
        return;
    }
    let Ok(mut tx) = pool.begin_tenant(claim.tenant_id, None).await else {
        return;
    };
    let Ok(live) = lock_live_attempt(tx.conn(), claim).await else {
        let _ = tx.rollback().await;
        return;
    };
    if !live {
        let _ = tx.rollback().await;
        return;
    }
    let _ = sqlx::query(
        "UPDATE prism_motion_exports \
         SET stage = $6, completed_frames = $7, updated_at = clock_timestamp() \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND status = 'running' \
           AND attempts = $4 AND lease_token = $5 AND cancel_requested = false \
           AND lease_expires_at > clock_timestamp()",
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
    audio_file_id: Option<Uuid>,
    audio_source_kind: Option<String>,
    audio_authorized_user_id: Option<Uuid>,
    manifest_sha256: String,
    build_key: String,
    engine_fingerprint: String,
    total_frames: i32,
    attempts: i32,
    lease_token: Uuid,
    created_at: DateTime<Utc>,
    started_at: DateTime<Utc>,
}

impl ClaimRow {
    fn into_claim(self, tenant_id: TenantId) -> MotionExportClaim {
        let queue_ms = (self.started_at - self.created_at)
            .num_milliseconds()
            .max(0);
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
            audio_file_id: self.audio_file_id,
            audio_source_kind: self.audio_source_kind,
            audio_authorized_user_id: self.audio_authorized_user_id,
            manifest_sha256: self.manifest_sha256,
            build_key: self.build_key,
            engine_fingerprint: self.engine_fingerprint,
            total_frames: self.total_frames,
            attempts: self.attempts,
            lease_token: self.lease_token,
            queue_ms,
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
           AND (lease_expires_at IS NULL OR lease_expires_at <= clock_timestamp()) AND attempts >= $2",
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
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).export {
        return Ok(None);
    }
    mark_exhausted_and_cancelled_queued(pool, tenant).await?;
    let tenant_uuid = tenant.as_uuid();
    let token = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let row: Option<ClaimRow> = sqlx::query_as(
        "WITH candidate AS ( \
           SELECT id FROM prism_motion_exports \
           WHERE tenant_id = $1 AND cancel_requested = false AND ( \
             (status = 'queued' AND run_after <= clock_timestamp()) \
             OR (status = 'running' AND attempts < $2 \
                 AND (lease_expires_at IS NULL OR lease_expires_at <= clock_timestamp())) \
           ) \
           ORDER BY created_at ASC, id ASC \
           FOR UPDATE SKIP LOCKED LIMIT 1 \
         ) \
         UPDATE prism_motion_exports e \
         SET status = 'running', stage = 'preparing', cancel_requested = false, \
             attempts = e.attempts + 1, lease_token = $3, \
             lease_expires_at = clock_timestamp() + make_interval(secs => $4), \
             heartbeat_at = clock_timestamp(), started_at = COALESCE(e.started_at, clock_timestamp()), \
             completed_frames = 0, error_code = NULL, error_reason = NULL, updated_at = clock_timestamp() \
         FROM candidate c \
         WHERE e.tenant_id = $1 AND e.id = c.id \
         RETURNING e.id, e.prism_id, e.version, e.requester_user_id, e.request_id, e.profile, \
                   e.audio_config, e.audio_object_key, e.audio_mime, e.audio_byte_size, \
                   e.audio_sha256, e.audio_file_id, e.audio_source_kind, e.audio_authorized_user_id, \
                   e.manifest_sha256, e.build_key, e.engine_fingerprint, \
                   e.total_frames, e.attempts, e.lease_token, e.created_at, e.started_at",
    )
    .bind(tenant_uuid)
    .bind(EXPORT_ATTEMPT_CAP)
    .bind(token)
    .bind(EXPORT_CLAIM_LEASE_SECS)
    .fetch_optional(tx.conn())
    .await?;
    if let Some(row) = &row {
        sqlx::query(
            "INSERT INTO prism_motion_export_staging \
               (tenant_id, prism_id, export_id, attempt, lease_token, state, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, 'active', now(), now())",
        )
        .bind(tenant_uuid)
        .bind(row.prism_id)
        .bind(row.id)
        .bind(row.attempts)
        .bind(row.lease_token)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO motion_export_tenant_service (tenant_id, last_served_at, updated_at) \
             VALUES ($1, now(), now()) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               last_served_at = now(), updated_at = now()",
        )
        .bind(tenant_uuid)
        .execute(tx.conn())
        .await?;
    }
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
