//! Bounded recovery sweep for Motion artifacts and comment placements (§7, §8).
//!
//! Safe to run from any number of workers and beside the API fast path: claimant selection and
//! writes are both fenced on the artifact claim.

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_storage::ObjectStore;
use uuid::Uuid;

use super::artifacts::{
    ARTIFACT_ATTEMPT_CAP, ARTIFACT_CLAIM_LEASE_SECS, ARTIFACT_RETRY_BACKOFF_SECS, RenderOutcome,
    render_motion_proposal_artifacts,
};
use super::due::motion_tenants;
use super::mapping::map_motion_placements;
use super::version_artifacts::render_motion_artifacts;
use crate::WorkerError;

/// Versions considered per tenant and tick for each half of the sweep.
pub const DEFAULT_BATCH_LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionSweepReport {
    pub rendered: u64,
    pub skipped: u64,
    pub failed: u64,
    pub mapped: u64,
    pub proposal_rendered: u64,
    pub proposal_skipped: u64,
    pub proposal_failed: u64,
    pub proposal_ready: u64,
}

/// Sweeps the tenants with due work; one tenant's failure is logged and does not stop the others.
///
/// # Errors
/// Returns a database error when the tenant list cannot be read.
pub async fn sweep_motion(
    pool: &DbPool,
    store: &ObjectStore,
    batch_limit: usize,
) -> Result<MotionSweepReport, WorkerError> {
    let tenants = motion_tenants(pool).await?;
    let mut total = MotionSweepReport::default();
    for tenant in tenants {
        match sweep_motion_tenant(pool, store, tenant, batch_limit).await {
            Ok(report) => {
                total.rendered += report.rendered;
                total.skipped += report.skipped;
                total.failed += report.failed;
                total.mapped += report.mapped;
                total.proposal_rendered += report.proposal_rendered;
                total.proposal_skipped += report.proposal_skipped;
                total.proposal_failed += report.proposal_failed;
                total.proposal_ready += report.proposal_ready;
            }
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "motion sweep failed for a tenant");
            }
        }
    }
    Ok(total)
}

/// One bounded tick for one tenant. Runs under tenant-scoped RLS on whichever role the pool uses.
///
/// # Errors
/// Returns a database error when candidate selection or a write fails.
pub async fn sweep_motion_tenant(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<MotionSweepReport, WorkerError> {
    if batch_limit == 0 {
        return Ok(MotionSweepReport::default());
    }
    let mut report = MotionSweepReport::default();
    let candidates = artifact_candidates(pool, tenant, batch_limit).await?;
    render_version_candidates(pool, store, tenant, candidates, &mut report).await;
    // Re-arm only after ordinary due work ran, so a freshly recovered peer for the same retained
    // engine can prove availability to exhausted rows in this same tick.
    let rearmed =
        super::rearm::rearm_unavailable_artifacts(pool, store, tenant, batch_limit).await?;
    render_version_candidates(pool, store, tenant, rearmed, &mut report).await;
    for (prism_id, version) in mapping_candidates(pool, tenant, batch_limit).await? {
        match map_motion_placements(pool, tenant, prism_id, version).await {
            Ok(mapped) => report.mapped += mapped,
            Err(error) => {
                tracing::warn!(
                    tenant_id = %tenant,
                    prism_id = %prism_id,
                    version,
                    error = %error,
                    "motion placement recovery failed; it will be retried"
                );
            }
        }
    }
    if super::switches::MotionSwitches::from_env(tenant.as_uuid()).proposals {
        for (prism_id, proposal_id) in proposal_candidates(pool, tenant, batch_limit).await? {
            match render_motion_proposal_artifacts(pool, store, tenant, prism_id, proposal_id).await
            {
                Ok(RenderOutcome::Rendered) => report.proposal_rendered += 1,
                Ok(RenderOutcome::Skipped | RenderOutcome::Superseded) => {
                    report.proposal_skipped += 1;
                }
                Err(code) => {
                    report.proposal_failed += 1;
                    tracing::warn!(
                        tenant_id = %tenant,
                        prism_id = %prism_id,
                        proposal_id = %proposal_id,
                        code,
                        "motion proposal still recovery failed; it will be retried"
                    );
                }
            }
        }
        for (prism_id, proposal_id) in ready_proof_candidates(pool, tenant, batch_limit).await? {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            match super::proposal_verify::promote_verified_proposal(
                tx.conn(),
                tenant.as_uuid(),
                prism_id,
                proposal_id,
            )
            .await
            {
                Ok(true) => {
                    report.proposal_ready += 1;
                    tx.commit().await?;
                }
                Ok(false) => {
                    tx.rollback().await?;
                }
                Err(_) => {
                    tx.rollback().await?;
                }
            }
        }
    }
    Ok(report)
}

/// Maps missing comment placements even when object storage is not configured.
///
/// # Errors
/// Returns a database error when tenant discovery or mapping fails.
pub async fn sweep_motion_mapping(
    pool: &DbPool,
    batch_limit: usize,
) -> Result<MotionSweepReport, WorkerError> {
    let tenants = motion_tenants(pool).await?;
    let mut total = MotionSweepReport::default();
    for tenant in tenants {
        match sweep_motion_mapping_tenant(pool, tenant, batch_limit).await {
            Ok(report) => total.mapped += report.mapped,
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "motion mapping sweep failed for a tenant");
            }
        }
    }
    Ok(total)
}

/// Maps missing placements for one tenant without touching object storage.
///
/// # Errors
/// Returns a database error when candidate selection or mapping fails.
pub async fn sweep_motion_mapping_tenant(
    pool: &DbPool,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<MotionSweepReport, WorkerError> {
    let mut report = MotionSweepReport::default();
    if batch_limit == 0 {
        return Ok(report);
    }
    for (prism_id, version) in mapping_candidates(pool, tenant, batch_limit).await? {
        match map_motion_placements(pool, tenant, prism_id, version).await {
            Ok(mapped) => report.mapped += mapped,
            Err(error) => {
                tracing::warn!(
                    tenant_id = %tenant,
                    prism_id = %prism_id,
                    version,
                    error = %error,
                    "motion placement recovery failed; it will be retried"
                );
            }
        }
    }
    Ok(report)
}

async fn render_version_candidates(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    candidates: Vec<(Uuid, i32)>,
    report: &mut MotionSweepReport,
) {
    for (prism_id, version) in candidates {
        match render_motion_artifacts(pool, store, tenant, prism_id, version).await {
            Ok(RenderOutcome::Rendered) => report.rendered += 1,
            Ok(RenderOutcome::Skipped | RenderOutcome::Superseded) => report.skipped += 1,
            Err(code) => {
                report.failed += 1;
                tracing::warn!(
                    tenant_id = %tenant,
                    prism_id = %prism_id,
                    version,
                    code,
                    "motion artifact recovery failed; it will be retried"
                );
            }
        }
    }
}

async fn artifact_candidates(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<(Uuid, i32)>, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let rows: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT v.prism_id, v.version \
         FROM prism_versions v \
         JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
         LEFT JOIN prism_motion_artifacts a \
           ON a.tenant_id = v.tenant_id AND a.prism_id = v.prism_id AND a.version = v.version \
         WHERE v.tenant_id = $1 AND p.kind = 'motion' AND p.deleted_at IS NULL \
           AND ( \
             a.version IS NULL \
             OR a.state = 'pending' \
             OR (a.state = 'rendering' \
                 AND (a.claimed_at IS NULL \
                      OR a.claimed_at < now() - make_interval(secs => $2))) \
             OR (a.state IN ('failed', 'unavailable') AND a.attempts < $3 \
                 AND a.updated_at < now() - make_interval(secs => $4) \
                 AND COALESCE(a.error_code, '') <> 'identity_unavailable') \
             OR (a.state = 'ready' \
                 AND a.source_sha256 <> v.content_sha256) \
           ) \
         ORDER BY v.created_at ASC, v.prism_id ASC, v.version ASC \
         LIMIT $5",
    )
    .bind(tenant_uuid)
    .bind(ARTIFACT_CLAIM_LEASE_SECS)
    .bind(ARTIFACT_ATTEMPT_CAP)
    .bind(ARTIFACT_RETRY_BACKOFF_SECS)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}

async fn mapping_candidates(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<(Uuid, i32)>, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let rows: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT v.prism_id, v.version \
         FROM prism_versions v \
         JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
         WHERE v.tenant_id = $1 AND p.kind = 'motion' AND p.deleted_at IS NULL \
           AND EXISTS ( \
             SELECT 1 FROM prism_comments c \
             WHERE c.tenant_id = v.tenant_id AND c.prism_id = v.prism_id \
               AND c.parent_id IS NULL AND c.anchor_kind = 'motion' AND c.status = 'open' \
               AND c.version < v.version \
               AND NOT EXISTS ( \
                 SELECT 1 FROM prism_comment_placements pl \
                 WHERE pl.tenant_id = c.tenant_id AND pl.prism_id = c.prism_id \
                   AND pl.root_id = c.id AND pl.version = v.version \
               ) \
           ) \
         ORDER BY v.created_at ASC, v.prism_id ASC, v.version ASC \
         LIMIT $2",
    )
    .bind(tenant_uuid)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}

async fn proposal_candidates(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<(Uuid, Uuid)>, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.prism_id, p.id \
         FROM prism_motion_proposals p \
         LEFT JOIN prism_motion_proposal_artifacts a \
           ON a.tenant_id = p.tenant_id AND a.prism_id = p.prism_id AND a.proposal_id = p.id \
         WHERE p.tenant_id = $1 AND p.candidate_body IS NOT NULL \
           AND p.candidate_digest IS NOT NULL AND p.state IN ('validating', 'ready', 'accepted') \
           AND (p.state <> 'validating' OR p.expires_at > now()) \
           AND ( \
             a.proposal_id IS NULL \
             OR a.state = 'pending' \
             OR (a.state = 'rendering' \
                 AND (a.claimed_at IS NULL \
                      OR a.claimed_at < now() - make_interval(secs => $2))) \
             OR (a.state = 'failed' AND a.attempts < $3 \
                 AND a.updated_at < now() - make_interval(secs => $4)) \
             OR a.state = 'unavailable' \
             OR (a.state = 'ready' \
                 AND a.source_sha256 <> p.candidate_digest) \
           ) \
         ORDER BY p.updated_at ASC, p.id ASC \
         LIMIT $5",
    )
    .bind(tenant_uuid)
    .bind(ARTIFACT_CLAIM_LEASE_SECS)
    .bind(ARTIFACT_ATTEMPT_CAP)
    .bind(ARTIFACT_RETRY_BACKOFF_SECS)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}

async fn ready_proof_candidates(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<(Uuid, Uuid)>, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.prism_id, p.id \
         FROM prism_motion_proposals p \
         JOIN prism_motion_proposal_artifacts a \
           ON a.tenant_id = p.tenant_id AND a.prism_id = p.prism_id AND a.proposal_id = p.id \
         WHERE p.tenant_id = $1 AND p.state = 'validating' \
           AND p.candidate_body IS NOT NULL AND p.candidate_digest IS NOT NULL \
           AND p.expires_at > now() AND p.accepted_version IS NULL \
           AND a.state = 'ready' AND lower(a.source_sha256) = lower(p.candidate_digest) \
           AND a.engine_fingerprint = $2 \
         ORDER BY p.updated_at ASC, p.id ASC \
         LIMIT $3",
    )
    .bind(tenant_uuid)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}
