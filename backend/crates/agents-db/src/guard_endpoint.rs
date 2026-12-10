//! The tenant's own safety-model endpoint (`docs/design/decision-engine.md` §4.2).
//!
//! One row per tenant: URL, model, timeout and a sealed API key. A missing row means "use the
//! platform default", which is server config, not a database row — so deleting the row is the
//! documented way back to the default.
//!
//! Only `agents-db` touches the pool. Everything here runs inside a [`TenantTx`], so the row-level
//! policy on `tenant_guard_endpoints` is what keeps one tenant's endpoint out of another's turn.
//! The key is stored exactly as it came in: sealing and opening are the composition root's job
//! (`agents-crypto`), because the KEK is not a database concern.

use agents_kernel::UserId;
use chrono::{DateTime, Utc};
use serde_json::Value;
use tracing::instrument;
use uuid::Uuid;

use crate::TenantTx;

/// One stored endpoint, with the key still sealed.
#[derive(Debug, Clone, PartialEq)]
pub struct TenantGuardEndpoint {
    pub base_url: String,
    pub model: String,
    /// `None` means the endpoint needs no bearer token, not that the key was withheld.
    pub api_key_envelope: Option<Value>,
    pub timeout_ms: i32,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<Uuid>,
}

/// The fields one write sets. `api_key_envelope` is authoritative: `None` clears the stored key, so
/// a caller that wants to keep the old one must read it first and pass it back (the admin route
/// does exactly that when `apiKey` is omitted).
#[derive(Debug, Clone, Copy)]
pub struct GuardEndpointWrite<'a> {
    pub base_url: &'a str,
    pub model: &'a str,
    pub api_key_envelope: Option<&'a Value>,
    pub timeout_ms: i32,
    pub updated_by: UserId,
}

pub struct GuardEndpointStore;

impl GuardEndpointStore {
    /// Reads the tenant's endpoint. `None` is the ordinary "no tenant endpoint" case.
    ///
    /// # Errors
    /// Returns the `sqlx` error on a database or RLS failure.
    #[instrument(skip_all)]
    pub async fn get(tx: &mut TenantTx<'_>) -> Result<Option<TenantGuardEndpoint>, sqlx::Error> {
        type Row = (
            String,
            String,
            Option<Value>,
            i32,
            DateTime<Utc>,
            Option<Uuid>,
        );
        let row: Option<Row> = sqlx::query_as(
            "SELECT base_url, model, api_key_envelope, timeout_ms, updated_at, updated_by \
             FROM tenant_guard_endpoints WHERE tenant_id = $1",
        )
        .bind(tx.tenant_id().as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        Ok(row.map(
            |(base_url, model, api_key_envelope, timeout_ms, updated_at, updated_by)| {
                TenantGuardEndpoint {
                    base_url,
                    model,
                    api_key_envelope,
                    timeout_ms,
                    updated_at,
                    updated_by,
                }
            },
        ))
    }

    /// Creates or replaces the tenant's one endpoint row.
    ///
    /// # Errors
    /// Returns the `sqlx` error when the write fails, including a check-constraint violation.
    #[instrument(skip_all)]
    pub async fn upsert(
        tx: &mut TenantTx<'_>,
        write: GuardEndpointWrite<'_>,
    ) -> Result<TenantGuardEndpoint, sqlx::Error> {
        type Row = (
            String,
            String,
            Option<Value>,
            i32,
            DateTime<Utc>,
            Option<Uuid>,
        );
        let row: Row = sqlx::query_as(
            "INSERT INTO tenant_guard_endpoints \
               (tenant_id, base_url, model, api_key_envelope, timeout_ms, updated_by, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, now()) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               base_url = EXCLUDED.base_url, \
               model = EXCLUDED.model, \
               api_key_envelope = EXCLUDED.api_key_envelope, \
               timeout_ms = EXCLUDED.timeout_ms, \
               updated_by = EXCLUDED.updated_by, \
               updated_at = now() \
             RETURNING base_url, model, api_key_envelope, timeout_ms, updated_at, updated_by",
        )
        .bind(tx.tenant_id().as_uuid())
        .bind(write.base_url)
        .bind(write.model)
        .bind(write.api_key_envelope)
        .bind(write.timeout_ms)
        .bind(write.updated_by.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        Ok(TenantGuardEndpoint {
            base_url: row.0,
            model: row.1,
            api_key_envelope: row.2,
            timeout_ms: row.3,
            updated_at: row.4,
            updated_by: row.5,
        })
    }

    /// Deletes the tenant's endpoint, returning it to the platform default.
    ///
    /// # Errors
    /// Returns the `sqlx` error when the delete fails.
    #[instrument(skip_all)]
    pub async fn delete(tx: &mut TenantTx<'_>) -> Result<bool, sqlx::Error> {
        let affected = sqlx::query("DELETE FROM tenant_guard_endpoints WHERE tenant_id = $1")
            .bind(tx.tenant_id().as_uuid())
            .execute(tx.conn())
            .await?
            .rows_affected();
        Ok(affected > 0)
    }
}
