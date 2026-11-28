//! Dead-lease sweeper.
//!
//! An expired lease is terminal: the work may already have produced side effects, so the row is
//! moved to `failed` rather than silently requeued.

use agents_db::DbPool;
use agents_kernel::TenantId;
use tracing::instrument;
use uuid::Uuid;

use crate::WorkerError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LeaseReapReport {
    pub jobs_failed: u64,
    pub chat_runs_failed: u64,
}

/// Fails every `running` row whose lease has expired, in `jobs` and in `chat_runs`.
///
/// `chat_runs` enforces RLS, so it is swept one tenant at a time inside a properly authorized
/// tenant transaction. `jobs` is global and has no RLS.
///
/// # Errors
/// Returns a database error on failure.
#[instrument(skip_all)]
pub async fn reap_expired_leases(pool: &DbPool) -> Result<LeaseReapReport, WorkerError> {
    let jobs_failed = sqlx::query(
        "UPDATE jobs SET status = 'failed', lease_until = NULL \
         WHERE status = 'running' AND lease_until < now()",
    )
    .execute(pool.raw_pool())
    .await?
    .rows_affected();

    let tenants: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tenants")
        .fetch_all(pool.raw_pool())
        .await?;

    let mut chat_runs_failed = 0_u64;
    for tenant_uuid in tenants {
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant_uuid), None)
            .await?;
        let affected = sqlx::query(
            "UPDATE chat_runs SET status = 'failed', lease_until = NULL, updated_at = now() \
             WHERE status = 'running' AND lease_until < now()",
        )
        .execute(tx.conn())
        .await?
        .rows_affected();
        chat_runs_failed += affected;
        tx.commit().await?;
    }

    Ok(LeaseReapReport {
        jobs_failed,
        chat_runs_failed,
    })
}
