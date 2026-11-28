//! Multi-bucket credit reservation and settlement.
//!
//! A hold is always taken in `Included → Pooled → TopUp` order so expiring
//! credits burn first. Settlement refunds unused credits in the opposite order,
//! which returns permanent Top-Up credits before expiring ones — a partial
//! settlement can therefore never silently destroy purchased credits.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::BillingDomainError;

/// Credit source buckets, ordered by consumption priority.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CreditBucketKind {
    /// Included in the subscription; expires at the end of the billing period.
    Included = 0,
    /// Team-pooled credits shared across seats.
    Pooled = 1,
    /// Purchased PAYG credits; never expire.
    TopUp = 2,
}

impl CreditBucketKind {
    /// Lower values are consumed first.
    #[must_use]
    pub const fn priority(self) -> u8 {
        match self {
            Self::Included => 0,
            Self::Pooled => 1,
            Self::TopUp => 2,
        }
    }
}

/// One non-negative credit grant belonging to a tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditGrant {
    pub id: Uuid,
    pub kind: CreditBucketKind,
    pub remaining_credits: u64,
    pub expires_at: Option<DateTime<Utc>>,
}

impl CreditGrant {
    /// A grant is unusable the moment its expiry timestamp is reached.
    #[must_use]
    pub fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|expires| expires <= now)
    }
}

/// Lifecycle of a per-attempt credit hold, tied to `chat_runs.lease_until`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReservationState {
    Reserved,
    Dispatched,
    Settled,
    /// Provider outcome lost; reconciled against the status API before release.
    UnknownReconciling,
    Released,
}

/// A single debit from one source grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BucketDebit {
    pub grant_id: Uuid,
    pub kind: CreditBucketKind,
    pub credits: u64,
}

/// Outcome of settling a held reservation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettlementResult {
    pub state: ReservationState,
    pub debited_credits: u64,
    pub charged_credits: u64,
    pub refunded_credits: u64,
    /// Refunds in the order they were applied (TopUp first).
    pub refunds: Vec<BucketDebit>,
    /// Debits whose source grant no longer existed; these were not refunded.
    pub missing_grant_ids: Vec<Uuid>,
}

/// Total usable (non-expired) credits, saturating rather than overflowing.
#[must_use]
pub fn available_credits(grants: &[CreditGrant], now: DateTime<Utc>) -> u64 {
    grants
        .iter()
        .filter(|grant| !grant.is_expired_at(now))
        .fold(0_u64, |total, grant| {
            total.saturating_add(grant.remaining_credits)
        })
}

/// Atomically plans and applies an all-or-nothing hold.
///
/// Ordering is `(kind priority ASC, expires_at ASC NULLS LAST, id ASC)`. If the
/// usable balance cannot cover `needed`, no grant is mutated and
/// [`BillingDomainError::InsufficientCredits`] is returned — balances can never
/// go negative.
///
/// # Errors
/// Returns an error when the usable balance is insufficient or arithmetic would
/// overflow; in both cases no grant has been mutated.
pub fn allocate_credits(
    grants: &mut [CreditGrant],
    needed: u64,
    now: DateTime<Utc>,
) -> Result<Vec<BucketDebit>, BillingDomainError> {
    if needed == 0 {
        return Ok(Vec::new());
    }

    // Owned copies let us sort/plan before touching the caller's slice.
    let mut eligible: Vec<(usize, CreditGrant)> = grants
        .iter()
        .enumerate()
        .filter(|(_, grant)| !grant.is_expired_at(now))
        .map(|(index, grant)| (index, *grant))
        .collect();

    let mut available: u64 = 0;
    for (_, grant) in &eligible {
        available = available
            .checked_add(grant.remaining_credits)
            .ok_or(BillingDomainError::CreditOverflow)?;
    }
    if available < needed {
        return Err(BillingDomainError::InsufficientCredits);
    }

    eligible.sort_by(|(_, a), (_, b)| {
        a.kind
            .priority()
            .cmp(&b.kind.priority())
            // `None` sorts last even though `Option::None < Option::Some`.
            .then_with(|| a.expires_at.is_none().cmp(&b.expires_at.is_none()))
            .then_with(|| a.expires_at.cmp(&b.expires_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut planned: Vec<(usize, BucketDebit)> = Vec::new();
    let mut remaining_needed = needed;
    for (index, grant) in &eligible {
        if remaining_needed == 0 {
            break;
        }
        let take = grant.remaining_credits.min(remaining_needed);
        if take == 0 {
            continue;
        }
        planned.push((
            *index,
            BucketDebit {
                grant_id: grant.id,
                kind: grant.kind,
                credits: take,
            },
        ));
        remaining_needed -= take;
    }

    for (index, debit) in &planned {
        let grant = grants
            .get_mut(*index)
            .ok_or(BillingDomainError::UnknownGrant)?;
        grant.remaining_credits = grant
            .remaining_credits
            .checked_sub(debit.credits)
            .ok_or(BillingDomainError::CreditOverflow)?;
    }

    Ok(planned.into_iter().map(|(_, debit)| debit).collect())
}

/// Settles a hold: charges `actual_used` and refunds the remainder in reverse
/// debit order so Top-Up credits are restored first.
#[must_use]
pub fn settle_reservation(
    grants: &mut [CreditGrant],
    debits: &[BucketDebit],
    actual_used: u64,
) -> SettlementResult {
    let debited_credits = debits
        .iter()
        .fold(0_u64, |total, debit| total.saturating_add(debit.credits));
    let charged_credits = actual_used.min(debited_credits);
    let mut unused = debited_credits - charged_credits;

    let mut refunds = Vec::new();
    let mut missing_grant_ids = Vec::new();
    let mut refunded_credits = 0_u64;

    // Reverse of the priority-ordered debits: TopUp → Pooled → Included.
    for debit in debits.iter().rev() {
        if unused == 0 {
            break;
        }
        let Some(grant) = grants.iter_mut().find(|grant| grant.id == debit.grant_id) else {
            missing_grant_ids.push(debit.grant_id);
            continue;
        };
        let refund = debit.credits.min(unused);
        if refund == 0 {
            continue;
        }
        grant.remaining_credits = grant.remaining_credits.saturating_add(refund);
        unused -= refund;
        refunded_credits = refunded_credits.saturating_add(refund);
        refunds.push(BucketDebit {
            grant_id: debit.grant_id,
            kind: debit.kind,
            credits: refund,
        });
    }

    SettlementResult {
        state: ReservationState::Settled,
        debited_credits,
        charged_credits,
        refunded_credits,
        refunds,
        missing_grant_ids,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .map(|parsed| parsed.with_timezone(&Utc))
            .unwrap_or(DateTime::UNIX_EPOCH)
    }

    fn grant(
        id: u128,
        kind: CreditBucketKind,
        credits: u64,
        expires_at: Option<&str>,
    ) -> CreditGrant {
        CreditGrant {
            id: Uuid::from_u128(id),
            kind,
            remaining_credits: credits,
            expires_at: expires_at.map(ts),
        }
    }

    fn fixture() -> [CreditGrant; 5] {
        [
            grant(
                1,
                CreditBucketKind::Included,
                10,
                Some("2026-12-31T00:00:00Z"),
            ),
            grant(2, CreditBucketKind::TopUp, 20, None),
            grant(
                3,
                CreditBucketKind::Included,
                10,
                Some("2026-11-30T00:00:00Z"),
            ),
            grant(4, CreditBucketKind::Pooled, 15, None),
            // Already expired at `now`; must never be touched.
            grant(
                5,
                CreditBucketKind::Included,
                100,
                Some("2026-11-01T00:00:00Z"),
            ),
        ]
    }

    fn remaining(grants: &[CreditGrant], id: u128) -> u64 {
        grants
            .iter()
            .find(|grant| grant.id == Uuid::from_u128(id))
            .map(|grant| grant.remaining_credits)
            .unwrap_or(u64::MAX)
    }

    #[test]
    fn allocation_follows_priority_expiry_and_id_order_and_skips_expired() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = fixture();

        let debits = allocate_credits(&mut grants, 50, now).unwrap_or_default();

        assert_eq!(
            debits
                .iter()
                .map(|debit| (debit.grant_id, debit.kind, debit.credits))
                .collect::<Vec<_>>(),
            vec![
                (Uuid::from_u128(3), CreditBucketKind::Included, 10),
                (Uuid::from_u128(1), CreditBucketKind::Included, 10),
                (Uuid::from_u128(4), CreditBucketKind::Pooled, 15),
                (Uuid::from_u128(2), CreditBucketKind::TopUp, 15),
            ]
        );
        assert_eq!(remaining(&grants, 1), 0);
        assert_eq!(remaining(&grants, 2), 5); // TopUp keeps 5.
        assert_eq!(remaining(&grants, 3), 0);
        assert_eq!(remaining(&grants, 4), 0);
        assert_eq!(remaining(&grants, 5), 100); // Expired grant untouched.
        assert_eq!(available_credits(&grants, now), 5);
    }

    #[test]
    fn insufficient_balance_mutates_nothing() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = fixture();
        let snapshot = grants;

        let result = allocate_credits(&mut grants, 56, now);

        assert_eq!(result, Err(BillingDomainError::InsufficientCredits));
        assert_eq!(grants, snapshot);
    }

    #[test]
    fn equal_priority_and_expiry_break_ties_by_id() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = [
            grant(9, CreditBucketKind::Pooled, 5, Some("2026-12-01T00:00:00Z")),
            grant(2, CreditBucketKind::Pooled, 5, Some("2026-12-01T00:00:00Z")),
        ];

        let debits = allocate_credits(&mut grants, 10, now).unwrap_or_default();
        let ids = debits
            .iter()
            .map(|debit| debit.grant_id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec![Uuid::from_u128(2), Uuid::from_u128(9)]);
    }

    #[test]
    fn zero_request_is_a_noop() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = fixture();
        let snapshot = grants;

        assert!(
            allocate_credits(&mut grants, 0, now)
                .unwrap_or_default()
                .is_empty()
        );
        assert_eq!(grants, snapshot);
    }

    #[test]
    fn settlement_refunds_topup_before_pooled_before_included() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = [
            grant(
                1,
                CreditBucketKind::Included,
                10,
                Some("2026-12-01T00:00:00Z"),
            ),
            grant(2, CreditBucketKind::Pooled, 15, None),
            grant(3, CreditBucketKind::TopUp, 25, None),
        ];
        // Hold 40 credits: Included 10 → Pooled 15 → TopUp 15.
        let debits = allocate_credits(&mut grants, 40, now).unwrap_or_default();
        assert_eq!(debits.len(), 3);
        assert_eq!(remaining(&grants, 3), 10);

        let result = settle_reservation(&mut grants, &debits, 20);

        assert_eq!(result.state, ReservationState::Settled);
        assert_eq!(result.debited_credits, 40);
        assert_eq!(result.charged_credits, 20);
        assert_eq!(result.refunded_credits, 20);
        assert_eq!(
            result.refunds,
            vec![
                BucketDebit {
                    grant_id: Uuid::from_u128(3),
                    kind: CreditBucketKind::TopUp,
                    credits: 15
                },
                BucketDebit {
                    grant_id: Uuid::from_u128(2),
                    kind: CreditBucketKind::Pooled,
                    credits: 5
                },
            ]
        );
        // Permanent Top-Up credits are fully restored; expiring Included burns first.
        assert_eq!(remaining(&grants, 3), 25);
        assert_eq!(remaining(&grants, 2), 5);
        assert_eq!(remaining(&grants, 1), 0);
        assert!(result.missing_grant_ids.is_empty());
    }

    #[test]
    fn full_settlement_refunds_nothing_and_caps_over_settlement() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = [
            grant(
                1,
                CreditBucketKind::Included,
                10,
                Some("2026-12-01T00:00:00Z"),
            ),
            grant(2, CreditBucketKind::TopUp, 25, None),
        ];
        let debits = allocate_credits(&mut grants, 15, now).unwrap_or_default();

        let exact = settle_reservation(&mut grants, &debits, 15);
        assert_eq!(exact.charged_credits, 15);
        assert_eq!(exact.refunded_credits, 0);
        assert!(exact.refunds.is_empty());

        let capped = settle_reservation(&mut grants, &debits, 999);
        assert_eq!(capped.charged_credits, 15);
        assert_eq!(capped.state, ReservationState::Settled);
    }

    #[test]
    fn missing_source_grant_is_reported_without_panicking() {
        let now = ts("2026-11-15T12:00:00Z");
        let mut grants = [grant(
            1,
            CreditBucketKind::Included,
            10,
            Some("2026-12-01T00:00:00Z"),
        )];
        let mut debits = allocate_credits(&mut grants, 10, now).unwrap_or_default();
        debits.push(BucketDebit {
            grant_id: Uuid::from_u128(77),
            kind: CreditBucketKind::TopUp,
            credits: 5,
        });

        let result = settle_reservation(&mut grants, &debits, 0);
        assert_eq!(result.missing_grant_ids, vec![Uuid::from_u128(77)]);
        assert_eq!(result.refunded_credits, 10);
    }
}
