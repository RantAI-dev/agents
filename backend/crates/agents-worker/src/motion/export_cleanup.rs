//! Bounded cleanup of expired, abandoned and deleted-Prism Motion export outputs (§7, §8).
//!
//! Marking a row's output as expired queues its stored MP4 in `object_deletions` through the
//! database trigger, so the existing file sweep deletes the bytes once.

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_storage::ObjectStore;
use uuid::Uuid;

use crate::WorkerError;

/// Rows marked per tenant and sweep so one large history cannot outlast the statement timeout.
pub const EXPORT_CLEANUP_BATCH_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportCleanupReport {
    pub expired: u64,
}

impl ExportCleanupReport {
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.expired
    }
}

/// Marks up to `batch_limit` expired, failed/cancelled or orphaned export outputs for one tenant.
///
/// Safe to run from several workers at once: candidate rows are locked with `SKIP LOCKED`, the
/// `output_expired_at IS NULL` predicate is rechecked on update, and the trigger enqueues each key
/// only when it transitions from null.
///
/// # Errors
/// Returns a database error when candidate selection or a trigger write fails.
pub async fn sweep_motion_export_cleanup_tenant(
    pool: &DbPool,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<ExportCleanupReport, WorkerError> {
    if batch_limit == 0 {
        return Ok(ExportCleanupReport::default());
    }
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let updated = sqlx::query(
        "WITH candidates AS ( \
           SELECT e.id FROM prism_motion_exports e \
           WHERE e.tenant_id = $1 AND e.output_object_key IS NOT NULL \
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
           ORDER BY e.created_at ASC, e.id ASC \
           LIMIT $2 \
           FOR UPDATE SKIP LOCKED \
         ) \
         UPDATE prism_motion_exports e \
         SET output_expired_at = now(), updated_at = now() \
         FROM candidates c \
         WHERE e.tenant_id = $1 AND e.id = c.id \
           AND e.output_object_key IS NOT NULL AND e.output_expired_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .bind(i64::try_from(batch_limit).unwrap_or(i64::MAX))
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    if updated > 0 {
        tracing::info!(
            tenant_id = %tenant.as_uuid(),
            expired = updated,
            "marked motion export outputs for deletion"
        );
    }
    Ok(ExportCleanupReport { expired: updated })
}

/// Sweeps all tenants in stable order; one tenant's failure does not stop the others.
///
/// # Errors
/// Returns a database error when the tenant list cannot be read.
pub async fn sweep_motion_export_cleanup(
    pool: &DbPool,
    batch_limit: usize,
) -> Result<ExportCleanupReport, WorkerError> {
    if batch_limit == 0 {
        return Ok(ExportCleanupReport::default());
    }
    let tenants: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tenants ORDER BY id")
        .fetch_all(pool.raw_pool())
        .await?;
    let mut total = ExportCleanupReport::default();
    for tenant in tenants {
        match sweep_motion_export_cleanup_tenant(pool, TenantId::from_uuid(tenant), batch_limit)
            .await
        {
            Ok(report) => total.expired += report.expired,
            Err(error) => {
                tracing::error!(
                    tenant_id = %tenant,
                    error = %error,
                    "motion export cleanup sweep failed for a tenant"
                );
            }
        }
    }
    Ok(total)
}

/// Best-effort cleanup of an uploaded output whose claim was lost before it could be recorded.
pub(crate) async fn discard_unrecorded_output(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    key: &str,
) {
    if store.delete(key).await.is_ok() {
        return;
    }
    let Ok(mut tx) = pool.begin_tenant(tenant, None).await else {
        return;
    };
    if crate::files::enqueue_object_deletion(&mut tx, key)
        .await
        .is_ok()
    {
        let _ = tx.commit().await;
    }
}
