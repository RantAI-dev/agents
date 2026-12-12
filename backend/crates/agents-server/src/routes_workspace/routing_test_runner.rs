//! The routing-test job consumer half (`docs/design/routing-tests.md`): claim one
//! `routing_test_run` job, re-authorize from the job row, read the pool cards once, evaluate
//! every case with the shared chat evaluation (four in flight), heartbeat while running, and
//! finish through the same fenced protocol as agent evals ([`super::super::routes_prisms_billing::eval_finish`]).
//! The eval consumer claims both kinds and dispatches here by `job.kind`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

use agents_auth::AuthTransport;
use agents_auth::sessions::{ActorRef, Principal};
use agents_core::ai_policy::RouterEngine;
use agents_db::TenantTx;
use agents_kernel::SessionId;
use agents_worker::queue::{QueuedJob, complete_job, dequeue_next_fair, renew_job_lease};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use super::decision_engine::effective_engine;
use super::routing_eval::{
    ROUTING_CASE_COLUMNS, RoutingCaseRow, RoutingEvalContext, StoredRoutingResult, TestOutcome,
    classify, evaluate_message, in_pool, load_context, pass_rate, routing_suite_sha256,
};
use crate::AppState;
use crate::routes_kb_mcp::ai_policy::can_change_ai_policy;
use crate::routes_prisms_billing::eval_finish::finish_job_run;
use crate::routes_prisms_billing::shared::tenant_tx_for_actor;

pub const ROUTING_JOB_KIND: &str = "routing_test_run";
const LEASE_SECS: i64 = 120;
pub(super) const CASES_IN_FLIGHT: usize = 4;
// A run takes seconds, not minutes, and the heartbeat is also what moves the progress bar.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);

/// Whether the run row is a preview; a missing row is not one. A failed read is an error, never
/// "no": a preview taken for a run would be judged and stored as one.
async fn is_preview_run(state: &AppState, actor: &ActorRef, run_id: Uuid) -> Result<bool, ()> {
    let mut tx = tenant_tx_for_actor(state, actor).await.map_err(|_| ())?;
    let flag: Option<bool> = sqlx::query_scalar(
        "SELECT proposal_agent_id IS NOT NULL FROM routing_test_runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ())?;
    let _ = tx.commit().await;
    Ok(flag.unwrap_or(false))
}

pub(super) fn principal_for_job(job: &QueuedJob) -> Principal {
    Principal {
        tenant_id: job.tenant_id,
        user_id: job.principal_id,
        session_id: SessionId::from_uuid(Uuid::nil()),
        transport: AuthTransport::Background,
    }
}

/// Keeps only the newest 20 finished runs and newest 5 finished previews per tenant
/// (`routing-tests.md` and `routing-examples.md` data rules; the two retentions are separate).
pub(crate) async fn prune_finished_runs(tx: &mut TenantTx<'_>) -> Result<u64, sqlx::Error> {
    let deleted = sqlx::query(
        "DELETE FROM routing_test_runs \
         WHERE tenant_id = $1 AND proposal_agent_id IS NULL \
           AND status IN ('passed', 'failed', 'error', 'cancelled') \
           AND id NOT IN ( \
             SELECT id FROM routing_test_runs \
             WHERE tenant_id = $1 AND proposal_agent_id IS NULL \
               AND status IN ('passed', 'failed', 'error', 'cancelled') \
             ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC \
             LIMIT 20)",
    )
    .bind(tx.tenant_id().as_uuid())
    .execute(tx.conn())
    .await?;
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
    .bind(tx.tenant_id().as_uuid())
    .execute(tx.conn())
    .await?;
    Ok(deleted.rows_affected())
}

/// Marks stale active routing runs `error`/`worker_interrupted`, then prunes old finished runs.
pub(crate) async fn reconcile_stale_routing_runs(
    tx: &mut TenantTx<'_>,
) -> Result<u64, sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE routing_test_runs \
         SET status = 'error', error_code = 'worker_interrupted', finished_at = now(), updated_at = now() \
         WHERE status IN ('queued', 'running') \
           AND ((status = 'running' \
                 AND COALESCE(heartbeat_at, created_at) < now() - INTERVAL '90 seconds') \
                OR (status = 'queued' \
                    AND created_at < now() - INTERVAL '30 minutes'))",
    )
    .execute(tx.conn())
    .await?;
    prune_finished_runs(tx).await?;
    Ok(updated.rows_affected())
}

/// Processes one claimed routing-test job. The deterministic test hook, like the eval runner:
/// integration suites call this instead of running the consumer loop.
pub async fn run_next_routing_job_in_tenant(
    state: &AppState,
    tenant_id: Option<agents_kernel::TenantId>,
) -> Result<bool, agents_worker::WorkerError> {
    let Some(pool) = &state.db else {
        warn!("routing-test consumer has no database pool");
        return Ok(false);
    };
    let Some(job) = dequeue_next_fair(pool, LEASE_SECS, &[ROUTING_JOB_KIND], tenant_id).await?
    else {
        return Ok(false);
    };
    execute_routing_job(state, job, CancellationToken::new()).await;
    Ok(true)
}

pub(super) async fn complete_job_if_pool(state: &AppState, job: &QueuedJob) {
    let Some(pool) = &state.db else {
        return;
    };
    if let Err(error) = complete_job(pool, job.id, job.attempts).await {
        warn!(error = ?error, job_id = %job.id, "routing-test job completion failed");
    }
}

pub(super) async fn finish_run_error(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job: &QueuedJob,
    code: &str,
) {
    let code = code.to_owned();
    let job_id = job.id;
    let finished = finish_job_run(state, actor, job, |conn| {
        Box::pin(async move {
            sqlx::query(
                "UPDATE routing_test_runs \
                 SET status = 'error', error_code = $1, finished_at = now(), heartbeat_at = now(), updated_at = now() \
                 WHERE id = $2 AND status IN ('queued', 'running') AND job_id = $3",
            )
            .bind(code)
            .bind(run_id)
            .bind(job_id)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected())
        })
    })
    .await;
    if !finished {
        warn!(%run_id, "routing run error finish fenced out (lease, attempts or run state)");
    }
}

struct PreparedRun {
    cases: Vec<RoutingCaseRow>,
    context: RoutingEvalContext,
    engine_override: Option<RouterEngine>,
}

pub(crate) async fn execute_routing_job(
    state: &AppState,
    job: QueuedJob,
    token: CancellationToken,
) {
    let actor = ActorRef::new(job.tenant_id, job.principal_id);
    let principal = principal_for_job(&job);
    let Some(run_id) = job
        .payload
        .get("runId")
        .and_then(Value::as_str)
        .and_then(|text| Uuid::parse_str(text).ok())
    else {
        warn!(job_id = %job.id, "routing-test job payload names no run; completing");
        complete_job_if_pool(state, &job).await;
        return;
    };

    // A preview shares this job kind: dispatch by the run row's proposal, never by payload.
    match is_preview_run(state, &actor, run_id).await {
        Ok(false) => {}
        Ok(true) => {
            super::routing_preview_runner::execute_preview_job(state, job, run_id, token).await;
            return;
        }
        Err(()) => {
            finish_run_error(state, &actor, run_id, &job, "internal").await;
            return;
        }
    }

    // 1. Identity from the job row: the run must be this job's, the actor still a member with
    //    the AI-policy permission, read in the job tenant's transaction.
    let prepared = match load_prepared(state, &actor, &principal, run_id, &job).await {
        Ok(Some(prepared)) => prepared,
        Ok(None) => return,
        Err(code) => {
            finish_run_error(state, &actor, run_id, &job, code).await;
            return;
        }
    };
    let PreparedRun {
        cases,
        context,
        engine_override,
    } = prepared;
    let context = Arc::new(context);

    // 2. Heartbeat while cases evaluate outside any transaction.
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
                    warn!(error = ?error, "routing heartbeat update failed");
                }
                let _ = tx.commit().await;
            }
        })
    };

    // 3. Evaluate cases, four in flight. An expected agent outside the runner's pool is
    //    `unavailable` before any model call.
    let mut results: Vec<StoredRoutingResult> = Vec::with_capacity(cases.len());
    let mut tasks: JoinSet<Result<StoredRoutingResult, ()>> = JoinSet::new();
    let mut cancelled = false;
    let mut internal_failure = false;
    let mut case_iter = cases.iter().enumerate().peekable();
    while case_iter.peek().is_some() || !tasks.is_empty() {
        while tasks.len() < CASES_IN_FLIGHT {
            let Some((_, case)) = case_iter.next() else {
                break;
            };
            if token.is_cancelled() || stop.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            let expected_unavailable = case.expected_kind == "agent"
                && case
                    .expected_agent_id
                    .is_none_or(|agent_id| !in_pool(&context, agent_id));
            if expected_unavailable {
                results.push(unavailable_result(case, state, &context, engine_override));
                completed.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let state = state.clone();
            let context = Arc::clone(&context);
            let case = case.clone();
            let override_engine = engine_override;
            tasks.spawn(async move {
                let shortlisted = shortlisted_for(&context, &case);
                match evaluate_message(&state, &principal, &context, &case.message, override_engine)
                    .await
                {
                    Ok(evaluation) => Ok(classify_case(&case, &evaluation, &context, shortlisted)),
                    Err(_) => Err(()),
                }
            });
            if token.is_cancelled() || stop.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
        }
        match tasks.join_next().await {
            Some(Ok(Ok(result))) => {
                results.push(result);
                completed.fetch_add(1, Ordering::Relaxed);
            }
            Some(Ok(Err(()))) => {
                internal_failure = true;
                break;
            }
            Some(Err(error)) => {
                warn!(error = ?error, "routing case task failed");
                internal_failure = true;
                break;
            }
            None => break,
        }
    }
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(Ok(result)) => results.push(result),
            Ok(Err(())) => internal_failure = true,
            Err(error) => warn!(error = ?error, "routing case task failed"),
        }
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
    finish_run_success(state, &actor, run_id, &job, results).await;
}

pub(super) fn unavailable_result(
    case: &RoutingCaseRow,
    state: &AppState,
    context: &RoutingEvalContext,
    engine_override: Option<RouterEngine>,
) -> StoredRoutingResult {
    let engine = engine_override
        .unwrap_or_else(|| effective_engine(state, &context.ai_policy.policy.routing))
        .label()
        .to_owned();
    StoredRoutingResult {
        case_id: case.id,
        outcome: TestOutcome::Unavailable.label().to_owned(),
        picked_agent_id: None,
        confidence: None,
        runner_up_agent_id: None,
        runner_up_confidence: None,
        engine,
        model: String::new(),
        latency_ms: None,
        shortlisted: Some(false),
    }
}

pub(super) fn shortlisted_for(context: &RoutingEvalContext, case: &RoutingCaseRow) -> Option<bool> {
    let expected = if case.expected_kind == "default" {
        Some(context.default_agent_id)
    } else {
        case.expected_agent_id
    };
    expected.map(|agent_id| {
        crate::routes_workspace::decision_pool::prefilter_cards(&case.message, context.pool.clone())
            .iter()
            .any(|card| card.agent_id.as_uuid() == agent_id)
    })
}

pub(super) fn classify_case(
    case: &RoutingCaseRow,
    evaluation: &super::decision::TurnEvaluation,
    context: &RoutingEvalContext,
    shortlisted: Option<bool>,
) -> StoredRoutingResult {
    let outcome = classify(
        evaluation,
        &case.expected_kind,
        case.expected_agent_id,
        context.default_agent_id,
    );
    let picked = if matches!(outcome, TestOutcome::Passed | TestOutcome::WrongAgent) {
        evaluation.routed.agent_id
    } else {
        None
    };
    let confidence = if picked.is_some() {
        evaluation.routed.confidence
    } else {
        None
    };
    let (runner_up, runner_up_confidence) = if evaluation.has_route_answer {
        match evaluation.runner_up {
            Some((agent_id, confidence)) => (Some(agent_id), Some(confidence)),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    StoredRoutingResult {
        case_id: case.id,
        outcome: outcome.label().to_owned(),
        picked_agent_id: picked,
        confidence,
        runner_up_agent_id: runner_up,
        runner_up_confidence,
        engine: evaluation.routed.engine.to_owned(),
        model: evaluation.routed.decision_model.clone(),
        latency_ms: evaluation.routed.latency_ms,
        shortlisted,
    }
}

async fn finish_run_success(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job: &QueuedJob,
    results: Vec<StoredRoutingResult>,
) {
    let job_id = job.id;
    let tenant_id = job.tenant_id.as_uuid();
    let finished = finish_job_run(state, actor, job, |conn| {
        let results = results.clone();
        Box::pin(async move {
            // A case deleted during the run is skipped by this final write.
            let surviving: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM routing_test_cases WHERE tenant_id = $1")
                    .bind(tenant_id)
                    .fetch_all(&mut *conn)
                    .await?;
            let kept: Vec<StoredRoutingResult> = results
                .into_iter()
                .filter(|result| surviving.contains(&result.case_id))
                .collect();
            let total = i32::try_from(kept.len()).unwrap_or(0);
            let passed = i32::try_from(
                kept.iter()
                    .filter(|result| result.outcome == TestOutcome::Passed.label())
                    .count(),
            )
            .unwrap_or(0);
            let unavailable = i32::try_from(
                kept.iter()
                    .filter(|result| result.outcome == TestOutcome::Unavailable.label())
                    .count(),
            )
            .unwrap_or(0);
            let rate = pass_rate(passed, unavailable, total);
            let status = match rate {
                Some(1.0) => "passed",
                Some(_) => "failed",
                None => "error",
            };
            let updated = sqlx::query(
                "UPDATE routing_test_runs \
                 SET status = $1, total_cases = $2, completed_cases = $2, passed_cases = $3, \
                     unavailable_cases = $4, pass_rate = $5, results = $6, \
                     finished_at = now(), heartbeat_at = now(), updated_at = now() \
                 WHERE id = $7 AND status = 'running' AND job_id = $8",
            )
            .bind(status)
            .bind(total)
            .bind(passed)
            .bind(unavailable)
            .bind(rate)
            .bind(Jsonb(kept))
            .bind(run_id)
            .bind(job_id)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected())?;
            if updated > 0 {
                // Only the newest 20 finished runs are kept.
                sqlx::query(
                    "DELETE FROM routing_test_runs \
                     WHERE tenant_id = $1 AND proposal_agent_id IS NULL \
                       AND status IN ('passed', 'failed', 'error', 'cancelled') \
                       AND id NOT IN ( \
                         SELECT id FROM routing_test_runs \
                         WHERE tenant_id = $1 AND proposal_agent_id IS NULL \
                           AND status IN ('passed', 'failed', 'error', 'cancelled') \
                         ORDER BY COALESCE(finished_at, created_at) DESC, created_at DESC, id DESC \
                         LIMIT 20)",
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
        warn!(%run_id, "routing run finish fenced out (lease, attempts or run state)");
    }
}

pub(super) async fn current_run_status(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job_id: Uuid,
) -> Option<String> {
    let mut tx = tenant_tx_for_actor(state, actor).await.ok()?;
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM routing_test_runs WHERE id = $1 AND job_id = $2")
            .bind(run_id)
            .bind(job_id)
            .fetch_optional(tx.conn())
            .await
            .ok()?;
    let _ = tx.commit().await;
    status
}

async fn load_prepared(
    state: &AppState,
    actor: &ActorRef,
    principal: &Principal,
    run_id: Uuid,
    job: &QueuedJob,
) -> Result<Option<PreparedRun>, &'static str> {
    let mut tx = tenant_tx_for_actor(state, actor)
        .await
        .map_err(|_| "internal")?;
    let run_row: Option<(Option<String>, String, Option<Uuid>)> =
        sqlx::query_as("SELECT engine, status, job_id FROM routing_test_runs WHERE id = $1")
            .bind(run_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| "internal")?;
    let Some((engine_text, run_status, run_job_id)) = run_row else {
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
    if cases.is_empty() {
        drop(tx);
        return Err("no_cases");
    }
    let context = load_context(&mut tx, principal)
        .await
        .map_err(|_| "internal")?;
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
    Ok(Some(PreparedRun {
        cases,
        context,
        engine_override,
    }))
}

pub(super) fn parse_engine(text: Option<&str>) -> Option<RouterEngine> {
    match text {
        Some("decision_model") => Some(RouterEngine::DecisionModel),
        Some("llm") => Some(RouterEngine::Llm),
        _ => None,
    }
}
