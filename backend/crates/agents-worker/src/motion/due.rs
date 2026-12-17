//! Cross-tenant scans that find only the tenants with due Motion work.
//!
//! Each query calls a SECURITY DEFINER function that mirrors the WHERE condition of the matching
//! per-tenant claim, so a tenant the claim would act on is never skipped. The functions return
//! tenant ids only; the per-tenant claim still runs under tenant-scoped RLS.

use agents_db::DbPool;
use agents_kernel::TenantId;
use uuid::Uuid;

use crate::WorkerError;

/// Tenants with due Motion artifacts, placement mappings or proposal candidate artifacts.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn motion_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar("SELECT t FROM motion_due_artifact_tenants() AS t")
        .fetch_all(pool.raw_pool())
        .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with a due Motion proposal generation claim.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn proposal_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar("SELECT t FROM motion_due_proposal_tenants() AS t")
        .fetch_all(pool.raw_pool())
        .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with a stale Motion storyboard build claim.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn storyboard_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> =
        sqlx::query_scalar("SELECT t FROM motion_due_storyboard_tenants() AS t")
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
    let tenants: Vec<Uuid> = sqlx::query_scalar("SELECT t FROM motion_due_export_tenants() AS t")
        .fetch_all(pool.raw_pool())
        .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Tenants with an export output that is expired, abandoned or orphaned.
///
/// # Errors
/// Returns a database error when the due tenants cannot be read.
pub async fn export_cleanup_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> =
        sqlx::query_scalar("SELECT t FROM motion_due_export_cleanup_tenants() AS t")
            .fetch_all(pool.raw_pool())
            .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}
