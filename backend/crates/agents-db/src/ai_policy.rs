//! Versioned tenant AI policy store (`docs/design/decision-engine.md` §7).
//!
//! One JSONB document per tenant, plus an append-only `ai_policy_versions` history so a decision
//! record stamped with a version can always be traced to the exact document that produced it. A
//! missing row means `AiPolicy::default()` at version 0: the caller sees the defaults without a
//! row ever having been written.
//!
//! The write is a single atomic statement per branch (`INSERT … ON CONFLICT DO NOTHING` for
//! version 0, `UPDATE … WHERE version = $expected` afterwards), so two admins who both loaded
//! version N cannot both save N+1: exactly one statement matches and the other gets
//! [`AiPolicyStoreError::VersionConflict`]. The history row is written inside the same
//! `TenantTx`, so a committed policy always has its history entry and a rolled-back one has
//! neither.

use agents_core::ai_policy::AiPolicy;
use agents_kernel::UserId;
use chrono::{DateTime, Utc};
use sqlx::types::Json;
use thiserror::Error;
use tracing::instrument;
use uuid::Uuid;

use crate::TenantTx;

/// Failures the admin route must tell apart: a stale version is the caller's 409, not our 500.
#[derive(Debug, Error)]
pub enum AiPolicyStoreError {
    #[error("database error")]
    Sqlx(#[from] sqlx::Error),
    /// `expectedVersion` no longer matches (including the row appearing between read and write).
    #[error("policy version conflict")]
    VersionConflict,
}

/// The stored document plus the provenance the admin surface reports.
#[derive(Debug, Clone, PartialEq)]
pub struct TenantAiPolicy {
    pub policy: AiPolicy,
    pub version: i32,
    pub updated_by: Option<Uuid>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TenantAiPolicy {
    /// What a tenant that never saved a policy behaves as: the defaults, version 0, no author.
    #[must_use]
    pub fn default_document() -> Self {
        Self {
            policy: AiPolicy::default(),
            version: 0,
            updated_by: None,
            updated_at: None,
        }
    }
}

pub struct AiPolicyStore;

impl AiPolicyStore {
    /// Reads the tenant's current policy, or the documented defaults at version 0.
    ///
    /// # Errors
    /// Returns `AiPolicyStoreError::Sqlx` on SQL or RLS failure, and also when a stored document
    /// no longer deserialises — a policy the code cannot read is a hard failure, never a silent
    /// reset to defaults.
    #[instrument(skip_all)]
    pub async fn get(tx: &mut TenantTx<'_>) -> Result<TenantAiPolicy, AiPolicyStoreError> {
        type Row = (Json<AiPolicy>, i32, Option<Uuid>, DateTime<Utc>);
        let row: Option<Row> = sqlx::query_as(
            "SELECT policy, version, updated_by, updated_at \
             FROM tenant_ai_policies WHERE tenant_id = $1",
        )
        .bind(tx.tenant_id().as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        Ok(match row {
            Some((Json(policy), version, updated_by, updated_at)) => TenantAiPolicy {
                policy,
                version,
                updated_by,
                updated_at: Some(updated_at),
            },
            None => TenantAiPolicy::default_document(),
        })
    }

    /// Saves `policy` as the next version and appends the history row in the same transaction.
    ///
    /// `expected_version` is the version the caller loaded: 0 creates the row, anything else must
    /// equal the stored version.
    ///
    /// # Errors
    /// Returns `AiPolicyStoreError::VersionConflict` when the stored version moved (or the row did
    /// not exist but `expected_version` was non-zero), and `AiPolicyStoreError::Sqlx` on failure.
    #[instrument(skip_all)]
    pub async fn update(
        tx: &mut TenantTx<'_>,
        expected_version: i32,
        policy: &AiPolicy,
        actor_user_id: UserId,
    ) -> Result<TenantAiPolicy, AiPolicyStoreError> {
        let tenant_id = tx.tenant_id().as_uuid();
        let document = Json(policy.clone());
        // Both branches are one statement, so the version check and the write cannot be
        // interleaved by another transaction. `ON CONFLICT DO NOTHING` is what makes a
        // concurrent first save lose cleanly instead of raising a unique violation.
        let written: Option<(i32, DateTime<Utc>)> = if expected_version == 0 {
            sqlx::query_as(
                "INSERT INTO tenant_ai_policies (tenant_id, policy, version, updated_by, updated_at) \
                 VALUES ($1, $2, 1, $3, now()) \
                 ON CONFLICT (tenant_id) DO NOTHING \
                 RETURNING version, updated_at",
            )
            .bind(tenant_id)
            .bind(&document)
            .bind(actor_user_id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
        } else {
            sqlx::query_as(
                "UPDATE tenant_ai_policies \
                    SET policy = $2, version = version + 1, updated_by = $3, updated_at = now() \
                  WHERE tenant_id = $1 AND version = $4 \
                  RETURNING version, updated_at",
            )
            .bind(tenant_id)
            .bind(&document)
            .bind(actor_user_id.as_uuid())
            .bind(expected_version)
            .fetch_optional(tx.conn())
            .await?
        };
        let Some((version, updated_at)) = written else {
            return Err(AiPolicyStoreError::VersionConflict);
        };
        sqlx::query(
            "INSERT INTO ai_policy_versions (tenant_id, version, policy, updated_by, created_at) \
             VALUES ($1, $2, $3, $4, now())",
        )
        .bind(tenant_id)
        .bind(version)
        .bind(&document)
        .bind(actor_user_id.as_uuid())
        .execute(tx.conn())
        .await?;
        Ok(TenantAiPolicy {
            policy: policy.clone(),
            version,
            updated_by: Some(actor_user_id.as_uuid()),
            updated_at: Some(updated_at),
        })
    }
}
