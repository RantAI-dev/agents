//! Bounded recovery sweep for interrupted Motion storyboard Create draft builds (§3, §8).
//!
//! Mirrors the proposal sweep protocol: stale claims are re-run up to the attempt cap, then failed
//! with a safe retriable code. Claim selection and terminal writes are fenced on the same claim.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_storage::ObjectStore;
use serde_json::json;
use uuid::Uuid;

use super::due::storyboard_tenants;
use super::model_call::ProposalLlmConfig;
use super::proposal_generate::{PROPOSAL_ATTEMPT_CAP, PROPOSAL_CLAIM_LEASE_SECS};
use super::storyboard_generate::{StoryboardRunOutcome, recover_motion_storyboard_with_store};
use crate::WorkerError;

const RECOVERY_ERROR_CODE: &str = "unavailable";
const RECOVERY_DIAGNOSTIC: &str = "Storyboard build was interrupted. Try Create draft again.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoryboardSweepReport {
    pub recovered: u64,
    pub failed: u64,
    pub skipped: u64,
}

#[derive(Debug, sqlx::FromRow)]
struct Candidate {
    storyboard_id: Uuid,
    owner_user_id: Uuid,
    attempts: i32,
}

/// Sweeps the tenants with due work; one tenant's failure is logged and does not stop the others.
///
/// # Errors
/// Returns a database error when the tenant list cannot be read.
pub async fn sweep_motion_storyboards(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    batch_limit: usize,
) -> Result<StoryboardSweepReport, WorkerError> {
    let store = ObjectStore::from_env().unwrap_or_default();
    sweep_motion_storyboards_with_store(pool, &store, llm, batch_limit).await
}

/// Sweeps storyboard builds using the caller's object store.
///
/// # Errors
/// Returns a database error when the tenant list cannot be read.
pub async fn sweep_motion_storyboards_with_store(
    pool: &DbPool,
    store: &ObjectStore,
    llm: &ProposalLlmConfig,
    batch_limit: usize,
) -> Result<StoryboardSweepReport, WorkerError> {
    let tenants = storyboard_tenants(pool).await?;
    let mut total = StoryboardSweepReport::default();
    for tenant in tenants {
        match sweep_motion_storyboards_tenant_with_store(pool, store, llm, tenant, batch_limit)
            .await
        {
            Ok(report) => {
                total.recovered += report.recovered;
                total.failed += report.failed;
                total.skipped += report.skipped;
            }
            Err(error) => {
                tracing::error!(
                    tenant_id = %tenant,
                    error = %error,
                    "storyboard sweep failed for a tenant"
                );
            }
        }
    }
    Ok(total)
}

/// One bounded tick for one tenant using the default development store.
///
/// # Errors
/// Returns a database error when candidate selection or a write fails.
pub async fn sweep_motion_storyboards_tenant(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<StoryboardSweepReport, WorkerError> {
    let store = ObjectStore::from_env().unwrap_or_default();
    sweep_motion_storyboards_tenant_with_store(pool, &store, llm, tenant, batch_limit).await
}

/// One bounded tick for one tenant with an explicit store.
///
/// # Errors
/// Returns a database error when candidate selection or a write fails.
pub async fn sweep_motion_storyboards_tenant_with_store(
    pool: &DbPool,
    store: &ObjectStore,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<StoryboardSweepReport, WorkerError> {
    if batch_limit == 0 || !super::switches::MotionSwitches::from_env(tenant.as_uuid()).authoring {
        return Ok(StoryboardSweepReport::default());
    }
    let mut report = StoryboardSweepReport::default();
    for candidate in candidates(pool, tenant, batch_limit).await? {
        let user = UserId::from_uuid(candidate.owner_user_id);
        if candidate.attempts >= PROPOSAL_ATTEMPT_CAP {
            match fail_exhausted(pool, tenant, candidate.storyboard_id).await? {
                true => report.failed += 1,
                false => report.skipped += 1,
            }
            continue;
        }
        match recover_motion_storyboard_with_store(
            store,
            pool,
            llm,
            tenant,
            user,
            candidate.storyboard_id,
        )
        .await
        {
            Ok(StoryboardRunOutcome::Ready { .. }) => report.recovered += 1,
            Ok(StoryboardRunOutcome::Failed) => report.failed += 1,
            Ok(StoryboardRunOutcome::Skipped | StoryboardRunOutcome::Superseded) => {
                report.skipped += 1;
            }
            Err(error) => {
                report.failed += 1;
                tracing::warn!(
                    tenant_id = %tenant,
                    storyboard_id = %candidate.storyboard_id,
                    error,
                    "storyboard recovery failed"
                );
            }
        }
    }
    Ok(report)
}

async fn candidates(
    pool: &DbPool,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<Candidate>, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let rows: Vec<Candidate> = sqlx::query_as(
        "SELECT id AS storyboard_id, owner_user_id, attempts \
         FROM prism_motion_storyboards \
         WHERE tenant_id = $1 AND state = 'building' \
           AND (claimed_at IS NULL \
                OR claimed_at < now() - make_interval(secs => $2)) \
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
    storyboard_id: Uuid,
) -> Result<bool, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let updated = sqlx::query(
        "UPDATE prism_motion_storyboards \
         SET state = 'failed', error_code = $3, diagnostics_json = $4, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND state = 'building' \
           AND attempts >= $5 \
           AND (claimed_at IS NULL \
                OR claimed_at < now() - make_interval(secs => $6))",
    )
    .bind(tenant_uuid)
    .bind(storyboard_id)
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
