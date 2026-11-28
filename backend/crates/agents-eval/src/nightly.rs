//! 60 deterministic nightly scenarios: four categories, fifteen cases each.
//!
//! No network, model spend or database is involved. Routing cases drive the
//! real `agents-runtime` harness with scripted stubs; the other three categories
//! use I/O-free evaluators that mirror the production invariants of their
//! crates (the eval crate intentionally depends on runtime + kernel only).

mod prism;
mod rag;
mod routing;
mod safety;

use serde::{Deserialize, Serialize};

use crate::ScenarioResult;
use crate::stats::{WilsonInterval, wilson_95};

/// Scenario count pinned by the nightly contract.
pub const SCENARIOS_PER_CATEGORY: usize = 15;
pub const NIGHTLY_SCENARIO_COUNT: usize = SCENARIOS_PER_CATEGORY * 4;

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

/// Runs all 60 scenarios and folds them into a single report.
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
    async fn nightly_runs_exactly_sixty_scenarios_fifteen_per_category() {
        let run = run_nightly_suite().await;
        assert_eq!(run.summary.scenario_count, NIGHTLY_SCENARIO_COUNT);
        assert_eq!(run.scenarios.len(), NIGHTLY_SCENARIO_COUNT);
        for category in NightlyCategory::ALL {
            let count = run
                .scenarios
                .iter()
                .filter(|(item, _)| *item == category)
                .count();
            assert_eq!(count, SCENARIOS_PER_CATEGORY, "category {category:?}");
        }
    }

    #[tokio::test]
    async fn nightly_passes_sixty_of_sixty_with_ordered_intervals() {
        let run = run_nightly_suite().await;
        assert_eq!(run.summary.passed, 60, "failures: {:?}", run.scenarios);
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
        assert_eq!(run.summary.overall.total, 60);
        for category in [
            &run.summary.categories.routing,
            &run.summary.categories.rag,
            &run.summary.categories.prism,
            &run.summary.categories.safety,
        ] {
            assert_eq!(category.scenario_count, 15);
            assert_eq!(category.passed, 15);
            assert_eq!(category.interval.total, 15);
        }
    }

    #[tokio::test]
    async fn nightly_json_has_the_documented_shape() {
        let summary = run_nightly_summary().await;
        let json = serde_json::to_string(&summary).unwrap_or_default();
        for field in [
            "\"suite\":\"nightly\"",
            "\"scenarioCount\":60",
            "\"passed\":60",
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
