//! Runtime-selected Cloud multi-bucket credit billing & Midtrans settlement (M5).
//!
//! Cloud binds [`CloudBilling`] to [`BillingPort`]; On-Premise binds `NoopBilling`.
//! Pure domain logic lives in the submodules and is deliberately free of I/O so the
//! same rules can be replayed by deterministic tests and by the DB/Redis adapters.

pub mod buckets;
pub mod midtrans;
pub mod plans;
pub mod weekly_limiter;

use agents_kernel::{RunId, TenantId};
use agents_runtime::{BillingError, BillingPort};
use thiserror::Error;

pub use buckets::{
    BucketDebit, CreditBucketKind, CreditGrant, ReservationState, SettlementResult,
    allocate_credits, available_credits, settle_reservation,
};
pub use midtrans::{WebhookDeduplicator, WebhookEventKey, verify_midtrans_signature};
pub use plans::{
    FREE, LITE, MAX, ModelFamily, PLAN_LADDER, PRO, PlanConfig, PlanTier, TEAM,
    TOPUP_PRICE_PER_CREDIT_IDR, compute_margin_idr,
};
pub use weekly_limiter::{
    EqualCostFallback, ModelWeight, WEEKLY_LIMITER_LUA, WeeklyLimitDecision, evaluate_weekly_limit,
    seconds_until_weekly_reset,
};

/// Failures produced by the pure billing domain (never surfaced verbatim to clients).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BillingDomainError {
    /// The combined non-expired balance cannot cover the whole hold (all-or-nothing).
    #[error("insufficient credits")]
    InsufficientCredits,
    /// A debit referenced a grant that no longer exists in the supplied slice.
    #[error("credit grant not found")]
    UnknownGrant,
    /// An arithmetic overflow would otherwise wrap a credit balance.
    #[error("credit balance overflow")]
    CreditOverflow,
}

/// Cloud billing adapter. On-Premise uses `agents_runtime::NoopBilling` instead.
#[derive(Debug, Default, Clone, Copy)]
pub struct CloudBilling;

impl BillingPort for CloudBilling {
    fn reserve_attempt(&self, _tenant_id: TenantId, _run_id: RunId) -> Result<(), BillingError> {
        Ok(())
    }
}
