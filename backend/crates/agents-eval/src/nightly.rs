//! Deterministic nightly scenarios: fifteen cases each for routing, rag and
//! safety, plus the Prism category's own count (`PRISM_SCENARIOS_PER_CATEGORY`).
//!
//! No network, model spend or database is involved. Routing cases drive the
//! real `agents-runtime` harness with scripted stubs; Prism cases drive the
//! real `agents-prism` / `agents-sandbox` code (including recorded-answer
//! replays from `fixtures/prism/`); the remaining two categories use I/O-free
//! evaluators that mirror the production invariants of their crates.

mod prism;
mod prism_replay;
mod rag;
mod routing;
mod safety;

use serde::{Deserialize, Serialize};

use crate::ScenarioResult;
use crate::stats::{WilsonInterval, wilson_95};

/// Scenario count for routing, rag and safety, pinned by the nightly contract.
pub const SCENARIOS_PER_CATEGORY: usize = 15;
/// Prism carries its own count: one scenario per production rule, plus the
/// recorded-answer replays (one good answer per kind, plus the bad ones).
pub const PRISM_SCENARIOS_PER_CATEGORY: usize = 50;
pub const NIGHTLY_SCENARIO_COUNT: usize = SCENARIOS_PER_CATEGORY * 3 + PRISM_SCENARIOS_PER_CATEGORY;

/// The four nightly scenario families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NightlyCategory {
    Routing,
    Rag,
    Prism,
    Safety,
}

impl NightlyCategory {
    pub const ALL: [Self; 4] = [Self::Routing, Self::Rag, Self::Prism, Self::Safety];

    /// Pinned scenario count for this category.
    #[must_use]
    pub const fn scenario_count(self) -> usize {
        match self {
            Self::Prism => PRISM_SCENARIOS_PER_CATEGORY,
            Self::Routing | Self::Rag | Self::Safety => SCENARIOS_PER_CATEGORY,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Routing => "routing",
            Self::Rag => "rag",
            Self::Prism => "prism",
            Self::Safety => "safety",
        }
    }
}

/// One category's result and its own Wilson 95% interval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryReport {
    pub scenario_count: usize,
    pub passed: usize,
    pub failed: usize,
    pub interval: WilsonInterval,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NightlyCategories {
    pub routing: CategoryReport,
    pub rag: CategoryReport,
    pub prism: CategoryReport,
    pub safety: CategoryReport,
}

/// JSON report printed by `--suite nightly`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NightlySummary {
    pub suite: String,
    pub scenario_count: usize,
    pub passed: usize,
    pub failed: usize,
    pub overall: WilsonInterval,
    pub categories: NightlyCategories,
}

/// Full run including per-scenario detail, kept in-process for the unit tests.
#[derive(Debug, Clone)]
pub struct NightlyRun {
    pub summary: NightlySummary,
    pub scenarios: Vec<(NightlyCategory, ScenarioResult)>,
}

fn category_report(scenarios: &[ScenarioResult]) -> CategoryReport {
    let passed = scenarios.iter().filter(|item| item.passed).count();
    let failed = scenarios.len().saturating_sub(passed);
    CategoryReport {
        scenario_count: scenarios.len(),
        passed,
        failed,
        interval: wilson_95(passed, scenarios.len()),
    }
}

/// Runs every nightly scenario and folds them into a single report.
#[must_use]
pub async fn run_nightly_suite() -> NightlyRun {
    let groups = [
        (NightlyCategory::Routing, routing::run().await),
        (NightlyCategory::Rag, rag::run().await),
        (NightlyCategory::Prism, prism::run().await),
        (NightlyCategory::Safety, safety::run().await),
    ];
    let scenarios: Vec<(NightlyCategory, ScenarioResult)> = groups
        .into_iter()
        .flat_map(|(category, results)| results.into_iter().map(move |result| (category, result)))
        .collect();
    let passed = scenarios.iter().filter(|(_, item)| item.passed).count();
    let total = scenarios.len();
    let report = |category: NightlyCategory| {
        let results: Vec<ScenarioResult> = scenarios
            .iter()
            .filter(|(item, _)| *item == category)
            .map(|(_, item)| item.clone())
            .collect();
        category_report(&results)
    };
    NightlyRun {
        summary: NightlySummary {
            suite: "nightly".to_owned(),
            scenario_count: total,
            passed,
            failed: total.saturating_sub(passed),
            overall: wilson_95(passed, total),
            categories: NightlyCategories {
                routing: report(NightlyCategory::Routing),
                rag: report(NightlyCategory::Rag),
                prism: report(NightlyCategory::Prism),
                safety: report(NightlyCategory::Safety),
            },
        },
        scenarios,
    }
}

/// Convenience entry point used by the CLI.
#[must_use]
pub async fn run_nightly_summary() -> NightlySummary {
    run_nightly_suite().await.summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nightly_runs_pinned_counts_fifteen_except_prism() {
        let run = run_nightly_suite().await;
        assert_eq!(run.summary.scenario_count, NIGHTLY_SCENARIO_COUNT);
        assert_eq!(run.scenarios.len(), NIGHTLY_SCENARIO_COUNT);
        for category in NightlyCategory::ALL {
            let count = run
                .scenarios
                .iter()
                .filter(|(item, _)| *item == category)
                .count();
            assert_eq!(count, category.scenario_count(), "category {category:?}");
        }
        assert_eq!(SCENARIOS_PER_CATEGORY, 15);
        assert_eq!(PRISM_SCENARIOS_PER_CATEGORY, 50);
        assert_eq!(NIGHTLY_SCENARIO_COUNT, 95);
    }

    #[tokio::test]
    async fn nightly_passes_all_with_ordered_intervals() {
        let run = run_nightly_suite().await;
        assert_eq!(
            run.summary.passed, NIGHTLY_SCENARIO_COUNT,
            "failures: {:?}",
            run.scenarios
        );
        assert_eq!(run.summary.failed, 0);
        let intervals = [
            run.summary.overall,
            run.summary.categories.routing.interval,
            run.summary.categories.rag.interval,
            run.summary.categories.prism.interval,
            run.summary.categories.safety.interval,
        ];
        for interval in intervals {
            assert!(
                0.0 <= interval.lower
                    && interval.lower <= interval.rate
                    && interval.rate <= interval.upper
                    && interval.upper <= 1.0,
                "invalid interval: {interval:?}"
            );
        }
        assert_eq!(run.summary.overall.total, NIGHTLY_SCENARIO_COUNT);
        for (category, report) in [
            (NightlyCategory::Routing, &run.summary.categories.routing),
            (NightlyCategory::Rag, &run.summary.categories.rag),
            (NightlyCategory::Prism, &run.summary.categories.prism),
            (NightlyCategory::Safety, &run.summary.categories.safety),
        ] {
            assert_eq!(report.scenario_count, category.scenario_count());
            assert_eq!(report.passed, category.scenario_count());
            assert_eq!(report.interval.total, category.scenario_count());
        }
    }

    #[tokio::test]
    async fn nightly_json_has_the_documented_shape() {
        let summary = run_nightly_summary().await;
        let json = serde_json::to_string(&summary).unwrap_or_default();
        for field in [
            "\"suite\":\"nightly\"",
            &format!("\"scenarioCount\":{NIGHTLY_SCENARIO_COUNT}"),
            &format!("\"passed\":{NIGHTLY_SCENARIO_COUNT}"),
            "\"failed\":0",
            "\"overall\"",
            "\"categories\"",
            "\"routing\"",
            "\"rag\"",
            "\"prism\"",
            "\"safety\"",
        ] {
            assert!(json.contains(field), "missing {field} in {json}");
        }
    }
}
