//! Wilson score interval for binomial pass rates.
//!
//! The nightly eval reports a 95% score interval so a perfect run is not confused
//! with a certainty beyond what the sample supports. Pure arithmetic: no I/O,
//! no dependencies beyond serde, and no panicking paths.

use serde::{Deserialize, Serialize};

/// Two-sided 95% normal quantile (`Phi^-1(0.975)`).
pub const Z_95: f64 = 1.959_963_984_540_054;

/// A binomial pass rate with its Wilson 95% score interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WilsonInterval {
    pub passed: usize,
    pub total: usize,
    /// Observed rate `passed / total`, or `0.0` when `total == 0`.
    pub rate: f64,
    pub lower: f64,
    pub upper: f64,
}

fn clamp_unit(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// Computes the exact Wilson score interval at `z = 1.959963984540054`.
///
/// An empty sample is reported as an all-zero interval instead of producing
/// `NaN`. A `passed > total` input is saturated at `total` so the rate stays in
/// `[0, 1]` rather than requiring the caller to validate first.
#[must_use]
pub fn wilson_95(passed: usize, total: usize) -> WilsonInterval {
    if total == 0 {
        return WilsonInterval {
            passed: 0,
            total: 0,
            rate: 0.0,
            lower: 0.0,
            upper: 0.0,
        };
    }
    let passed = passed.min(total);
    let n = total as f64;
    let rate = passed as f64 / n;
    let z_squared = Z_95 * Z_95;
    let denominator = 1.0 + z_squared / n;
    let center = (rate + z_squared / (2.0 * n)) / denominator;
    let margin = Z_95 * (((rate * (1.0 - rate) + z_squared / (4.0 * n)) / n).sqrt()) / denominator;
    // Force the exact endpoints: rounding in the closed form can otherwise
    // leave a residual epsilon above 0 or below 1 at p=0 and p=1.
    let lower = if passed == 0 {
        0.0
    } else {
        clamp_unit(center - margin)
    };
    let upper = if passed == total {
        1.0
    } else {
        clamp_unit(center + margin)
    };
    WilsonInterval {
        passed,
        total,
        rate,
        lower,
        upper,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() < 1e-9
    }

    #[test]
    fn boundary_cases_match_analytical_values() {
        let empty = wilson_95(0, 0);
        assert_eq!(
            empty,
            WilsonInterval {
                passed: 0,
                total: 0,
                rate: 0.0,
                lower: 0.0,
                upper: 0.0
            }
        );

        let none = wilson_95(0, 15);
        assert!(close(none.lower, 0.0));
        assert!(close(none.upper, 0.203_883_301));

        let all = wilson_95(15, 15);
        assert!(close(all.lower, 0.796_116_699));
        assert!(close(all.upper, 1.0));

        let most = wilson_95(12, 15);
        assert!(close(most.rate, 0.8));
        assert!(close(most.lower, 0.548_145_513));
        assert!(close(most.upper, 0.929_524_507));

        let nightly = wilson_95(60, 60);
        assert!(close(nightly.lower, 0.939_828_148));
        assert!(close(nightly.upper, 1.0));
    }

    #[test]
    fn saturated_and_empty_inputs_stay_finite() {
        let saturated = wilson_95(80, 60);
        assert_eq!(saturated.passed, 60);
        assert_eq!(saturated.total, 60);
        assert!(saturated.upper <= 1.0);
        assert!(saturated.lower <= saturated.upper);
        assert!(wilson_95(0, 0).upper.is_finite());
    }

    #[test]
    fn every_sample_size_brackets_the_observed_rate() {
        for total in 0..=60usize {
            for passed in 0..=total {
                let interval = wilson_95(passed, total);
                assert!(
                    0.0 <= interval.lower
                        && interval.lower <= interval.rate
                        && interval.rate <= interval.upper
                        && interval.upper <= 1.0
                );
            }
        }
    }

    #[test]
    fn json_uses_camel_case_fields() {
        let json = serde_json::to_string(&wilson_95(60, 60)).unwrap_or_default();
        assert!(json.contains("\"lower\""));
        assert!(json.contains("\"upper\""));
    }
}
