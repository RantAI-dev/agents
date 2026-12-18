//! Tenant erasure state machine (blueprint §7.5, ISO 27701) and post-PITR deletion replay.
//!
//! The state machine is pure: callers load an [`ErasurePolicy`], apply a transition, and persist
//! the result inside a tenant transaction. No transition may run while a legal hold is active.

use std::collections::HashSet;

use agents_db::DbPool;
use agents_kernel::TenantId;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::WorkerError;

/// Mandatory grace window between an erasure request and the start of physical purging.
pub const ERASURE_GRACE_DAYS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErasureState {
    Active,
    Requested,
    Grace,
    Purging,
    Purged,
}

impl ErasureState {
    /// Stable wire/database spelling of the state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Requested => "requested",
            Self::Grace => "grace",
            Self::Purging => "purging",
            Self::Purged => "purged",
        }
    }
}

impl TryFrom<&str> for ErasureState {
    type Error = ErasureError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "requested" => Ok(Self::Requested),
            "grace" => Ok(Self::Grace),
            "purging" => Ok(Self::Purging),
            "purged" => Ok(Self::Purged),
            _ => Err(ErasureError::UnknownState),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErasurePolicy {
    pub tenant_id: TenantId,
    pub retention_days: i32,
    pub legal_hold: bool,
    pub state: ErasureState,
    pub requested_at: Option<DateTime<Utc>>,
}

impl ErasurePolicy {
    /// Creates the default policy for a tenant with no erasure request on file.
    #[must_use]
    pub const fn new(tenant_id: TenantId, retention_days: i32, legal_hold: bool) -> Self {
        Self {
            tenant_id,
            retention_days,
            legal_hold,
            state: ErasureState::Active,
            requested_at: None,
        }
    }

    /// First instant at which physical purging is allowed.
    #[must_use]
    pub fn purge_due_at(&self) -> Option<DateTime<Utc>> {
        self.requested_at
            .map(|requested| requested + Duration::days(ERASURE_GRACE_DAYS))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ErasureError {
    #[error("legal hold is active; erasure transition refused")]
    LegalHoldActive,
    #[error("erasure request timestamp is missing")]
    MissingRequestedAt,
    #[error("unknown erasure state in storage")]
    UnknownState,
}

/// Requests erasure, starting (or preserving) the 30-day grace window.
///
/// A legal hold is an absolute veto: no timestamp is written and no state changes.
///
/// # Errors
/// Returns [`ErasureError::LegalHoldActive`] when a hold is active.
pub fn request_erasure(
    mut policy: ErasurePolicy,
    now: DateTime<Utc>,
) -> Result<ErasurePolicy, ErasureError> {
    if policy.legal_hold {
        return Err(ErasureError::LegalHoldActive);
    }
    match policy.state {
        ErasureState::Active | ErasureState::Requested => {
            // Re-requesting must not restart the statutory grace clock.
            policy.requested_at = Some(policy.requested_at.unwrap_or(now));
            policy.state = ErasureState::Grace;
        }
        ErasureState::Grace | ErasureState::Purging | ErasureState::Purged => {}
    }
    Ok(policy)
}

/// Advances `grace -> purging -> purged`, each step gated by the grace deadline and legal hold.
///
/// # Errors
/// Returns [`ErasureError::LegalHoldActive`] if a forward step is attempted under hold, or
/// [`ErasureError::MissingRequestedAt`] if a grace/purging policy has no request timestamp.
pub fn advance_erasure(
    mut policy: ErasurePolicy,
    now: DateTime<Utc>,
) -> Result<ErasurePolicy, ErasureError> {
    match policy.state {
        ErasureState::Grace => {
            if policy.legal_hold {
                return Err(ErasureError::LegalHoldActive);
            }
            let due = policy
                .purge_due_at()
                .ok_or(ErasureError::MissingRequestedAt)?;
            if now >= due {
                policy.state = ErasureState::Purging;
            }
        }
        ErasureState::Purging => {
            if policy.legal_hold {
                return Err(ErasureError::LegalHoldActive);
            }
            let due = policy
                .purge_due_at()
                .ok_or(ErasureError::MissingRequestedAt)?;
            if now >= due {
                policy.state = ErasureState::Purged;
            }
        }
        ErasureState::Active | ErasureState::Requested | ErasureState::Purged => {}
    }
    Ok(policy)
}

/// A durable record of a completed tenant purge, kept outside the restored database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TenantErasureTombstone {
    pub tenant_id: TenantId,
    pub purged_at: DateTime<Utc>,
}

/// Durable deletion log replayed after a point-in-time restore.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PostRestoreDeletionLog {
    pub tombstones: Vec<TenantErasureTombstone>,
}

impl PostRestoreDeletionLog {
    /// Appends a tombstone for a fully purged tenant.
    pub fn record(&mut self, tenant_id: TenantId, purged_at: DateTime<Utc>) {
        self.tombstones.push(TenantErasureTombstone {
            tenant_id,
            purged_at,
        });
    }

    /// Tenants whose data came back with the restore and must be purged again immediately.
    #[must_use]
    pub fn replay_deletions_after_pitr_restore(
        &self,
        restored_tenant_ids: &[TenantId],
    ) -> Vec<TenantId> {
        replay_deletions_after_pitr_restore(&self.tombstones, restored_tenant_ids)
    }
}

/// Revokes every asset of a tenant and removes durable references that would otherwise outlive an
/// account erasure or policy takedown. Delivery is blocked immediately by the revocation; the
/// stored objects are queued for deletion by the rendition triggers when the rows are removed.
///
/// # Errors
/// Returns a database error when the tenant sweep cannot commit.
pub async fn revoke_and_purge_tenant_assets(
    pool: &DbPool,
    tenant: TenantId,
) -> Result<u64, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let legal_hold: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_retention_policies \
         WHERE tenant_id = $1 AND legal_hold)",
    )
    .bind(tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    if legal_hold {
        tx.commit().await?;
        return Ok(0);
    }
    // Revoke first so any concurrent read fails closed before rows disappear.
    sqlx::query(
        "UPDATE assets SET status = 'revoked', revoked_at = COALESCE(revoked_at, now()), \
                           lease_until = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND revoked_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE asset_renditions SET revoked_at = COALESCE(revoked_at, now()), updated_at = now() \
         WHERE tenant_id = $1 AND revoked_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE asset_bindings SET revoked_at = COALESCE(revoked_at, now()), updated_at = now() \
         WHERE tenant_id = $1 AND revoked_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query("DELETE FROM prism_version_assets WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?;
    sqlx::query("DELETE FROM turn_assets WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?;
    sqlx::query("DELETE FROM asset_bindings WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?;
    let deleted = sqlx::query("DELETE FROM assets WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(deleted)
}

/// Returns every tombstoned tenant that the PITR restore brought back, de-duplicated in log order.
#[must_use]
pub fn replay_deletions_after_pitr_restore(
    tombstones: &[TenantErasureTombstone],
    restored_tenant_ids: &[TenantId],
) -> Vec<TenantId> {
    let restored: HashSet<TenantId> = restored_tenant_ids.iter().copied().collect();
    let mut seen = HashSet::new();
    tombstones
        .iter()
        .filter(|tombstone| restored.contains(&tombstone.tenant_id))
        .filter_map(|tombstone| {
            seen.insert(tombstone.tenant_id)
                .then_some(tombstone.tenant_id)
        })
        .collect()
}
