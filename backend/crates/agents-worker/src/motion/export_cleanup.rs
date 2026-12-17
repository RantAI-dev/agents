//! Bounded cleanup of expired, abandoned and unreferenced Motion export outputs (§7, §8).

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_storage::ObjectStore;
use uuid::Uuid;

use super::due::export_cleanup_tenants;
use super::export::MotionExportClaim;
use crate::WorkerError;

/// Rows marked per tenant and sweep so one large history cannot outlast the statement timeout.
pub const EXPORT_CLEANUP_BATCH_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportCleanupReport {
    pub expired: u64,
    pub orphaned_staging: u64,
}

impl ExportCleanupReport {
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.expired + self.orphaned_staging
    }
}

/// Marks up to `batch_limit` expired, failed/cancelled or orphaned export outputs for one tenant,
/// and queues deletion of unreferenced staging objects.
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
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let updated = sqlx::query(
        "WITH candidates AS ( \
           SELECT e.id FROM prism_motion_exports e \
           WHERE e.tenant_id = $1 AND e.output_object_key IS NOT NULL \
             AND e.output_expired_at IS NULL \
             AND ( \
               (e.status = 'succeeded' AND e.expires_at IS NOT NULL AND e.expires_at <= clock_timestamp()) \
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
    .bind(tenant_uuid)
    .bind(i64::try_from(batch_limit).unwrap_or(i64::MAX))
    .execute(tx.conn())
    .await?
    .rows_affected();
    let orphaned_staging: i64 = sqlx::query_scalar(
        "WITH candidates AS ( \
           SELECT s.lease_token, s.object_key \
           FROM prism_motion_export_staging s \
           LEFT JOIN prism_motion_exports e \
             ON e.tenant_id = s.tenant_id AND e.id = s.export_id \
           WHERE s.tenant_id = $1 AND s.state <> 'published' \
             AND (s.object_key IS NULL OR NOT EXISTS ( \
               SELECT 1 FROM prism_motion_exports r \
               WHERE r.tenant_id = s.tenant_id AND r.output_object_key = s.object_key \
             )) \
             AND ( \
               s.state IN ('orphaned', 'discarded') \
               OR s.created_at < clock_timestamp() - make_interval(secs => 3600) \
               OR e.id IS NULL \
               OR e.status <> 'running' \
               OR e.lease_token IS DISTINCT FROM s.lease_token \
               OR e.lease_expires_at IS NULL \
               OR e.lease_expires_at <= clock_timestamp() \
             ) \
           ORDER BY s.created_at ASC, s.lease_token ASC \
           LIMIT $2 \
           FOR UPDATE OF s SKIP LOCKED \
         ), queued AS ( \
           INSERT INTO object_deletions (tenant_id, object_key) \
           SELECT $1, c.object_key FROM candidates c WHERE c.object_key IS NOT NULL \
         ), cleared AS ( \
           DELETE FROM prism_motion_export_staging s USING candidates c \
           WHERE s.tenant_id = $1 AND s.lease_token = c.lease_token \
           RETURNING s.lease_token \
         ) \
         SELECT count(*) FROM cleared",
    )
    .bind(tenant_uuid)
    .bind(i64::try_from(batch_limit).unwrap_or(i64::MAX))
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let orphaned_staging = u64::try_from(orphaned_staging).unwrap_or(0);
    if updated > 0 || orphaned_staging > 0 {
        tracing::info!(
            tenant_id = %tenant_uuid,
            expired = updated,
            orphaned_staging,
            "swept motion export outputs"
        );
    }
    Ok(ExportCleanupReport {
        expired: updated,
        orphaned_staging,
    })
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
    let tenants = export_cleanup_tenants(pool).await?;
    let mut total = ExportCleanupReport::default();
    for tenant in tenants {
        match sweep_motion_export_cleanup_tenant(pool, tenant, batch_limit).await {
            Ok(report) => {
                total.expired += report.expired;
                total.orphaned_staging += report.orphaned_staging;
            }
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

async fn queue_deletion(
    tx: &mut agents_db::TenantTx<'_>,
    object_key: &str,
) -> Result<Option<Uuid>, WorkerError> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO object_deletions (tenant_id, object_key) VALUES ($1, $2) RETURNING id",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(object_key)
    .fetch_optional(tx.conn())
    .await?;
    Ok(id)
}

async fn remove_queued_deletion(pool: &DbPool, tenant: TenantId, id: Uuid) {
    let Ok(mut tx) = pool.begin_tenant(tenant, None).await else {
        return;
    };
    let _ = sqlx::query("DELETE FROM object_deletions WHERE tenant_id = $1 AND id = $2")
        .bind(tenant.as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await;
    let _ = tx.commit().await;
}

/// Drops one losing attempt's staging row and bytes only when no export row references the key.
/// The deletion is queued durably before the store call, so a crash cannot orphan bytes.
pub(crate) async fn discard_attempt_output(
    pool: &DbPool,
    store: &ObjectStore,
    claim: &MotionExportClaim,
    object_key: &str,
) {
    let Ok(mut tx) = pool.begin_tenant(claim.tenant_id, None).await else {
        return;
    };
    let removed: Option<String> = sqlx::query_scalar(
        "DELETE FROM prism_motion_export_staging s \
         WHERE s.tenant_id = $1 AND s.lease_token = $2 AND s.object_key = $3 \
           AND s.state IN ('active', 'uploading', 'orphaned', 'discarded') \
           AND NOT EXISTS ( \
             SELECT 1 FROM prism_motion_exports e \
             WHERE e.tenant_id = s.tenant_id AND e.output_object_key = s.object_key \
           ) \
         RETURNING s.object_key",
    )
    .bind(claim.tenant_id.as_uuid())
    .bind(claim.lease_token)
    .bind(object_key)
    .fetch_optional(tx.conn())
    .await
    .unwrap_or(None);
    if removed.is_none() {
        let _ = tx.rollback().await;
        return;
    }
    let deletion_id = queue_deletion(&mut tx, object_key).await.ok().flatten();
    if tx.commit().await.is_err() {
        return;
    }
    if store.delete(object_key).await.is_ok()
        && let Some(id) = deletion_id
    {
        remove_queued_deletion(pool, claim.tenant_id, id).await;
    }
}
