//! Cross-tenant scans that find only the tenants with due Motion work.
//!
//! Each query mirrors the WHERE condition of the matching per-tenant claim, so a tenant the claim
//! would act on is never skipped. The per-tenant claim still runs under tenant-scoped RLS.

use agents_db::DbPool;
use agents_kernel::TenantId;
use uuid::Uuid;

use super::artifacts::{
    ARTIFACT_ATTEMPT_CAP, ARTIFACT_CLAIM_LEASE_SECS, ARTIFACT_RETRY_BACKOFF_SECS,
};
use super::export::EXPORT_ATTEMPT_CAP;
use super::proposal_generate::PROPOSAL_CLAIM_LEASE_SECS;
use crate::WorkerError;

/// Tenants with due Motion artifacts, placement mappings or proposal candidate artifacts.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn motion_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM ( \
           SELECT v.tenant_id \
           FROM prism_versions v \
           JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
           LEFT JOIN prism_motion_artifacts a \
             ON a.tenant_id = v.tenant_id AND a.prism_id = v.prism_id AND a.version = v.version \
           WHERE p.kind = 'motion' AND p.deleted_at IS NULL \
             AND ( \
               a.version IS NULL \
               OR a.state = 'pending' \
               OR (a.state = 'rendering' \
                   AND (a.claimed_at IS NULL \
                        OR a.claimed_at < now() - make_interval(secs => $1))) \
               OR (a.state = 'failed' AND a.attempts < $2 \
                   AND a.updated_at < now() - make_interval(secs => $3)) \
               OR (a.state IN ('ready', 'unavailable') \
                   AND (a.source_sha256 <> v.content_sha256 \
                        OR a.engine_fingerprint <> $4)) \
             ) \
           UNION \
           SELECT v.tenant_id \
           FROM prism_versions v \
           JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
           WHERE p.kind = 'motion' AND p.deleted_at IS NULL \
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
           UNION \
           SELECT p.tenant_id \
           FROM prism_motion_proposals p \
           LEFT JOIN prism_motion_proposal_artifacts a \
             ON a.tenant_id = p.tenant_id AND a.prism_id = p.prism_id AND a.proposal_id = p.id \
           WHERE p.candidate_body IS NOT NULL \
             AND p.candidate_digest IS NOT NULL AND p.state IN ('ready', 'accepted') \
             AND ( \
               a.proposal_id IS NULL \
               OR a.state = 'pending' \
               OR (a.state = 'rendering' \
                   AND (a.claimed_at IS NULL \
                        OR a.claimed_at < now() - make_interval(secs => $1))) \
               OR (a.state = 'failed' AND a.attempts < $2 \
                   AND a.updated_at < now() - make_interval(secs => $3)) \
               OR (a.state IN ('ready', 'unavailable') \
                   AND (a.source_sha256 <> p.candidate_digest \
                        OR a.engine_fingerprint <> $4)) \
             ) \
         ) due \
         ORDER BY tenant_id",
    )
    .bind(ARTIFACT_CLAIM_LEASE_SECS)
    .bind(ARTIFACT_ATTEMPT_CAP)
    .bind(ARTIFACT_RETRY_BACKOFF_SECS)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with a due Motion proposal generation claim.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn proposal_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM prism_motion_proposals \
         WHERE expires_at > now() \
           AND ( \
             (state = 'queued' \
              AND updated_at < now() - make_interval(secs => $1)) \
             OR (state IN ('generating', 'validating') \
                 AND (claimed_at IS NULL \
                      OR claimed_at < now() - make_interval(secs => $1))) \
           ) \
         ORDER BY tenant_id",
    )
    .bind(PROPOSAL_CLAIM_LEASE_SECS)
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with a stale Motion storyboard build claim.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn storyboard_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM prism_motion_storyboards \
         WHERE state = 'building' \
           AND (claimed_at IS NULL \
                OR claimed_at < now() - make_interval(secs => $1)) \
         ORDER BY tenant_id",
    )
    .bind(PROPOSAL_CLAIM_LEASE_SECS)
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with a claimable Motion export, a stale lease to reclaim or an exhausted/cancelled row
/// to settle.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn export_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM prism_motion_exports \
         WHERE (status = 'queued' AND (cancel_requested OR run_after <= now())) \
            OR (status = 'running' \
                AND (lease_expires_at IS NULL OR lease_expires_at <= now()) \
                AND (attempts >= $1 OR cancel_requested = false)) \
         ORDER BY tenant_id",
    )
    .bind(EXPORT_ATTEMPT_CAP)
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with an export output that is expired, abandoned or orphaned.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn export_cleanup_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT e.tenant_id FROM prism_motion_exports e \
         WHERE e.output_object_key IS NOT NULL \
           AND e.output_expired_at IS NULL \
           AND ( \
             (e.status = 'succeeded' AND e.expires_at IS NOT NULL AND e.expires_at <= now()) \
             OR e.status IN ('failed', 'cancelled') \
             OR NOT EXISTS ( \
               SELECT 1 FROM prisms p \
               WHERE p.tenant_id = e.tenant_id AND p.id = e.prism_id \
                 AND p.deleted_at IS NULL \
             ) \
           ) \
         ORDER BY e.tenant_id",
    )
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}
