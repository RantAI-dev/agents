//! Locked Cloud subscription ladder and the committed PPN/FX margin worksheet.
//!
//! All money is whole rupiah (see `agents_kernel::Money::idr`). Every worksheet
//! computation is pure integer math with explicit rounding — no floats, so the
//! same inputs always produce the same auditable rupiah and basis-point figures.

use agents_kernel::Money;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Model families a house-token plan may dispatch.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelFamily {
    Nano,
    Swift,
    Prime,
}

/// The five locked Cloud tiers. Ordering is significant: ladder order is Free → Max.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PlanTier {
    Free,
    Lite,
    Pro,
    Team,
    Max,
}

/// Immutable configuration for one subscription tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanConfig {
    pub tier: PlanTier,
    /// Whole rupiah. For `Team` this is the per-seat price.
    pub price: Money,
    pub allowed_models: &'static [ModelFamily],
    /// Frontier credits included per month (per seat when `pooled` is true).
    pub frontier_credits: u64,
    pub headroom_multiplier: u8,
    pub solo_features: bool,
    pub team_collab: bool,
    pub per_seat: bool,
    pub pooled: bool,
}

const NANO_ONLY: &[ModelFamily] = &[ModelFamily::Nano];
const NANO_SWIFT: &[ModelFamily] = &[ModelFamily::Nano, ModelFamily::Swift];
const ALL_MODELS: &[ModelFamily] = &[ModelFamily::Nano, ModelFamily::Swift, ModelFamily::Prime];

pub const FREE: PlanConfig = PlanConfig {
    tier: PlanTier::Free,
    price: Money::idr(0),
    allowed_models: NANO_ONLY,
    frontier_credits: 0,
    headroom_multiplier: 1,
    solo_features: false,
    team_collab: false,
    per_seat: false,
    pooled: false,
};

pub const LITE: PlanConfig = PlanConfig {
    tier: PlanTier::Lite,
    price: Money::idr(79_000),
    allowed_models: NANO_SWIFT,
    frontier_credits: 1_500,
    headroom_multiplier: 1,
    solo_features: true,
    team_collab: false,
    per_seat: false,
    pooled: false,
};

pub const PRO: PlanConfig = PlanConfig {
    tier: PlanTier::Pro,
    price: Money::idr(199_000),
    allowed_models: ALL_MODELS,
    frontier_credits: 4_000,
    headroom_multiplier: 3,
    solo_features: true,
    team_collab: false,
    per_seat: false,
    pooled: false,
};

pub const TEAM: PlanConfig = PlanConfig {
    tier: PlanTier::Team,
    price: Money::idr(299_000),
    allowed_models: ALL_MODELS,
    frontier_credits: 6_000,
    headroom_multiplier: 3,
    solo_features: true,
    team_collab: true,
    per_seat: true,
    pooled: true,
};

pub const MAX: PlanConfig = PlanConfig {
    tier: PlanTier::Max,
    price: Money::idr(899_000),
    allowed_models: ALL_MODELS,
    frontier_credits: 20_000,
    headroom_multiplier: 3,
    solo_features: true,
    team_collab: true,
    per_seat: false,
    pooled: false,
};

/// Ladder in ascending order, used by the admin forecast and upgrade checks.
pub const PLAN_LADDER: [PlanConfig; 5] = [FREE, LITE, PRO, TEAM, MAX];

/// Pay-as-you-go price per Frontier credit. Top-up grants never expire.
pub const TOPUP_PRICE_PER_CREDIT_IDR: i64 = 30;

impl PlanTier {
    /// Returns the locked config for this tier.
    #[must_use]
    pub const fn config(self) -> &'static PlanConfig {
        match self {
            Self::Free => &FREE,
            Self::Lite => &LITE,
            Self::Pro => &PRO,
            Self::Team => &TEAM,
            Self::Max => &MAX,
        }
    }

    /// Whole-rupiah monthly (or per-seat) price.
    #[must_use]
    pub const fn price_idr(self) -> i64 {
        self.config().price.amount
    }
}

impl PlanConfig {
    /// Whether this plan may dispatch the given model family.
    #[must_use]
    pub fn supports_model(&self, family: ModelFamily) -> bool {
        self.allowed_models.contains(&family)
    }
}

/// Committed, auditable margin figures for one revenue event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarginWorksheet {
    /// Gross charge as collected by Midtrans, PPN included.
    pub revenue_idr: i64,
    pub ppn_idr: i64,
    pub net_revenue_idr: i64,
    /// Provider cost converted from micro-USD using the committed FX rate.
    pub cost_idr: i64,
    pub margin_idr: i64,
    /// Margin as basis points of net revenue.
    pub margin_bps: i64,
}

/// Rounds a quotient half-up without floats; `denominator` must be positive.
fn div_round_half_up(numerator: i128, denominator: i128) -> i128 {
    if numerator >= 0 {
        (numerator + denominator / 2) / denominator
    } else {
        -((-numerator + denominator / 2) / denominator)
    }
}

fn to_i64(value: i128) -> i64 {
    i64::try_from(value).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX })
}

/// Computes the margin worksheet using only integer arithmetic.
///
/// `revenue_idr` is the gross Midtrans amount (PPN inclusive), `fx_usd_to_idr` is
/// whole rupiah per USD, `cost_micro_usd` is provider cost in micro-USD, and
/// `ppn_bps` is the tax rate in basis points (1100 for 11%).
#[must_use]
pub fn compute_margin_idr(
    revenue_idr: i64,
    fx_usd_to_idr: i64,
    cost_micro_usd: u64,
    ppn_bps: u16,
) -> MarginWorksheet {
    let revenue = i128::from(revenue_idr);
    let ppn_rate = i128::from(ppn_bps);
    // Gross includes PPN: ppn = gross * rate / (10_000 + rate).
    let ppn = div_round_half_up(revenue * ppn_rate, 10_000 + ppn_rate);
    let net = revenue - ppn;
    let cost = div_round_half_up(
        i128::from(cost_micro_usd) * i128::from(fx_usd_to_idr),
        1_000_000,
    );
    let margin = net - cost;
    let margin_bps = if net == 0 {
        0
    } else {
        div_round_half_up(margin * 10_000, net)
    };

    MarginWorksheet {
        revenue_idr,
        ppn_idr: to_i64(ppn),
        net_revenue_idr: to_i64(net),
        cost_idr: to_i64(cost),
        margin_idr: to_i64(margin),
        margin_bps: to_i64(margin_bps),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_prices_credits_and_features_are_locked() {
        assert_eq!(PLAN_LADDER.len(), 5);
        assert_eq!(FREE.price, Money::idr(0));
        assert_eq!(LITE.price, Money::idr(79_000));
        assert_eq!(PRO.price, Money::idr(199_000));
        assert_eq!(TEAM.price, Money::idr(299_000));
        assert_eq!(MAX.price, Money::idr(899_000));

        assert_eq!(FREE.frontier_credits, 0);
        assert_eq!(LITE.frontier_credits, 1_500);
        assert_eq!(PRO.frontier_credits, 4_000);
        assert_eq!(TEAM.frontier_credits, 6_000);
        assert_eq!(MAX.frontier_credits, 20_000);

        const {
            assert!(!FREE.solo_features);
            assert!(LITE.solo_features);
            assert!(PRO.solo_features);
            assert!(TEAM.solo_features);
            assert!(MAX.solo_features);
            assert!(!PRO.team_collab);
            assert!(TEAM.team_collab);
            assert!(TEAM.per_seat);
            assert!(TEAM.pooled);
        }
        assert_eq!(PRO.headroom_multiplier, 3);

        assert_eq!(TOPUP_PRICE_PER_CREDIT_IDR, 30);
    }

    #[test]
    fn model_entitlements_follow_the_ladder() {
        assert!(LITE.supports_model(ModelFamily::Swift));
        assert!(!LITE.supports_model(ModelFamily::Prime));
        assert!(PRO.supports_model(ModelFamily::Prime));
        assert!(PlanTier::Free.config().supports_model(ModelFamily::Nano));
        assert!(!PlanTier::Free.config().supports_model(ModelFamily::Swift));
    }

    #[test]
    fn margin_worksheet_uses_integer_math_with_ppn_and_fx() {
        // Rp 199k gross, 11% PPN, $6 cost at Rp 16,000/USD.
        let sheet = compute_margin_idr(199_000, 16_000, 6_000_000, 1_100);
        assert_eq!(sheet.revenue_idr, 199_000);
        assert_eq!(sheet.ppn_idr, 19_721); // 199_000 * 1100 / 11100 rounds half-up.
        assert_eq!(sheet.net_revenue_idr, 179_279);
        assert_eq!(sheet.cost_idr, 96_000);
        assert_eq!(sheet.margin_idr, 83_279);
        assert_eq!(sheet.margin_bps, 4_645);

        // Re-running with identical inputs is bit-for-bit deterministic.
        assert_eq!(sheet, compute_margin_idr(199_000, 16_000, 6_000_000, 1_100));
    }

    #[test]
    fn margin_worksheet_rounds_micro_usd_deterministically() {
        // 1 micro-USD at Rp 16,000/USD is 0.016 IDR → 0 whole rupiah (half-up).
        let sheet = compute_margin_idr(79_000, 16_000, 1, 1_100);
        assert_eq!(sheet.cost_idr, 0);
        assert_eq!(sheet.net_revenue_idr, 71_171);
        assert_eq!(sheet.margin_idr, 71_171);
    }
}
