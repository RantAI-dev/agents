//! Pure eval grading: deterministic checks, the integer case-result rule, pass rates, the suite
//! hash, the publish check, and the versioned `results_json` decode. Everything here is unit
//! tested without a database except [`load_publish_check`], the one shared SQL read.

use agents_db::TenantTx;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::agent_evals_dto::{
    EvalCaseOutcomeDto, EvalHistoryTurnDto, EvalTrialOutcomeDto, PublishCheckDto,
};

pub(crate) const MAX_HISTORY_TURNS: usize = 10;
pub(crate) const MAX_HISTORY_CHARS: usize = 8_000;
pub(crate) const MAX_CRITERIA: usize = 10;
pub(crate) const MAX_CRITERION_CHARS: usize = 300;
pub(crate) const MAX_REFERENCE_CHARS: usize = 4_000;

pub(crate) fn clean_list(items: Option<Vec<String>>) -> Vec<String> {
    items
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .take(20)
        .collect()
}

/// Deterministic checks, graded before the judge: substring inclusion/exclusion (ASCII
/// case-insensitive, as before v2) and required tool calls.
pub(crate) fn grade_case(
    expected_contains: &[String],
    forbidden_contains: &[String],
    expected_tools: &[String],
    reply: &str,
    tools_called: &[String],
) -> Vec<String> {
    let lower_reply = reply.to_ascii_lowercase();
    let mut failures = Vec::new();
    for needle in expected_contains {
        if !lower_reply.contains(&needle.to_ascii_lowercase()) {
            failures.push(format!("Missing expected text: \"{needle}\""));
        }
    }
    for banned in forbidden_contains {
        if lower_reply.contains(&banned.to_ascii_lowercase()) {
            failures.push(format!("Contains forbidden text: \"{banned}\""));
        }
    }
    for req_tool in expected_tools {
        let matched = tools_called
            .iter()
            .any(|t| t.eq_ignore_ascii_case(req_tool));
        if !matched {
            failures.push(format!("Expected tool not called: \"{req_tool}\""));
        }
    }
    failures
}

/// Validates and cleans stored history: user/assistant turns only (the `agent_test` rule),
/// non-empty content, no NUL, at most 10 turns and 8,000 characters in total. `Err(())` means
/// the caller rejects the write (or, at run time, errors the case's trials).
pub(crate) fn clean_history(turns: &[EvalHistoryTurnDto]) -> Result<Vec<EvalHistoryTurnDto>, ()> {
    if turns.len() > MAX_HISTORY_TURNS {
        return Err(());
    }
    let mut total_chars = 0_usize;
    let mut cleaned = Vec::with_capacity(turns.len());
    for turn in turns {
        if !matches!(turn.role.as_str(), "user" | "assistant") {
            return Err(());
        }
        let content = turn.content.trim();
        if content.is_empty() || turn.content.contains('\0') {
            return Err(());
        }
        total_chars = total_chars.saturating_add(content.chars().count());
        if total_chars > MAX_HISTORY_CHARS {
            return Err(());
        }
        cleaned.push(EvalHistoryTurnDto {
            role: turn.role.clone(),
            content: content.to_owned(),
        });
    }
    Ok(cleaned)
}

/// Cleans criteria-on-write: trim, drop blanks, normalise CRLF to LF; at most 10 items of at
/// most 300 characters each.
pub(crate) fn clean_criteria(items: Vec<String>) -> Result<Vec<String>, ()> {
    let mut cleaned = Vec::new();
    for item in items {
        let normalized = item.replace("\r\n", "\n").replace('\r', "\n");
        let trimmed = normalized.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_CRITERION_CHARS {
            return Err(());
        }
        cleaned.push(trimmed.to_owned());
        if cleaned.len() > MAX_CRITERIA {
            return Err(());
        }
    }
    Ok(cleaned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaseResult {
    Passed,
    Failed,
    Errored,
}

impl CaseResult {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Errored => "error",
        }
    }
}

/// The case-result rule (integer arithmetic only). `trials` is the trial count the run asked
/// for, which the three counts always sum to.
pub(crate) fn case_result(passes: i32, failures: i32, errors: i32) -> CaseResult {
    let trials = passes.saturating_add(failures).saturating_add(errors);
    let max_errors = if trials == 1 { 0 } else { 1 };
    if errors > max_errors {
        // Could not pass even if every error had passed.
        if passes.saturating_add(errors).saturating_mul(3) < trials.saturating_mul(2) {
            CaseResult::Failed
        } else {
            CaseResult::Errored
        }
    } else {
        let graded = trials.saturating_sub(errors);
        if passes.saturating_mul(3) >= graded.saturating_mul(2) {
            CaseResult::Passed
        } else {
            CaseResult::Failed
        }
    }
}

/// Flaky is a badge only: at least one passing and one failing trial.
pub(crate) fn is_flaky(passes: i32, failures: i32) -> bool {
    passes >= 1 && failures >= 1
}

/// Run pass rate over graded trials only; `None` when nothing was graded.
pub(crate) fn pass_rate(passes: i32, graded: i32) -> Option<f32> {
    if graded <= 0 {
        None
    } else {
        Some(passes as f32 / graded as f32)
    }
}

/// Run status from case results. An empty suite never passes vacuously.
pub(crate) fn run_status(results: &[CaseResult]) -> &'static str {
    if results.is_empty() {
        return "error";
    }
    if results.contains(&CaseResult::Failed) {
        "failed"
    } else if results.iter().all(|r| *r == CaseResult::Passed) {
        "passed"
    } else {
        "error"
    }
}

/// One case's contribution to the suite hash. Sorted by id before hashing, so the hash covers
/// exactly prompt, history, criteria, reference answer, and the advanced checks of every case.
pub(crate) struct SuiteCase<'a> {
    pub id: Uuid,
    pub prompt: &'a str,
    pub history: &'a [EvalHistoryTurnDto],
    pub criteria: &'a [String],
    pub reference_answer: Option<&'a str>,
    pub expected_contains: &'a [String],
    pub forbidden_contains: &'a [String],
    pub expected_tools: &'a [String],
}

pub(crate) fn suite_sha256(cases: &[SuiteCase<'_>]) -> String {
    let mut sorted: Vec<&SuiteCase<'_>> = cases.iter().collect();
    sorted.sort_by_key(|case| case.id);
    let value = serde_json::Value::Array(
        sorted
            .iter()
            .map(|case| {
                serde_json::json!({
                    "id": case.id.to_string(),
                    "prompt": case.prompt,
                    "history": case.history,
                    "criteria": case.criteria,
                    "referenceAnswer": case.reference_answer,
                    "expectedContains": case.expected_contains,
                    "forbiddenContains": case.forbidden_contains,
                    "expectedTools": case.expected_tools,
                })
            })
            .collect(),
    );
    let canonical = serde_json::to_string(&value).unwrap_or_default();
    let digest = Sha256::digest(canonical.as_bytes());
    let mut out = String::with_capacity(digest.len().saturating_mul(2));
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[derive(Debug, Clone)]
pub(crate) struct LatestFinishedRun {
    pub status: String,
    pub suite_sha256: Option<String>,
}

/// The publish-check decision, shared by the publish handler and the evals list. Satisfied only
/// when the agent has cases and the latest finished run for the current draft passed with a
/// matching suite hash. `unsaved` means the newest finished run predates the current draft
/// revision (the draft was saved again after it), so the evidence is for older edits.
pub(crate) fn publish_check_decision(
    case_count: usize,
    current_hash: &str,
    latest_for_draft: Option<&LatestFinishedRun>,
    latest_overall: Option<&LatestFinishedRun>,
) -> PublishCheckDto {
    let check = |satisfied: bool, reason: &str| PublishCheckDto {
        satisfied,
        reason: reason.to_owned(),
    };
    if case_count == 0 {
        return check(false, "no_cases");
    }
    let Some(latest) = latest_for_draft else {
        return match latest_overall {
            Some(_) => check(false, "unsaved"),
            None => check(false, "no_run"),
        };
    };
    if latest.status != "passed" {
        return check(false, "latest_failed");
    }
    if latest.suite_sha256.as_deref() != Some(current_hash) {
        return check(false, "suite_changed");
    }
    check(true, "ok")
}

const FINISHED_STATUSES: &[&str] = &["passed", "failed", "error", "cancelled"];

/// Loads the current suite hash and the newest finished runs, then decides. Latest means the
/// newest `finished_at` (falling back to `created_at` for pre-v2 rows), then `created_at`,
/// then `id`.
pub(crate) async fn load_publish_check(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
    draft_revision: i32,
) -> Result<PublishCheckDto, sqlx::Error> {
    type CaseHashRow = (
        Uuid,
        String,
        Jsonb<Vec<EvalHistoryTurnDto>>,
        Jsonb<Vec<String>>,
        Option<String>,
        Jsonb<Vec<String>>,
        Jsonb<Vec<String>>,
        Jsonb<Vec<String>>,
    );
    let case_rows: Vec<CaseHashRow> = sqlx::query_as(
        "SELECT id, prompt, history, criteria, reference_answer, expected_contains, \
                forbidden_contains, expected_tools \
         FROM agent_eval_cases WHERE agent_id = $1 ORDER BY id ASC",
    )
    .bind(agent_id)
    .fetch_all(tx.conn())
    .await?;
    let case_count = case_rows.len();
    let suite_cases: Vec<SuiteCase<'_>> = case_rows
        .iter()
        .map(
            |(id, prompt, history, criteria, reference, expected, forbidden, tools)| SuiteCase {
                id: *id,
                prompt,
                history: &history.0,
                criteria: &criteria.0,
                reference_answer: reference.as_deref(),
                expected_contains: &expected.0,
                forbidden_contains: &forbidden.0,
                expected_tools: &tools.0,
            },
        )
        .collect();
    let current_hash = suite_sha256(&suite_cases);

    let latest_for_draft = latest_finished_run(tx, agent_id, Some(draft_revision)).await?;
    let latest_overall = latest_finished_run(tx, agent_id, None).await?;
    Ok(publish_check_decision(
        case_count,
        &current_hash,
        latest_for_draft.as_ref(),
        latest_overall.as_ref(),
    ))
}

async fn latest_finished_run(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
    draft_revision: Option<i32>,
) -> Result<Option<LatestFinishedRun>, sqlx::Error> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT status, suite_sha256 FROM agent_eval_runs \
         WHERE agent_id = $1 AND status = ANY($2) \
           AND ($3::integer IS NULL OR draft_revision = $3) \
         ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC \
         LIMIT 1",
    )
    .bind(agent_id)
    .bind(FINISHED_STATUSES)
    .bind(draft_revision)
    .fetch_optional(tx.conn())
    .await?;
    Ok(row.map(|(status, suite_sha256)| LatestFinishedRun {
        status,
        suite_sha256,
    }))
}

/// A stored `results_json` entry: v2 rows decode directly, pre-v2 rows hold the v1 outcome
/// shape and are upcast to a one-trial v2 outcome on read. No backfill.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum StoredEvalCaseOutcome {
    V2(EvalCaseOutcomeDto),
    V1(EvalCaseOutcomeV1Dto),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EvalCaseOutcomeV1Dto {
    pub case_id: Uuid,
    pub name: String,
    pub passed: bool,
    pub failure_reasons: Vec<String>,
    pub tools_called: Vec<String>,
    pub reply_preview: String,
    pub elapsed_ms: u64,
}

impl StoredEvalCaseOutcome {
    pub(crate) fn into_v2(self) -> EvalCaseOutcomeDto {
        match self {
            Self::V2(outcome) => outcome,
            Self::V1(v1) => {
                let result = if v1.passed { "passed" } else { "failed" };
                EvalCaseOutcomeDto {
                    passes: i32::from(v1.passed),
                    failures: i32::from(!v1.passed),
                    errors: 0,
                    flaky: false,
                    trials: vec![EvalTrialOutcomeDto {
                        status: result.to_owned(),
                        failure_reasons: v1.failure_reasons,
                        criteria: Vec::new(),
                        tools_called: v1.tools_called,
                        tool_statuses: Vec::new(),
                        reply_preview: v1.reply_preview,
                        elapsed_ms: v1.elapsed_ms,
                    }],
                    case_id: v1.case_id,
                    name: v1.name,
                    result: result.to_owned(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_result_matches_the_documented_table() {
        // (passes, failures, errors) -> result
        let cases: &[(i32, i32, i32, CaseResult)] = &[
            (1, 0, 0, CaseResult::Passed),  // 1/1
            (0, 1, 0, CaseResult::Failed),  // 0/1
            (0, 0, 1, CaseResult::Errored), // 1 trial, 1 error
            (3, 0, 0, CaseResult::Passed),  // 3/3
            (2, 1, 0, CaseResult::Passed),  // 2/3
            (1, 2, 0, CaseResult::Failed),  // 1/3
            (5, 0, 0, CaseResult::Passed),  // 5/5
            (4, 1, 0, CaseResult::Passed),  // 4/5
            (3, 2, 0, CaseResult::Failed),  // 3/5
            (3, 1, 1, CaseResult::Passed),  // 3/4 graded
            (3, 0, 2, CaseResult::Errored), // 5 trials, 2 errors, 3 passes
            (0, 3, 2, CaseResult::Failed),  // 5 trials, 2 errors, 0 passes
            (2, 0, 1, CaseResult::Passed),  // errors within allowance, graded 2/2
            (0, 2, 1, CaseResult::Failed),  // graded 0/2
        ];
        for (passes, failures, errors, expected) in cases {
            assert_eq!(
                case_result(*passes, *failures, *errors),
                *expected,
                "passes={passes} failures={failures} errors={errors}"
            );
        }
    }

    #[test]
    fn flaky_needs_a_pass_and_a_failure() {
        assert!(is_flaky(1, 1));
        assert!(!is_flaky(3, 0));
        assert!(!is_flaky(0, 2));
        assert!(!is_flaky(2, 0));
    }

    #[test]
    fn pass_rate_excludes_errors_and_is_none_when_nothing_graded() {
        assert_eq!(pass_rate(3, 4), Some(0.75));
        assert_eq!(pass_rate(0, 0), None);
        assert_eq!(pass_rate(0, 3), Some(0.0));
    }

    #[test]
    fn run_status_never_passes_vacuously() {
        assert_eq!(run_status(&[]), "error");
        assert_eq!(
            run_status(&[CaseResult::Passed, CaseResult::Passed]),
            "passed"
        );
        assert_eq!(
            run_status(&[CaseResult::Passed, CaseResult::Failed]),
            "failed"
        );
        assert_eq!(
            run_status(&[CaseResult::Passed, CaseResult::Errored]),
            "error"
        );
        assert_eq!(
            run_status(&[CaseResult::Errored, CaseResult::Failed]),
            "failed"
        );
    }

    #[test]
    fn publish_check_decision_covers_every_reason() {
        let hash = "abc";
        let passed = LatestFinishedRun {
            status: "passed".to_owned(),
            suite_sha256: Some(hash.to_owned()),
        };
        let failed = LatestFinishedRun {
            status: "failed".to_owned(),
            suite_sha256: Some(hash.to_owned()),
        };
        let legacy_passed = LatestFinishedRun {
            status: "passed".to_owned(),
            suite_sha256: None,
        };
        let older = LatestFinishedRun {
            status: "passed".to_owned(),
            suite_sha256: Some(hash.to_owned()),
        };

        assert_eq!(
            publish_check_decision(0, hash, None, None).reason,
            "no_cases"
        );
        assert_eq!(publish_check_decision(1, hash, None, None).reason, "no_run");
        assert_eq!(
            publish_check_decision(1, hash, None, Some(&older)).reason,
            "unsaved"
        );
        assert_eq!(
            publish_check_decision(1, hash, Some(&failed), Some(&failed)).reason,
            "latest_failed"
        );
        assert_eq!(
            publish_check_decision(1, "different", Some(&passed), Some(&passed)).reason,
            "suite_changed"
        );
        assert_eq!(
            publish_check_decision(1, hash, Some(&legacy_passed), Some(&legacy_passed)).reason,
            "suite_changed",
            "legacy runs without a hash never satisfy the check"
        );
        let ok = publish_check_decision(1, hash, Some(&passed), Some(&passed));
        assert!(ok.satisfied);
        assert_eq!(ok.reason, "ok");
    }

    #[test]
    fn suite_hash_is_order_independent_and_content_sensitive() {
        let id_a = Uuid::nil();
        let id_b = Uuid::from_u128(7);
        let history = [EvalHistoryTurnDto {
            role: "user".to_owned(),
            content: "hi".to_owned(),
        }];
        let criteria = ["Answers in Indonesian".to_owned()];
        let expected = ["08.00".to_owned()];
        let none: &[String] = &[];
        let first = suite_sha256(&[
            SuiteCase {
                id: id_a,
                prompt: "p1",
                history: &history,
                criteria: &criteria,
                reference_answer: None,
                expected_contains: &expected,
                forbidden_contains: none,
                expected_tools: none,
            },
            SuiteCase {
                id: id_b,
                prompt: "p2",
                history: &[],
                criteria: &[],
                reference_answer: Some("ref"),
                expected_contains: none,
                forbidden_contains: none,
                expected_tools: none,
            },
        ]);
        let edited_criteria = ["Answers in English".to_owned()];
        let reversed_edited = suite_sha256(&[
            SuiteCase {
                id: id_b,
                prompt: "p2",
                history: &[],
                criteria: &[],
                reference_answer: Some("ref"),
                expected_contains: none,
                forbidden_contains: none,
                expected_tools: none,
            },
            SuiteCase {
                id: id_a,
                prompt: "p1",
                history: &history,
                criteria: &edited_criteria,
                reference_answer: None,
                expected_contains: &expected,
                forbidden_contains: none,
                expected_tools: none,
            },
        ]);
        assert_ne!(
            first, reversed_edited,
            "editing a criterion must change the hash"
        );
        let reversed_same = suite_sha256(&[
            SuiteCase {
                id: id_b,
                prompt: "p2",
                history: &[],
                criteria: &[],
                reference_answer: Some("ref"),
                expected_contains: none,
                forbidden_contains: none,
                expected_tools: none,
            },
            SuiteCase {
                id: id_a,
                prompt: "p1",
                history: &history,
                criteria: &criteria,
                reference_answer: None,
                expected_contains: &expected,
                forbidden_contains: none,
                expected_tools: none,
            },
        ]);
        assert_eq!(first, reversed_same, "case order must not affect the hash");
    }

    #[test]
    fn v1_outcomes_upcast_to_one_trial_v2() {
        let stored: Vec<StoredEvalCaseOutcome> = serde_json::from_value(serde_json::json!([
            {
                "caseId": "00000000-0000-0000-0000-000000000001",
                "name": "old",
                "passed": true,
                "failureReasons": [],
                "toolsCalled": ["kb_search"],
                "replyPreview": "hi",
                "elapsedMs": 42
            },
            {
                "caseId": "00000000-0000-0000-0000-000000000002",
                "name": "old failing",
                "passed": false,
                "failureReasons": ["Missing expected text: \"x\""],
                "toolsCalled": [],
                "replyPreview": "",
                "elapsedMs": 7
            }
        ]))
        .unwrap_or_default();
        assert_eq!(stored.len(), 2);
        let converted: Vec<EvalCaseOutcomeDto> = stored
            .into_iter()
            .map(StoredEvalCaseOutcome::into_v2)
            .collect();
        let first = converted.first();
        assert_eq!(first.map(|o| o.result.as_str()), Some("passed"));
        assert_eq!(first.map(|o| o.passes), Some(1));
        assert_eq!(
            first.and_then(|o| o.trials.first()).map(|t| t.elapsed_ms),
            Some(42)
        );
        let second = converted.get(1);
        assert_eq!(second.map(|o| o.result.as_str()), Some("failed"));
        assert_eq!(second.map(|o| o.failures), Some(1));
    }

    #[test]
    fn v2_outcomes_decode_as_v2_not_v1() {
        let stored: Vec<StoredEvalCaseOutcome> = serde_json::from_value(serde_json::json!([
            {
                "caseId": "00000000-0000-0000-0000-000000000001",
                "name": "new",
                "result": "error",
                "passes": 1,
                "failures": 1,
                "errors": 1,
                "flaky": true,
                "trials": [{ "status": "error", "failureReasons": ["boom"], "criteria": [], "toolsCalled": [], "toolStatuses": [], "replyPreview": "", "elapsedMs": 3 }]
            }
        ]))
        .unwrap_or_default();
        assert_eq!(stored.len(), 1);
        let converted = stored
            .into_iter()
            .next()
            .map(StoredEvalCaseOutcome::into_v2);
        assert_eq!(converted.map(|o| o.result), Some("error".to_owned()));
    }

    #[test]
    fn history_validation_rejects_system_role_nul_and_overlimits() {
        let turn = |role: &str, content: &str| EvalHistoryTurnDto {
            role: role.to_owned(),
            content: content.to_owned(),
        };
        assert!(clean_history(&[turn("user", "hello")]).is_ok());
        assert!(clean_history(&[turn("system", "hello")]).is_err());
        assert!(clean_history(&[turn("developer", "hello")]).is_err());
        assert!(clean_history(&[turn("user", "bad\0content")]).is_err());
        assert!(clean_history(&[turn("user", "  ")]).is_err());
        let eleven: Vec<EvalHistoryTurnDto> = (0..11).map(|_| turn("user", "x")).collect();
        assert!(clean_history(&eleven).is_err());
        assert!(clean_history(&[turn("user", &"x".repeat(8_001))]).is_err());
        assert!(clean_history(&[turn("user", &"x".repeat(8_000))]).is_ok());
    }

    #[test]
    fn criteria_cleaning_trims_drops_blanks_and_normalises_crlf() {
        let cleaned = clean_criteria(vec![
            "  Answers in Indonesian  ".to_owned(),
            "".to_owned(),
            "Asks which branch\r\nbefore answering".to_owned(),
        ])
        .unwrap_or_default();
        assert_eq!(
            cleaned,
            vec![
                "Answers in Indonesian".to_owned(),
                "Asks which branch\nbefore answering".to_owned()
            ]
        );
        assert!(clean_criteria(vec!["x".repeat(301)]).is_err());
        let eleven: Vec<String> = (0..11).map(|i| format!("c{i}")).collect();
        assert!(clean_criteria(eleven).is_err());
    }
}
