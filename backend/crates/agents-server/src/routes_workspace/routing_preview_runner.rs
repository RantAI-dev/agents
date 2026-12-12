//! The routing-preview job half (`docs/design/routing-examples.md`): claim the shared
//! `routing_test_run` job, re-authorize from the job row, evaluate every saved test twice through
//! the same [`super::routing_eval::evaluate_message`] — once with today's pool, once with the
//! proposal on the target's card — repeat any one-sided change once, and finish fenced like a
//! run. A preview writes no example and never touches live cards.
//!
//! Evaluation is sequential: a pair (and its repeat) must be attributable to its case, and the
//! repeat rule reads cleaner when the two sides of one case stay adjacent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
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
use super::routing_test_runner::{
    classify_case, complete_job_if_pool, current_run_status, finish_run_error, parse_engine,
    principal_for_job, shortlisted_for, unavailable_result,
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

fn answered(outcome: &str) -> bool {
    matches!(outcome, "passed" | "wrong_agent")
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
    let before_context = Arc::new(context);
    let after_context = Arc::new(after_context);

    let completed = Arc::new(AtomicI32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let heartbeat = {
        let state = state.clone();
        let completed = Arc::clone(&completed);
        let stop = Arc::clone(&stop);
        let token = token.clone();
        let job = job.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let Some(pool) = &state.db else { break };
                let renewed = renew_job_lease(pool, job.id, job.attempts, LEASE_SECS)
                    .await
                    .unwrap_or(false);
                if !renewed {
                    stop.store(true, Ordering::Relaxed);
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
                    stop.store(true, Ordering::Relaxed);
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
    let mut all_results: Vec<StoredRoutingResult> = Vec::new();
    let mut evaluated_for_totals: i32 = 0;
    let mut cancelled = false;
    let mut internal_failure = false;

    for case in &cases {
        if token.is_cancelled() || stop.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let is_source = source_case_id == Some(case.id);
        let equals_proposal =
            case.message.trim().to_lowercase() == proposal_text.trim().to_lowercase();
        if equals_proposal && !is_source {
            // Counted nowhere and never asked: the message the example was made from.
            completed.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let pair = match evaluate_pair(
            state,
            &principal,
            &before_context,
            &after_context,
            case,
            engine_override,
        )
        .await
        {
            Ok(pair) => pair,
            Err(()) => {
                internal_failure = true;
                break;
            }
        };
        let (before, after) = pair;
        all_results.push(before.clone());
        all_results.push(after.clone());
        if is_source {
            source = Some(StoredPreviewSource {
                case_id: case.id,
                before,
                after,
            });
            completed.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        evaluated_for_totals += 1;
        if before.outcome == TestOutcome::Unavailable.label() {
            summary.unavailable += 1;
            completed.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if !answered(&before.outcome) || !answered(&after.outcome) {
            // Silence (or a block) on either side is never a fix or a break.
            summary.silent += 1;
            completed.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        summary.checked += 1;
        let before_passed = before.outcome == TestOutcome::Passed.label();
        let after_passed = after.outcome == TestOutcome::Passed.label();
        let candidate = match (before_passed, after_passed) {
            (false, true) => Some("fixed"),
            (true, false) => Some("broken"),
            (false, false) => {
                summary.still_wrong += 1;
                None
            }
            (true, true) => None,
        };
        if let Some(kind) = candidate {
            // A change must repeat: both sides are asked once more and must agree.
            let repeated = match evaluate_pair(
                state,
                &principal,
                &before_context,
                &after_context,
                case,
                engine_override,
            )
            .await
            {
                Ok(pair) => pair,
                Err(()) => {
                    internal_failure = true;
                    break;
                }
            };
            all_results.push(repeated.0.clone());
            all_results.push(repeated.1.clone());
            let repeat_agrees = answered(&repeated.0.outcome)
                && answered(&repeated.1.outcome)
                && ((kind == "fixed"
                    && repeated.0.outcome != TestOutcome::Passed.label()
                    && repeated.1.outcome == TestOutcome::Passed.label())
                    || (kind == "broken"
                        && repeated.0.outcome == TestOutcome::Passed.label()
                        && repeated.1.outcome != TestOutcome::Passed.label()));
            if repeat_agrees {
                if kind == "fixed" {
                    summary.fixed += 1;
                } else {
                    summary.broken += 1;
                }
                changes.push(StoredPreviewChange {
                    case_id: case.id,
                    kind: kind.to_owned(),
                    before,
                    after,
                });
            }
        }
        completed.fetch_add(1, Ordering::Relaxed);
    }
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
        if run_status_now.as_deref() == Some("running") {
            finish_run_error(state, &actor, run_id, &job, "worker_interrupted").await;
        } else {
            complete_job_if_pool(state, &job).await;
        }
        return;
    }

    let (answered_engine, answered_model) = answered_by(&all_results);
    let nothing_checked = summary.checked == 0 && evaluated_for_totals > 0;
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
    finish_preview_success(state, &actor, run_id, &job, status, stored).await;
}

/// Both sides of one case. `Err(())` is an internal failure, as in the run consumer.
async fn evaluate_pair(
    state: &AppState,
    principal: &Principal,
    before: &RoutingEvalContext,
    after: &RoutingEvalContext,
    case: &RoutingCaseRow,
    engine_override: Option<RouterEngine>,
) -> Result<(StoredRoutingResult, StoredRoutingResult), ()> {
    let expected_unavailable = case.expected_kind == "agent"
        && case
            .expected_agent_id
            .is_none_or(|agent_id| !in_pool(before, agent_id));
    if expected_unavailable {
        return Ok((
            unavailable_result(case, state, before, engine_override),
            unavailable_result(case, state, after, engine_override),
        ));
    }
    let shortlisted = shortlisted_for(before, case);
    let before_eval = evaluate_message(state, principal, before, &case.message, engine_override)
        .await
        .map_err(|_| ())?;
    let before_result = classify_case(case, &before_eval, before, shortlisted);
    let after_eval = evaluate_message(state, principal, after, &case.message, engine_override)
        .await
        .map_err(|_| ())?;
    let after_result = classify_case(case, &after_eval, after, shortlisted);
    Ok((before_result, after_result))
}

async fn finish_preview_success(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job: &QueuedJob,
    status: &'static str,
    mut stored: StoredPreview,
) {
    let job_id = job.id;
    let tenant_id = job.tenant_id.as_uuid();
    let finished = finish_job_run(state, actor, job, |conn| {
        Box::pin(async move {
            // A case deleted during the preview drops out of its reported changes and source.
            let surviving: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM routing_test_cases WHERE tenant_id = $1")
                    .bind(tenant_id)
                    .fetch_all(&mut *conn)
                    .await?;
            stored
                .changes
                .retain(|change| surviving.contains(&change.case_id));
            if stored
                .source
                .as_ref()
                .is_some_and(|source| !surviving.contains(&source.case_id))
            {
                stored.source = None;
            }
            let total = i32::try_from(surviving.len()).unwrap_or(0);
            let updated = sqlx::query(
                "UPDATE routing_test_runs \
                 SET status = $1, total_cases = $2, completed_cases = $2, error_code = NULL, \
                     preview = $3, finished_at = now(), heartbeat_at = now(), updated_at = now() \
                 WHERE id = $4 AND status = 'running' AND job_id = $5",
            )
            .bind(status)
            .bind(total)
            .bind(Jsonb(stored))
            .bind(run_id)
            .bind(job_id)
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
    if !in_pool(&context, proposal_agent_id) {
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
