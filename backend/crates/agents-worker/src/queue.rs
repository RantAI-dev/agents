//! Fair per-tenant dequeue over the global `jobs` table.
//!
//! `FOR UPDATE SKIP LOCKED` lets many worker replicas claim distinct rows concurrently. The
//! ordering by the number of already-running jobs per tenant prevents a noisy tenant from
//! starving every other tenant. Consumers claim only their own job `kinds` (in both the
//! candidate rows and the fairness counts), so the server's eval consumer and the worker can
//! never take each other's work.

use agents_db::{DbPool, TenantTx};
use agents_kernel::{TenantId, UserId};
use serde_json::Value;
use tracing::instrument;
use uuid::Uuid;

use crate::WorkerError;

/// A claimed job. The handler must open its own `TenantTx` before running any side effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedJob {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub principal_id: UserId,
    pub kind: String,
    pub payload: Value,
    pub attempts: i32,
}

/// Inserts a job that becomes claimable immediately.
///
/// # Errors
/// Returns a database error if the insert or tenant transaction fails.
#[instrument(skip_all, fields(tenant_id = %tenant_id))]
pub async fn enqueue_job(
    pool: &DbPool,
    tenant_id: TenantId,
    principal_id: UserId,
    kind: &str,
    payload: Value,
) -> Result<Uuid, WorkerError> {
    let mut tx = pool.begin_tenant(tenant_id, Some(principal_id)).await?;
    let id = enqueue_job_in_tx(&mut tx, tenant_id, principal_id, kind, payload).await?;
    tx.commit().await?;
    Ok(id)
}

/// Inserts a job inside the caller's tenant transaction, so the caller's own rows and the job
/// commit (or roll back) together: a failed insert leaves no half-enqueued state behind.
///
/// # Errors
/// Returns a database error if the insert fails.
#[instrument(skip_all, fields(tenant_id = %tenant_id))]
pub async fn enqueue_job_in_tx(
    tx: &mut TenantTx<'_>,
    tenant_id: TenantId,
    principal_id: UserId,
    kind: &str,
    payload: Value,
) -> Result<Uuid, WorkerError> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs (id, tenant_id, principal_id, kind, payload) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(tenant_id.as_uuid())
    .bind(principal_id.as_uuid())
    .bind(kind)
    .bind(payload)
    .execute(tx.conn())
    .await?;
    Ok(id)
}

/// Claims one due job of one of `kinds`, preferring the tenant with the fewest running jobs of
/// those kinds.
///
/// A `None` result means there is no claimable job right now, not that the queue is empty forever.
///
/// # Errors
/// Returns [`WorkerError::InvalidLeaseDuration`] for a non-positive lease, otherwise a database
/// error.
#[instrument(skip_all)]
pub async fn dequeue_next_fair(
    pool: &DbPool,
    lease_duration_secs: i64,
    kinds: &[&str],
    tenant_id: Option<TenantId>,
) -> Result<Option<QueuedJob>, WorkerError> {
    if lease_duration_secs <= 0 {
        return Err(WorkerError::InvalidLeaseDuration);
    }
    let kinds: Vec<&str> = kinds.to_vec();

    // `jobs` has no RLS: the global claim happens first, then the handler re-authorizes per tenant.
    let mut tx = pool.raw_pool().begin().await?;
    let claimed: Option<(Uuid, Uuid, Uuid, String, Value, i32)> = sqlx::query_as(
        "WITH running_counts AS (
            SELECT tenant_id, COUNT(*) AS running_count
            FROM jobs
            WHERE status = 'running' AND kind = ANY($2)
            GROUP BY tenant_id
        ), candidates AS (
            SELECT j.id
            FROM jobs j
            LEFT JOIN running_counts rc ON rc.tenant_id = j.tenant_id
            WHERE j.status = 'queued' AND j.run_after <= now() AND j.kind = ANY($2)
              AND ($3::uuid IS NULL OR j.tenant_id = $3)
            ORDER BY COALESCE(rc.running_count, 0) ASC, j.run_after ASC, j.id ASC
            FOR UPDATE OF j SKIP LOCKED
            LIMIT 1
        )
        UPDATE jobs j
        SET status = 'running',
            lease_until = now() + ($1::double precision * INTERVAL '1 second'),
            attempts = j.attempts + 1
        FROM candidates c
        WHERE j.id = c.id
        RETURNING j.id, j.tenant_id, j.principal_id, j.kind, j.payload, j.attempts",
    )
    .bind(lease_duration_secs)
    .bind(&kinds)
    .bind(tenant_id.map(|tenant| tenant.as_uuid()))
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(claimed.map(
        |(id, tenant_id, principal_id, kind, payload, attempts)| QueuedJob {
            id,
            tenant_id: TenantId::from_uuid(tenant_id),
            principal_id: UserId::from_uuid(principal_id),
            kind,
            payload,
            attempts,
        },
    ))
}

/// Extends a running job's lease. Fenced on `attempts`: returns `false` when the lease was lost
/// to a newer attempt, which is how the caller learns it must stop.
///
/// # Errors
/// Returns a database error on failure.
#[instrument(skip_all, fields(job_id = %job_id))]
pub async fn renew_job_lease(
    pool: &DbPool,
    job_id: Uuid,
    attempts: i32,
    lease_duration_secs: i64,
) -> Result<bool, WorkerError> {
    if lease_duration_secs <= 0 {
        return Err(WorkerError::InvalidLeaseDuration);
    }
    let affected = sqlx::query(
        "UPDATE jobs SET lease_until = now() + ($3::double precision * INTERVAL '1 second') \
         WHERE id = $1 AND status = 'running' AND attempts = $2 AND lease_until > now()",
    )
    .bind(job_id)
    .bind(attempts)
    .bind(lease_duration_secs)
    .execute(pool.raw_pool())
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Marks a running job as successfully completed. Fenced on `attempts`: returns `false` if the
/// lease was already lost to a newer attempt, so a slow holder cannot overwrite it.
///
/// # Errors
/// Returns a database error on failure.
#[instrument(skip_all, fields(job_id = %job_id))]
pub async fn complete_job(pool: &DbPool, job_id: Uuid, attempts: i32) -> Result<bool, WorkerError> {
    let affected = sqlx::query(
        "UPDATE jobs SET status = 'succeeded', lease_until = NULL \
         WHERE id = $1 AND status = 'running' AND attempts = $2",
    )
    .bind(job_id)
    .bind(attempts)
    .execute(pool.raw_pool())
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Locks a claimed job's row in the caller's tenant transaction and reports whether this holder
/// may still finish it (`routing-tests.md` F6): the job exists for this tenant, is `running` at
/// the claimed `attempts`, and its lease has not expired.
///
/// The finish protocol is: lock with this, update the run while it is still active in the same
/// transaction, then [`complete_locked_job`] and commit. If the lock check fails, or the run
/// update matched no active run, the caller abandons the transaction uncommitted, so nothing is
/// written — a holder that paused past its lease can never publish over a newer attempt.
///
/// # Errors
/// Returns a database error if the lock query fails.
#[instrument(skip_all, fields(job_id = %job.id))]
pub async fn lock_job_for_finish(
    tx: &mut TenantTx<'_>,
    job: &QueuedJob,
) -> Result<bool, WorkerError> {
    let locked: Option<(Uuid, String, i32, bool)> = sqlx::query_as(
        "SELECT tenant_id, status, attempts, COALESCE(lease_until > now(), false) FROM jobs \
         WHERE id = $1 FOR UPDATE",
    )
    .bind(job.id)
    .fetch_optional(tx.conn())
    .await?;
    Ok(
        locked.is_some_and(|(tenant_id, status, attempts, lease_live)| {
            tenant_id == job.tenant_id.as_uuid()
                && status == "running"
                && attempts == job.attempts
                && lease_live
        }),
    )
}

/// Marks the job locked by [`lock_job_for_finish`] succeeded, inside the same transaction.
///
/// # Errors
/// Returns a database error if the update fails.
#[instrument(skip_all, fields(job_id = %job.id))]
pub async fn complete_locked_job(
    tx: &mut TenantTx<'_>,
    job: &QueuedJob,
) -> Result<bool, WorkerError> {
    let affected = sqlx::query(
        "UPDATE jobs SET status = 'succeeded', lease_until = NULL \
         WHERE id = $1 AND status = 'running' AND attempts = $2 AND lease_until > now()",
    )
    .bind(job.id)
    .bind(job.attempts)
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Requeues a running job after a transient failure, fenced on `attempts` like [`complete_job`]
/// and [`fail_job`]: returns `false` if the lease was already lost to a newer attempt.
///
/// The job becomes claimable again at `now() + backoff_secs`; its attempts counter is left intact so
/// the next claim increments it and the caller can bound retries.
///
/// # Errors
/// Returns [`WorkerError::InvalidBackoffDuration`] for a non-positive backoff, otherwise a database
/// error.
#[instrument(skip_all, fields(job_id = %job_id))]
pub async fn requeue_job(
    pool: &DbPool,
    job_id: Uuid,
    attempts: i32,
    backoff_secs: i64,
) -> Result<bool, WorkerError> {
    if backoff_secs <= 0 {
        return Err(WorkerError::InvalidBackoffDuration);
    }
    let affected = sqlx::query(
        "UPDATE jobs SET status = 'queued', lease_until = NULL, \
         run_after = now() + (($3::bigint)::double precision * INTERVAL '1 second') \
         WHERE id = $1 AND status = 'running' AND attempts = $2",
    )
    .bind(job_id)
    .bind(attempts)
    .bind(backoff_secs)
    .execute(pool.raw_pool())
    .await?
    .rows_affected();
    Ok(affected > 0)
}

/// Marks a running job as failed. Fenced on `attempts`, like [`complete_job`]: returns `false`
/// if the lease was already lost to a newer attempt.
///
/// # Errors
/// Returns a database error on failure.
#[instrument(skip_all, fields(job_id = %job_id))]
pub async fn fail_job(pool: &DbPool, job_id: Uuid, attempts: i32) -> Result<bool, WorkerError> {
    let affected = sqlx::query(
        "UPDATE jobs SET status = 'failed', lease_until = NULL \
         WHERE id = $1 AND status = 'running' AND attempts = $2",
    )
    .bind(job_id)
    .bind(attempts)
    .execute(pool.raw_pool())
    .await?
    .rows_affected();
    Ok(affected > 0)
}
