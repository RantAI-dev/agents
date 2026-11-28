//! Weighted house-token weekly limiter.
//!
//! Requests consume weighted tokens (Nano 1, Swift 3, Prime 10) from a weekly
//! Redis budget. A limit decision may suggest an **equal-or-cheaper** fallback,
//! never a more expensive one — an expensive fallback must never happen silently.

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Relative cost of one house-token call by model family.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelWeight {
    Nano = 1,
    Swift = 3,
    Prime = 10,
}

impl ModelWeight {
    /// Weighted token cost of one call.
    #[must_use]
    pub const fn weighted_tokens(self) -> u64 {
        self as u64
    }

    /// Stable wire name used for fallback hints.
    #[must_use]
    pub const fn model_name(self) -> &'static str {
        match self {
            Self::Nano => "nano",
            Self::Swift => "swift",
            Self::Prime => "prime",
        }
    }
}

/// A candidate downgrade suggested when the weekly budget is exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EqualCostFallback {
    pub model: &'static str,
    pub weight: ModelWeight,
}

/// Result of evaluating a weekly-budget request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeeklyLimitDecision {
    Allowed {
        remaining_weighted: u64,
    },
    LimitReached {
        retry_after_seconds: u64,
        equal_cost_fallback: Option<&'static str>,
    },
}

/// Atomically increments the weekly weighted counter in Redis.
///
/// `KEYS[1]` is `weekly:{tenant_id}:{iso_week}`, `ARGV[1]` is the request cost,
/// `ARGV[2]` the weekly budget, `ARGV[3]` the seconds until the weekly reset.
/// Returns `{ allowed (0|1), remaining_weighted, retry_after_seconds }`. The
/// key TTL is the reset window, so ISO-week rollover cannot leak stale spend.
pub const WEEKLY_LIMITER_LUA: &str = r#"
local key = KEYS[1]
local cost = tonumber(ARGV[1])
local budget = tonumber(ARGV[2])
local reset_seconds = tonumber(ARGV[3])

local used = tonumber(redis.call('GET', key) or '0')
if used + cost > budget then
  local ttl = redis.call('TTL', key)
  if ttl < 0 then ttl = reset_seconds end
  return {0, 0, ttl}
end

local new_used = redis.call('INCRBY', key, cost)
if redis.call('TTL', key) < 0 then
  redis.call('EXPIRE', key, reset_seconds)
end
return {1, budget - new_used, 0}
"#;

/// Evaluates a request against an already-loaded weekly counter.
#[must_use]
pub fn evaluate_weekly_limit(
    used_weighted: u64,
    budget_weighted: u64,
    requested: ModelWeight,
    retry_after_seconds: u64,
    fallback: Option<EqualCostFallback>,
) -> WeeklyLimitDecision {
    let cost = requested.weighted_tokens();
    let projected = used_weighted.saturating_add(cost);
    if projected <= budget_weighted {
        return WeeklyLimitDecision::Allowed {
            remaining_weighted: budget_weighted - projected,
        };
    }

    // Guard rail: a fallback that costs more than the original request is never
    // advertised, even if a caller supplies one.
    let equal_cost = fallback.and_then(|candidate| {
        (candidate.weight.weighted_tokens() <= cost).then_some(candidate.model)
    });
    WeeklyLimitDecision::LimitReached {
        retry_after_seconds,
        equal_cost_fallback: equal_cost,
    }
}

/// Deterministic seconds until the next Monday 00:00:00 UTC reset.
#[must_use]
pub fn seconds_until_weekly_reset(now: DateTime<Utc>) -> u64 {
    let days_until_monday = u64::from(7 - now.weekday().num_days_from_monday());
    let seconds_today =
        u64::from(now.hour()) * 3_600 + u64::from(now.minute()) * 60 + u64::from(now.second());
    days_until_monday * 86_400 - seconds_today
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .map(|parsed| parsed.with_timezone(&Utc))
            .unwrap_or(DateTime::UNIX_EPOCH)
    }

    #[test]
    fn weights_and_names_are_locked() {
        assert_eq!(ModelWeight::Nano.weighted_tokens(), 1);
        assert_eq!(ModelWeight::Swift.weighted_tokens(), 3);
        assert_eq!(ModelWeight::Prime.weighted_tokens(), 10);
        assert_eq!(ModelWeight::Nano.model_name(), "nano");
        assert_eq!(ModelWeight::Swift.model_name(), "swift");
        assert_eq!(ModelWeight::Prime.model_name(), "prime");
    }

    #[test]
    fn allowed_decrements_remaining_weighted_budget() {
        assert_eq!(
            evaluate_weekly_limit(5, 10, ModelWeight::Swift, 999, None),
            WeeklyLimitDecision::Allowed {
                remaining_weighted: 2
            }
        );
        // Exactly at budget is still allowed, with zero headroom left.
        assert_eq!(
            evaluate_weekly_limit(7, 10, ModelWeight::Swift, 999, None),
            WeeklyLimitDecision::Allowed {
                remaining_weighted: 0
            }
        );
    }

    #[test]
    fn expensive_fallback_is_never_offered() {
        let decision = evaluate_weekly_limit(
            9,
            10,
            ModelWeight::Swift,
            3_600,
            Some(EqualCostFallback {
                model: "prime",
                weight: ModelWeight::Prime,
            }),
        );
        assert_eq!(
            decision,
            WeeklyLimitDecision::LimitReached {
                retry_after_seconds: 3_600,
                equal_cost_fallback: None,
            }
        );
    }

    #[test]
    fn limit_reached_uses_deterministic_retry_and_equal_cost_fallback() {
        let decision = evaluate_weekly_limit(
            8,
            10,
            ModelWeight::Prime,
            1_200,
            Some(EqualCostFallback {
                model: "nano",
                weight: ModelWeight::Nano,
            }),
        );
        assert_eq!(
            decision,
            WeeklyLimitDecision::LimitReached {
                retry_after_seconds: 1_200,
                equal_cost_fallback: Some("nano"),
            }
        );

        let retry = seconds_until_weekly_reset(ts("2026-12-06T23:00:00Z")); // Sunday
        assert_eq!(retry, 3_600);
        let monday = seconds_until_weekly_reset(ts("2026-12-07T00:00:00Z"));
        assert_eq!(monday, 604_800);
        let late_monday = seconds_until_weekly_reset(ts("2026-11-30T23:59:59Z"));
        assert_eq!(late_monday, 518_401);
    }

    #[test]
    fn lua_script_keeps_weekly_ttl_and_atomic_increment() {
        assert!(WEEKLY_LIMITER_LUA.contains("KEYS[1]"));
        assert!(WEEKLY_LIMITER_LUA.contains("INCRBY"));
        assert!(WEEKLY_LIMITER_LUA.contains("EXPIRE"));
        assert!(WEEKLY_LIMITER_LUA.contains("used + cost > budget"));
    }
}
