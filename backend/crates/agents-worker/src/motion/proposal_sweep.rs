//! Bounded recovery sweep for interrupted Motion proposal generation (§6, §8).
//!
//! Stale claims are re-run at most [`PROPOSAL_ATTEMPT_CAP`] times, then failed with a safe
//! retriable error code. Claim selection and writes are atomic, so concurrent sweeps produce one
//! result.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use serde_json::json;
use uuid::Uuid;

use super::due::proposal_tenants;
use super::model_call::ProposalLlmConfig;
use super::proposal_generate::{
    PROPOSAL_ATTEMPT_CAP, PROPOSAL_CLAIM_LEASE_SECS, ProposalRunOutcome, RECOVERY_DIAGNOSTIC,
    RECOVERY_ERROR_CODE, recover_motion_proposal,
};
use crate::WorkerError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProposalSweepReport {
    pub recovered: u64,
    pub failed: u64,
    pub skipped: u64,
    pub expired: u64,
}

#[derive(Debug, sqlx::FromRow)]
struct Candidate {
    proposal_id: Uuid,
    prism_id: Uuid,
    owner_user_id: Uuid,
    attempts: i32,
}

/// Sweeps the tenants with due work; one tenant's failure is logged and does not stop the others.
///
/// # Errors
/// Returns a database error when the tenant list cannot be read.
pub async fn sweep_motion_proposals(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    batch_limit: usize,
) -> Result<ProposalSweepReport, WorkerError> {
    let tenants = proposal_tenants(pool).await?;
    let mut total = ProposalSweepReport::default();
    for tenant in tenants {
        match sweep_motion_proposals_tenant(pool, llm, tenant, batch_limit).await {
            Ok(report) => {
                total.recovered += report.recovered;
                total.failed += report.failed;
                total.skipped += report.skipped;
                total.expired += report.expired;
            }
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "proposal sweep failed for a tenant");
            }
        }
    }
    Ok(total)
}

/// One bounded tick for one tenant. Runs under tenant-scoped RLS on whichever role the pool uses.
///
/// # Errors
/// Returns a database error when candidate selection or a write fails.
pub async fn sweep_motion_proposals_tenant(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<ProposalSweepReport, WorkerError> {
    if batch_limit == 0 {
        return Ok(ProposalSweepReport::default());
    }
    let mut report = ProposalSweepReport {
        expired: expire_abandoned(pool, tenant, batch_limit).await?,
        ..Default::default()
    };
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).proposals {
        return Ok(report);
    }
    let candidates = candidates(pool, tenant, batch_limit).await?;
    for candidate in candidates {
        let user = UserId::from_uuid(candidate.owner_user_id);
        if candidate.attempts >= PROPOSAL_ATTEMPT_CAP {
            match fail_exhausted(pool, tenant, candidate.prism_id, candidate.proposal_id).await? {
                true => report.failed += 1,
                false => report.skipped += 1,
            }
            continue;
        }
        match recover_motion_proposal(
            pool,
            llm,
            tenant,
            user,
            candidate.prism_id,
            candidate.proposal_id,
        )
        .await
        {
            Ok(
                ProposalRunOutcome::Validating
                | ProposalRunOutcome::Ready
                | ProposalRunOutcome::NeedsInput,
            ) => report.recovered += 1,
            Ok(ProposalRunOutcome::Failed) => report.failed += 1,
            Ok(
                ProposalRunOutcome::Skipped
                | ProposalRunOutcome::Superseded
                | ProposalRunOutcome::Stale,
            ) => {
                report.skipped += 1;
            }
            Err(error) => {
                report.failed += 1;
                tracing::warn!(
                    tenant_id = %tenant,
                    prism_id = %candidate.prism_id,
                    proposal_id = %candidate.proposal_id,
                    error,
                    "motion proposal recovery failed"
                );
            }
        }
    }
    Ok(report)
}

/// Expires abandoned nonterminal proposals using the database clock and accepted guard.
async fn expire_abandoned(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<u64, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT prism_id, id FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND expires_at <= now() AND accepted_version IS NULL \
           AND state IN ('queued', 'generating', 'validating', 'ready') \
         ORDER BY expires_at ASC, id ASC LIMIT $2",
    )
    .bind(tenant_uuid)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(tx.conn())
    .await?;
    let mut expired = 0_u64;
    for (prism_id, proposal_id) in due {
        let updated = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET state = 'expired', operations_json = '[]'::jsonb, candidate_digest = NULL, \
                 candidate_body = NULL, duration_delta_frames = 0, \
                 diagnostics_json = '[\"Proposal expired.\"]'::jsonb, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
               AND accepted_version IS NULL AND expires_at <= now() \
               AND state IN ('queued', 'generating', 'validating', 'ready')",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(proposal_id)
        .execute(tx.conn())
        .await?
        .rows_affected();
        expired += updated;
    }
    tx.commit().await?;
    Ok(expired)
}

async fn candidates(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<Candidate>, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let rows: Vec<Candidate> = sqlx::query_as(
        "SELECT id AS proposal_id, prism_id, owner_user_id, attempts \
         FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND expires_at > now() \
           AND ( \
             (state = 'queued' \
              AND updated_at < now() - make_interval(secs => $2)) \
             OR (state IN ('generating', 'validating') \
                 AND (claimed_at IS NULL \
                      OR claimed_at < now() - make_interval(secs => $2))) \
           ) \
         ORDER BY updated_at ASC, id ASC \
         LIMIT $3",
    )
    .bind(tenant_uuid)
    .bind(PROPOSAL_CLAIM_LEASE_SECS)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(rows)
}

async fn fail_exhausted(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<bool, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let updated = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'failed', error_code = $4, diagnostics_json = $5, \
             operations_json = '[]'::jsonb, outcomes_json = '[]'::jsonb, \
             candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
             affected_scope_json = '{}'::jsonb, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('queued', 'generating', 'validating') \
           AND attempts >= $6 AND expires_at > now() \
           AND ( \
             (state = 'queued' \
              AND updated_at < now() - make_interval(secs => $7)) \
             OR (state IN ('generating', 'validating') \
                 AND (claimed_at IS NULL \
                      OR claimed_at < now() - make_interval(secs => $7))) \
           )",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .bind(RECOVERY_ERROR_CODE)
    .bind(json!([RECOVERY_DIAGNOSTIC]))
    .bind(PROPOSAL_ATTEMPT_CAP)
    .bind(PROPOSAL_CLAIM_LEASE_SECS)
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(updated == 1)
}
