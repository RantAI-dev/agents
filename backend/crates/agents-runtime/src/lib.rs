//! Production AI execution harness and runtime ports (`BillingPort`, `PipelinePort`).
//!
//! Cloud binds `agents-billing` to `BillingPort`; On-Premise binds `NoopBilling`.

use agents_kernel::{RunId, TenantId};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BillingError {
    #[error("insufficient credits")]
    InsufficientCredits,
    #[error("weekly model limit reached")]
    WeeklyLimitReached { retry_after_seconds: u64 },
}

pub trait BillingPort: Send + Sync {
    /// Checks and reserves budget before dispatching a model attempt.
    ///
    /// # Errors
    /// Returns `BillingError` when credit or weekly limits block execution.
    fn reserve_attempt(&self, tenant_id: TenantId, run_id: RunId) -> Result<(), BillingError>;
}

/// On-Premise / BYOK billing implementation: permits execution while `usage_events` still logs usage.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBilling;

impl BillingPort for NoopBilling {
    fn reserve_attempt(&self, _tenant_id: TenantId, _run_id: RunId) -> Result<(), BillingError> {
        Ok(())
    }
}
