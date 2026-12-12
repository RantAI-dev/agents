//! The routing-preview job half (`docs/design/routing-examples.md`): claim the shared
//! `routing_test_run` job, re-authorize from the job row, evaluate every saved test twice through
//! the same [`super::routing_eval::evaluate_message`] — once with today's pool, once with the
//! proposal on the target's card — repeat any one-sided change once, and finish fenced like a
//! run. A preview writes no example and never touches live cards.
//!
//! Cases run a few at a time, like a run's; within one case the two sides and the repeat stay in
//! order, so every answer is attributable to its case and side.

use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use agents_auth::sessions::ActorRef;
use agents_auth::sessions::Principal;
use agents_core::ai_policy::RouterEngine;
use agents_worker::queue::{QueuedJob, renew_job_lease};
use sqlx::types::Json as Jsonb;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use super::routing_eval::{
    ROUTING_CASE_COLUMNS, RoutingCaseRow, RoutingEvalContext, StoredRoutingResult, TestOutcome,
    evaluate_message, in_pool, load_context, routing_suite_sha256,
};
use super::routing_examples::proposal_card;
use super::routing_test_runner::{
    CASES_IN_FLIGHT, classify_case, complete_job_if_pool, current_run_status, finish_run_error,
    parse_engine, principal_for_job, shortlisted_for, unavailable_result,
};
use crate::AppState;
use crate::routes_kb_mcp::ai_policy::can_change_ai_policy;
use crate::routes_prisms_billing::eval_finish::finish_job_run;
use crate::routes_prisms_billing::shared::tenant_tx_for_actor;

const LEASE_SECS: i64 = 120;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);

/// The paired totals stored in a finished preview's `preview` JSONB.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredPreviewSummary {
    pub checked: i32,
    pub fixed: i32,
    pub broken: i32,
    pub still_wrong: i32,
    pub silent: i32,
    pub unavailable: i32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredPreviewSource {
    pub case_id: Uuid,
    pub before: StoredRoutingResult,
    pub after: StoredRoutingResult,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredPreviewChange {
    pub case_id: Uuid,
    pub kind: String,
    pub before: StoredRoutingResult,
    pub after: StoredRoutingResult,
}

/// Everything a finished preview reports, stored in the run row's `preview` column.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredPreview {
    pub summary: Option<StoredPreviewSummary>,
    pub source: Option<StoredPreviewSource>,
    pub changes: Vec<StoredPreviewChange>,
    pub answered_engine: Option<String>,
    pub answered_model: Option<String>,
}

fn answered_by(results: &[StoredRoutingResult]) -> (Option<String>, Option<String>) {
    let mut seen = results
        .iter()
        .filter(|result| !result.model.is_empty())
        .map(|result| (&result.engine, &result.model));
    let Some(first) = seen.next() else {
        return (None, None);
    };
    if seen.all(|other| other == first) {
        (Some(first.0.clone()), Some(first.1.clone()))
    } else {
        (None, None)
    }
}

/// What one asked pair says about the proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairVerdict {
    Unavailable,
    /// The router gave no answer on at least one side, so the pair proves nothing.
    Silent,
    StillRight,
    StillWrong,
    Fixed,
    Broken,
}

/// A block is an answer: a message that passed and is now refused was broken by the proposal.
fn judge_pair(before: &str, after: &str) -> PairVerdict {
    let either = |outcome: TestOutcome| before == outcome.label() || after == outcome.label();
    if either(TestOutcome::Unavailable) {
        return PairVerdict::Unavailable;
    }
    if either(TestOutcome::NoAnswer) {
        return PairVerdict::Silent;
    }
    let passed = TestOutcome::Passed.label();
    match (before == passed, after == passed) {
        (true, true) => PairVerdict::StillRight,
        (true, false) => PairVerdict::Broken,
        (false, true) => PairVerdict::Fixed,
        (false, false) => PairVerdict::StillWrong,
    }
}

/// [`judge_pair`], for two sides the same router answered. After a failover on one side the
/// difference is between routers, not cards, so the pair proves nothing.
fn verdict_of(before: &StoredRoutingResult, after: &StoredRoutingResult) -> PairVerdict {
    if !same_router(before, after) {
        return PairVerdict::Silent;
    }
    judge_pair(&before.outcome, &after.outcome)
}

fn same_router(one: &StoredRoutingResult, other: &StoredRoutingResult) -> bool {
    one.engine == other.engine && one.model == other.model
}

/// One evaluated case: its first pair, and whether a change showed up again when asked again.
struct CaseReport {
    before: StoredRoutingResult,
    after: StoredRoutingResult,
    verdict: PairVerdict,
    repeat: Option<(StoredRoutingResult, StoredRoutingResult)>,
}

impl CaseReport {
    fn change(&self) -> Option<&'static str> {
        let repeated = self.repeat.as_ref().is_some_and(|(before, after)| {
            same_router(&self.before, before) && verdict_of(before, after) == self.verdict
        });
        match self.verdict {
            PairVerdict::Fixed if repeated => Some("fixed"),
            PairVerdict::Broken if repeated => Some("broken"),
            _ => None,
        }
    }
}

struct PreparedPreview {
    cases: Vec<RoutingCaseRow>,
    context: RoutingEvalContext,
    proposal_agent_id: Uuid,
    proposal_text: String,
    source_case_id: Option<Uuid>,
    engine_override: Option<RouterEngine>,
}

/// Processes one claimed preview job (dispatched from the routing-test consumer).
pub(crate) async fn execute_preview_job(
    state: &AppState,
    job: QueuedJob,
    run_id: Uuid,
    token: CancellationToken,
) {
    let actor = ActorRef::new(job.tenant_id, job.principal_id);
    let principal = principal_for_job(&job);
    let prepared = match load_prepared_preview(state, &actor, &principal, run_id, &job).await {
        Ok(Some(prepared)) => prepared,
        Ok(None) => return,
        Err(code) => {
            finish_run_error(state, &actor, run_id, &job, code).await;
            return;
        }
    };
    let PreparedPreview {
        cases,
        context,
        proposal_agent_id,
        proposal_text,
        source_case_id,
        engine_override,
    } = prepared;

    // The second side: today's pool with the proposal appended to the target's card.
    let mut after_context = RoutingEvalContext {
        ai_policy: context.ai_policy.clone(),
        default_agent_id: context.default_agent_id,
        pool: context.pool.clone(),
        names: context.names.clone(),
        guard_endpoint: context.guard_endpoint.clone(),
    };
    if let Some(card) = after_context
        .pool
        .iter_mut()
        .find(|card| card.agent_id.as_uuid() == proposal_agent_id)
    {
        let key = proposal_text.trim().to_lowercase();
        if !card
            .examples
            .iter()
            .any(|existing| existing.trim().to_lowercase() == key)
        {
            card.examples.push(proposal_text.clone());
        }
    }

    let completed = Arc::new(AtomicI32::new(0));
    let stop = token.child_token();
    let heartbeat = {
        let state = state.clone();
        let completed = Arc::clone(&completed);
        let stop = stop.clone();
        let job = job.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let Some(pool) = &state.db else { break };
                let renewed = renew_job_lease(pool, job.id, job.attempts, LEASE_SECS)
                    .await
                    .unwrap_or(false);
                if !renewed {
                    stop.cancel();
                    break;
                }
                let Ok(mut tx) = tenant_tx_for_actor(&state, &actor).await else {
                    continue;
                };
                let status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM routing_test_runs WHERE id = $1 AND job_id = $2",
                )
                .bind(run_id)
                .bind(job.id)
                .fetch_optional(tx.conn())
                .await
                .unwrap_or(None);
                if status.as_deref() != Some("running") {
                    stop.cancel();
                    let _ = tx.commit().await;
                    break;
                }
                if let Err(error) = sqlx::query(
                    "UPDATE routing_test_runs \
                     SET completed_cases = $1, heartbeat_at = now(), updated_at = now() \
                     WHERE id = $2 AND status IN ('queued', 'running') AND job_id = $3",
                )
                .bind(completed.load(Ordering::Relaxed))
                .bind(run_id)
                .bind(job.id)
                .execute(tx.conn())
                .await
                {
                    warn!(error = ?error, "routing preview heartbeat update failed");
                }
                let _ = tx.commit().await;
            }
        })
    };

    let asker = Arc::new(PreviewAsker {
        state: state.clone(),
        principal,
        actor,
        run_id,
        job_id: job.id,
        stop: stop.clone(),
        before: context,
        after: after_context,
        engine_override,
    });
    let proposal_key = proposal_text.trim().to_lowercase();
    let mut tasks = tokio::task::JoinSet::new();
    let mut reports: Vec<(usize, CaseReport)> = Vec::new();
    let mut cancelled = false;
    let mut internal_failure = false;
    let mut case_iter = cases.iter().enumerate().peekable();
    while case_iter.peek().is_some() || !tasks.is_empty() {
        while tasks.len() < CASES_IN_FLIGHT {
            let Some((index, case)) = case_iter.next() else {
                break;
            };
            let is_source = source_case_id == Some(case.id);
            if !is_source && case.message.trim().to_lowercase() == proposal_key {
                // Counted nowhere and never asked: the message the example was made from.
                completed.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let asker = Arc::clone(&asker);
            let case = case.clone();
            tasks.spawn(async move {
                asker
                    .evaluate_case(&case, !is_source)
                    .await
                    .map(|report| (index, report))
            });
        }
        match tasks.join_next().await {
            Some(Ok(Ok(report))) => {
                reports.push(report);
                completed.fetch_add(1, Ordering::Relaxed);
            }
            Some(Ok(Err(Halt::Stopped))) => {
                cancelled = true;
                break;
            }
            Some(Ok(Err(Halt::Internal))) => {
                internal_failure = true;
                break;
            }
            Some(Err(error)) => {
                warn!(error = ?error, "routing preview case task failed");
                internal_failure = true;
                break;
            }
            // Every remaining case was skipped above.
            None => {}
        }
    }
    // Nothing more is asked, but calls already in flight finish: dropping one would lose the record
    // of what it cost.
    stop.cancel();
    while tasks.join_next().await.is_some() {}
    heartbeat.abort();

    if internal_failure {
        finish_run_error(state, &actor, run_id, &job, "internal").await;
        return;
    }
    let run_status_now = current_run_status(state, &actor, run_id, job.id).await;
    if run_status_now.as_deref() == Some("cancelled") {
        complete_job_if_pool(state, &job).await;
        return;
    }
    if cancelled || token.is_cancelled() {
        // An unreadable status may still be a live run; the finish is fenced, so trying is safe, and
        // completing the job instead would leave that run holding the workspace's one slot.
        if matches!(run_status_now.as_deref(), None | Some("running")) {
            finish_run_error(state, &actor, run_id, &job, "worker_interrupted").await;
        } else {
            complete_job_if_pool(state, &job).await;
        }
        return;
    }

    reports.sort_by_key(|(index, _)| *index);
    let reports = reports.into_iter().map(|(_, report)| report).collect();
    finish_preview(
        state,
        &actor,
        run_id,
        &job,
        PreviewOutcome {
            reports,
            asked: cases,
            proposal_agent_id,
            source_case_id,
        },
    )
    .await;
}

/// Why a case was given up.
enum Halt {
    /// The preview was cancelled, lost its lease, or the worker is shutting down.
    Stopped,
    Internal,
}

/// Everything a case needs to be judged, shared by the cases in flight.
struct PreviewAsker {
    state: AppState,
    principal: Principal,
    actor: ActorRef,
    run_id: Uuid,
    job_id: Uuid,
    stop: CancellationToken,
    before: RoutingEvalContext,
    after: RoutingEvalContext,
    engine_override: Option<RouterEngine>,
}

impl PreviewAsker {
    /// One case: both sides, asked once more when `may_repeat` and they disagree, because a single
    /// flip can be the model's own noise.
    async fn evaluate_case(
        &self,
        case: &RoutingCaseRow,
        may_repeat: bool,
    ) -> Result<CaseReport, Halt> {
        let (before, after) = self.evaluate_pair(case).await?;
        let verdict = verdict_of(&before, &after);
        let repeat = if may_repeat && matches!(verdict, PairVerdict::Fixed | PairVerdict::Broken) {
            Some(self.evaluate_pair(case).await?)
        } else {
            None
        };
        Ok(CaseReport {
            before,
            after,
            verdict,
            repeat,
        })
    }

    async fn evaluate_pair(
        &self,
        case: &RoutingCaseRow,
    ) -> Result<(StoredRoutingResult, StoredRoutingResult), Halt> {
        let expected_unavailable = case.expected_kind == "agent"
            && case
                .expected_agent_id
                .is_none_or(|agent_id| !in_pool(&self.before, agent_id));
        if expected_unavailable {
            let missing = |side| unavailable_result(case, &self.state, side, self.engine_override);
            return Ok((missing(&self.before), missing(&self.after)));
        }
        let before = self.ask(case, &self.before).await?;
        let after = self.ask(case, &self.after).await?;
        Ok((before, after))
    }

    /// One model call. The run row is read first, so nothing is asked after a cancellation has been
    /// answered, however long the next heartbeat is away.
    async fn ask(
        &self,
        case: &RoutingCaseRow,
        side: &RoutingEvalContext,
    ) -> Result<StoredRoutingResult, Halt> {
        if self.stop.is_cancelled()
            || current_run_status(&self.state, &self.actor, self.run_id, self.job_id)
                .await
                .as_deref()
                != Some("running")
        {
            return Err(Halt::Stopped);
        }
        let evaluation = evaluate_message(
            &self.state,
            &self.principal,
            side,
            &case.message,
            self.engine_override,
        )
        .await
        .map_err(|_| Halt::Internal)?;
        let shortlisted = shortlisted_for(side, case);
        Ok(classify_case(case, &evaluation, side, shortlisted))
    }
}

/// What the workers found, before the suite as it is now has been consulted.
struct PreviewOutcome {
    reports: Vec<CaseReport>,
    /// Every case the preview covered, including the ones it had no need to ask.
    asked: Vec<RoutingCaseRow>,
    proposal_agent_id: Uuid,
    source_case_id: Option<Uuid>,
}

/// The stored verdict and run status for these reports.
fn summarize(
    reports: Vec<CaseReport>,
    source_case_id: Option<Uuid>,
) -> (&'static str, StoredPreview) {
    let all_results: Vec<StoredRoutingResult> = reports
        .iter()
        .flat_map(|report| {
            [&report.before, &report.after].into_iter().chain(
                report
                    .repeat
                    .iter()
                    .flat_map(|(before, after)| [before, after]),
            )
        })
        .cloned()
        .collect();
    let (answered_engine, answered_model) = answered_by(&all_results);
    let mut summary = StoredPreviewSummary {
        checked: 0,
        fixed: 0,
        broken: 0,
        still_wrong: 0,
        silent: 0,
        unavailable: 0,
    };
    let mut changes: Vec<StoredPreviewChange> = Vec::new();
    let mut source: Option<StoredPreviewSource> = None;
    for report in reports {
        let case_id = report.before.case_id;
        if source_case_id == Some(case_id) {
            source = Some(StoredPreviewSource {
                case_id,
                before: report.before,
                after: report.after,
            });
            continue;
        }
        match report.verdict {
            PairVerdict::Unavailable => summary.unavailable += 1,
            PairVerdict::Silent => summary.silent += 1,
            PairVerdict::StillWrong => {
                summary.checked += 1;
                summary.still_wrong += 1;
            }
            PairVerdict::StillRight | PairVerdict::Fixed | PairVerdict::Broken => {
                summary.checked += 1;
            }
        }
        if let Some(kind) = report.change() {
            if report.verdict == PairVerdict::Fixed {
                summary.fixed += 1;
            } else {
                summary.broken += 1;
            }
            changes.push(StoredPreviewChange {
                case_id,
                kind: kind.to_owned(),
                before: report.before,
                after: report.after,
            });
        }
    }
    let nothing_checked = summary.checked == 0 && summary.silent + summary.unavailable > 0;
    let status = if nothing_checked {
        // Nothing could be checked: error with no code (the preview itself did not fail).
        "error"
    } else if summary.broken > 0 {
        "failed"
    } else {
        "passed"
    };
    let stored = StoredPreview {
        summary: Some(summary),
        source,
        changes,
        answered_engine,
        answered_model,
    };
    (status, stored)
}

async fn finish_preview(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job: &QueuedJob,
    outcome: PreviewOutcome,
) {
    let PreviewOutcome {
        mut reports,
        mut asked,
        proposal_agent_id,
        source_case_id,
    } = outcome;
    let job_id = job.id;
    let tenant_id = job.tenant_id.as_uuid();
    let finished = finish_job_run(state, actor, job, |conn| {
        Box::pin(async move {
            // The verdict covers what is still there unchanged. The rows are locked before any run
            // row is written: a deletion takes the same order (its `SET NULL` reaches previews), and
            // nothing can change between this check and the commit.
            let target_live = sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM agents WHERE tenant_id = $1 AND id = $2 \
                   AND deleted_at IS NULL AND status = 'published' FOR SHARE",
            )
            .bind(tenant_id)
            .bind(proposal_agent_id)
            .fetch_optional(&mut *conn)
            .await?
            .is_some();
            let current: Vec<RoutingCaseRow> = sqlx::query_as(&format!(
                "SELECT {ROUTING_CASE_COLUMNS} FROM routing_test_cases \
                 WHERE tenant_id = $1 ORDER BY id FOR SHARE"
            ))
            .bind(tenant_id)
            .fetch_all(&mut *conn)
            .await?;
            asked.retain(|case| current.contains(case));
            reports.retain(|report| asked.iter().any(|case| case.id == report.before.case_id));
            let (status, error_code, stored) = if target_live {
                let (status, stored) = summarize(reports, source_case_id);
                (status, None, Some(Jsonb(stored)))
            } else {
                ("error", Some("unavailable"), None)
            };
            let total = i32::try_from(asked.len()).unwrap_or(0);
            let updated = sqlx::query(
                "UPDATE routing_test_runs \
                 SET status = $1, total_cases = $2, completed_cases = $2, error_code = $6, \
                     preview = $3, finished_at = now(), heartbeat_at = now(), updated_at = now() \
                 WHERE id = $4 AND status = 'running' AND job_id = $5",
            )
            .bind(status)
            .bind(total)
            .bind(stored)
            .bind(run_id)
            .bind(job_id)
            .bind(error_code)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected())?;
            if updated > 0 {
                // Previews keep only their newest 5 finished rows, apart from runs.
                sqlx::query(
                    "DELETE FROM routing_test_runs \
                     WHERE tenant_id = $1 AND proposal_agent_id IS NOT NULL \
                       AND status IN ('passed', 'failed', 'error', 'cancelled') \
                       AND id NOT IN ( \
                         SELECT id FROM routing_test_runs \
                         WHERE tenant_id = $1 AND proposal_agent_id IS NOT NULL \
                           AND status IN ('passed', 'failed', 'error', 'cancelled') \
                         ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC \
                         LIMIT 5)",
                )
                .bind(tenant_id)
                .execute(&mut *conn)
                .await?;
            }
            Ok(updated)
        })
    })
    .await;
    if !finished {
        warn!(%run_id, "routing preview finish fenced out (lease, attempts or run state)");
    }
}

async fn load_prepared_preview(
    state: &AppState,
    actor: &ActorRef,
    principal: &Principal,
    run_id: Uuid,
    job: &QueuedJob,
) -> Result<Option<PreparedPreview>, &'static str> {
    let mut tx = tenant_tx_for_actor(state, actor)
        .await
        .map_err(|_| "internal")?;
    type RunHead = (
        Option<String>,
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        Option<Uuid>,
    );
    let run_row: Option<RunHead> = sqlx::query_as(
        "SELECT engine, status, job_id, proposal_agent_id, proposal_text, source_case_id \
         FROM routing_test_runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let Some((
        engine_text,
        run_status,
        run_job_id,
        proposal_agent_id,
        proposal_text,
        source_case_id,
    )) = run_row
    else {
        let _ = tx.commit().await;
        complete_job_if_pool(state, job).await;
        return Ok(None);
    };
    let (Some(proposal_agent_id), Some(proposal_text)) = (proposal_agent_id, proposal_text) else {
        let _ = tx.commit().await;
        complete_job_if_pool(state, job).await;
        return Ok(None);
    };
    if !matches!(run_status.as_str(), "queued" | "running") || run_job_id != Some(job.id) {
        let _ = tx.commit().await;
        complete_job_if_pool(state, job).await;
        return Ok(None);
    }
    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
         WHERE user_id = $1 AND status = 'active')",
    )
    .bind(actor.user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .unwrap_or(false);
    if !member
        || !can_change_ai_policy(&mut tx, actor.user_id)
            .await
            .map_err(|_| "internal")?
    {
        let _ = tx.commit().await;
        return Err("access_changed");
    }
    let cases: Vec<RoutingCaseRow> = sqlx::query_as(&format!(
        "SELECT {ROUTING_CASE_COLUMNS} FROM routing_test_cases ORDER BY created_at ASC, id ASC"
    ))
    .fetch_all(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let context = load_context(&mut tx, principal)
        .await
        .map_err(|_| "internal")?;
    // The same rule as at the start: the agent may have become the default while this was queued.
    if proposal_card(&context, proposal_agent_id).is_err() {
        drop(tx);
        return Err("unavailable");
    }
    let engine_override = parse_engine(engine_text.as_deref());
    if engine_override == Some(RouterEngine::DecisionModel) && state.decision_model.is_none() {
        drop(tx);
        return Err("unavailable");
    }
    let hash = routing_suite_sha256(&cases);
    let total = i32::try_from(cases.len()).unwrap_or(0);
    let claimed = sqlx::query(
        "UPDATE routing_test_runs \
         SET status = 'running', policy_version = $1, suite_sha256 = $2, total_cases = $3, \
             started_at = COALESCE(started_at, now()), heartbeat_at = now(), updated_at = now() \
         WHERE id = $4 AND status IN ('queued', 'running') AND job_id = $5",
    )
    .bind(context.ai_policy.version)
    .bind(&hash)
    .bind(total)
    .bind(run_id)
    .bind(job.id)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    if claimed.rows_affected() == 0 {
        let _ = tx.commit().await;
        complete_job_if_pool(state, job).await;
        return Ok(None);
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(Some(PreparedPreview {
        cases,
        context,
        proposal_agent_id,
        proposal_text,
        source_case_id,
        engine_override,
    }))
}

#[cfg(test)]
mod tests {
    use super::{CaseReport, PairVerdict, StoredRoutingResult, judge_pair, verdict_of};

    fn result(engine: &str, outcome: &str) -> StoredRoutingResult {
        StoredRoutingResult {
            case_id: uuid::Uuid::nil(),
            outcome: outcome.to_owned(),
            picked_agent_id: None,
            confidence: None,
            runner_up_agent_id: None,
            runner_up_confidence: None,
            shortlisted: None,
            engine: engine.to_owned(),
            model: engine.to_owned(),
            latency_ms: None,
        }
    }

    #[test]
    fn a_difference_between_two_routers_is_not_a_change() {
        let wrong = result("decision_model", "wrong_agent");
        let right = result("decision_model", "passed");
        let failed_over = result("llm", "passed");
        assert_eq!(verdict_of(&wrong, &right), PairVerdict::Fixed);
        assert_eq!(verdict_of(&wrong, &failed_over), PairVerdict::Silent);

        let report = |repeat| CaseReport {
            before: wrong.clone(),
            after: right.clone(),
            verdict: PairVerdict::Fixed,
            repeat: Some(repeat),
        };
        assert_eq!(
            report((wrong.clone(), right.clone())).change(),
            Some("fixed")
        );
        let other_router = (result("llm", "wrong_agent"), failed_over);
        assert_eq!(report(other_router).change(), None);
    }

    #[test]
    fn a_new_block_is_damage_and_only_silence_is_silent() {
        for (before, after, expected) in [
            ("passed", "passed", PairVerdict::StillRight),
            ("passed", "wrong_agent", PairVerdict::Broken),
            ("passed", "blocked", PairVerdict::Broken),
            ("passed", "no_answer", PairVerdict::Silent),
            ("wrong_agent", "passed", PairVerdict::Fixed),
            ("blocked", "passed", PairVerdict::Fixed),
            ("no_answer", "passed", PairVerdict::Silent),
            ("wrong_agent", "blocked", PairVerdict::StillWrong),
            ("blocked", "blocked", PairVerdict::StillWrong),
            ("unavailable", "unavailable", PairVerdict::Unavailable),
        ] {
            assert_eq!(judge_pair(before, after), expected, "{before} -> {after}");
        }
    }
}
