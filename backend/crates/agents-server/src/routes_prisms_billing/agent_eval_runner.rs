//! The eval consumer and job execution: claim one `agent_eval_run` job at a time (or run the
//! capped consumer loop), re-authorize from the job row's identity, execute trials outside any
//! transaction, heartbeat progress/lease/cancellation, and finish with fenced writes so a
//! holder that lost its lease can never overwrite a newer attempt.
//!
//! The job row is the only identity source: the payload names a run, but the tenant transaction
//! is the job's tenant, membership is re-checked (sessions do not exist here), and a payload
//! naming another tenant's run simply finds nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

use agents_auth::sessions::ActorRef;
use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_guard::CompiledPolicy;
use agents_kb::KbScope;
use agents_worker::queue::{QueuedJob, complete_job, dequeue_next_fair, renew_job_lease};

use super::eval_finish::finish_job_run;
use chrono::Utc;
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use super::agent_eval_grading::{
    CaseResult, case_result, is_flaky, pass_rate, run_status, suite_sha256,
};
use super::agent_eval_judge::judge_model;
use super::agent_eval_trial::run_trial;
use super::agent_evals::{CASE_COLUMNS, EvalCaseRow};
use super::agent_evals_dto::{EvalCaseOutcomeDto, EvalTrialOutcomeDto};
use super::agent_row::{AGENT_COLUMNS, AgentRow};
use super::default_agents::DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
use super::shared::{authorize, resource_request, tenant_tx_for_actor};
use crate::AppState;
use crate::routes_kb_mcp::mcp_skills::render_mcp_skills_block;
use crate::routes_kb_mcp::retrieval::{AuthorizedKbScope, resolve_authorized_kb_scope};
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::routes_workspace::chat_context::{
    AgentConfig, PromptInputs, build_system_prompt_with_revs,
};
use crate::routes_workspace::chat_grounding::load_user_context;
use crate::routes_workspace::chat_guard::compiled_policy;
use crate::routes_workspace::kb_tools::kb_tool_definitions;
use crate::routes_workspace::mcp_dispatch::{
    AuthorizedBoundPipeline, AuthorizedMcpTool, load_authorized_bound_pipelines, load_mcp_runtime,
};
use crate::routes_workspace::routing_test_runner::{
    ROUTING_JOB_KIND, execute_routing_job, reconcile_stale_routing_runs,
};

pub const EVAL_JOB_KIND: &str = "agent_eval_run";
const LEASE_SECS: i64 = 120;
const TRIALS_IN_FLIGHT: usize = 4;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const IDLE_POLL: Duration = Duration::from_millis(500);
const RECONCILE_EVERY: Duration = Duration::from_secs(30);

/// Marks stale active runs `error`/`worker_interrupted`: running runs whose heartbeat (or, for
/// pre-v2 rows, creation) is older than 90 s, and queued runs older than 30 minutes. Scoped to
/// one agent when the caller is serving that agent's evals.
pub(crate) async fn reconcile_stale_runs(
    tx: &mut TenantTx<'_>,
    agent_id: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE agent_eval_runs \
         SET status = 'error', error_code = 'worker_interrupted', finished_at = now() \
         WHERE status IN ('queued', 'running') \
           AND ($1::uuid IS NULL OR agent_id = $1) \
           AND ((status = 'running' \
                 AND COALESCE(heartbeat_at, created_at) < now() - INTERVAL '90 seconds') \
                OR (status = 'queued' \
                    AND created_at < now() - INTERVAL '30 minutes'))",
    )
    .bind(agent_id)
    .execute(tx.conn())
    .await?;
    Ok(updated.rows_affected())
}

async fn reconcile_all_tenants(state: &AppState) {
    let Some(pool) = &state.db else {
        return;
    };
    let tenant_ids: Vec<Uuid> = match sqlx::query_scalar("SELECT id FROM tenants")
        .fetch_all(pool.raw_pool())
        .await
    {
        Ok(ids) => ids,
        Err(error) => {
            warn!(error = ?error, "eval reconcile tenant scan failed");
            return;
        }
    };
    for tenant_id in tenant_ids {
        let Ok(mut tx) = pool
            .begin_tenant(agents_kernel::TenantId::from_uuid(tenant_id), None)
            .await
        else {
            continue;
        };
        if let Err(error) = reconcile_stale_runs(&mut tx, None).await {
            warn!(error = ?error, "eval stale-run reconcile failed");
            continue;
        }
        if let Err(error) = reconcile_stale_routing_runs(&mut tx).await {
            warn!(error = ?error, "routing stale-run reconcile failed");
            continue;
        }
        if let Err(error) = tx.commit().await {
            warn!(error = ?error, "eval stale-run reconcile commit failed");
        }
    }
}

/// Processes one claimed eval job deterministically. This is the test hook: integration tests
/// build the router without `main.rs`, so they call this instead of running the consumer loop.
pub async fn run_next_eval_job(state: &AppState) -> Result<bool, agents_worker::WorkerError> {
    run_next_eval_job_in_tenant(state, None).await
}

/// [`run_next_eval_job`] restricted to one tenant's jobs. Integration suites run in parallel
/// processes against one shared queue, so each claims only its own tenant's work; production
/// claiming stays unfiltered ([`run_next_eval_job`] / the consumer loop).
pub async fn run_next_eval_job_in_tenant(
    state: &AppState,
    tenant_id: Option<agents_kernel::TenantId>,
) -> Result<bool, agents_worker::WorkerError> {
    let Some(pool) = &state.db else {
        warn!("eval consumer has no database pool");
        return Ok(false);
    };
    let Some(job) = dequeue_next_fair(pool, LEASE_SECS, &[EVAL_JOB_KIND], tenant_id).await? else {
        return Ok(false);
    };
    execute_job(state, job, CancellationToken::new()).await;
    Ok(true)
}

/// The per-replica consumer: at most `eval_max_concurrent_runs` runs at once, claiming nothing
/// new once `token` is cancelled and letting in-flight runs observe the token and finish as
/// `worker_interrupted`. Idle ticks reconcile stale runs across tenants.
pub async fn run_consumer(state: AppState, token: CancellationToken) {
    let Some(pool) = state.db.clone() else {
        warn!("eval consumer has no database pool; not claiming eval jobs");
        return;
    };
    let cap = state.eval_max_concurrent_runs.max(1);
    let mut in_flight: JoinSet<()> = JoinSet::new();
    // The sweep visits every tenant, so it runs beside the claim loop: inline, one pass held back a
    // run someone was watching for as long as the whole pass took.
    let sweep = tokio::spawn({
        let (state, token) = (state.clone(), token.clone());
        async move {
            let sweeps = async {
                loop {
                    reconcile_all_tenants(&state).await;
                    tokio::time::sleep(RECONCILE_EVERY).await;
                }
            };
            token.run_until_cancelled(sweeps).await;
        }
    });
    while !token.is_cancelled() {
        while in_flight.len() < cap && !token.is_cancelled() {
            match dequeue_next_fair(&pool, LEASE_SECS, &[EVAL_JOB_KIND, ROUTING_JOB_KIND], None)
                .await
            {
                Ok(Some(job)) => {
                    let state = state.clone();
                    let token = token.clone();
                    in_flight.spawn(async move {
                        if job.kind == ROUTING_JOB_KIND {
                            execute_routing_job(&state, job, token).await;
                        } else {
                            execute_job(&state, job, token).await;
                        }
                    });
                }
                Ok(None) => break,
                Err(error) => {
                    warn!(error = ?error, "eval dequeue failed");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    break;
                }
            }
        }
        tokio::select! {
            _ = token.cancelled() => break,
            // With a free slot, keep looking for work while other runs are still going.
            _ = tokio::time::sleep(IDLE_POLL), if in_flight.len() < cap => {}
            Some(joined) = in_flight.join_next() => {
                if let Err(error) = joined {
                    warn!(error = ?error, "eval job task failed");
                }
            }
        }
    }
    if let Err(error) = sweep.await {
        warn!(error = ?error, "eval reconcile task failed");
    }
    // In-flight runs observe the token at their next trial/heartbeat and write their own
    // interrupted finish; draining here bounds shutdown to one agent turn per trial slot.
    while in_flight.join_next().await.is_some() {}
}

pub(crate) struct PreparedEval {
    pub(crate) agent_id: Uuid,
    pub(crate) base_prompt: String,
    pub(crate) base_prompt_revs: String,
    pub(crate) model_id: String,
    pub(crate) cite_sources: bool,
    pub(crate) kb_scope: AuthorizedKbScope,
    pub(crate) mcp_tools: Vec<AuthorizedMcpTool>,
    pub(crate) bound_pipelines: Vec<AuthorizedBoundPipeline>,
    pub(crate) tools: Vec<Value>,
    pub(crate) cases: Vec<EvalCaseRow>,
    /// The organization's personal-data rules, applied to every trial as in a chat turn.
    pub(crate) policy: Arc<CompiledPolicy>,
}

async fn finish_run_error(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job: &QueuedJob,
    error_code: &str,
) {
    let error_code = error_code.to_owned();
    let job_id = job.id;
    let finished = finish_job_run(state, actor, job, |conn| {
        Box::pin(async move {
            sqlx::query(
                "UPDATE agent_eval_runs \
                 SET status = 'error', error_code = $1, finished_at = now(), heartbeat_at = now() \
                 WHERE id = $2 AND status IN ('queued', 'running') AND job_id = $3",
            )
            .bind(error_code)
            .bind(run_id)
            .bind(job_id)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected())
        })
    })
    .await;
    if !finished {
        warn!(%run_id, "eval error finish fenced out (lease, attempts or run state)");
    }
}

async fn complete_job_if_pool(state: &AppState, job: &QueuedJob) {
    let Some(pool) = &state.db else {
        return;
    };
    if let Err(error) = complete_job(pool, job.id, job.attempts).await {
        warn!(error = ?error, job_id = %job.id, "eval job completion failed");
    }
}

async fn execute_job(state: &AppState, job: QueuedJob, token: CancellationToken) {
    let actor = ActorRef::new(job.tenant_id, job.principal_id);
    let Some(run_id) = job
        .payload
        .get("runId")
        .and_then(Value::as_str)
        .and_then(|text| Uuid::parse_str(text).ok())
    else {
        warn!(job_id = %job.id, "eval job payload names no run; completing");
        complete_job_if_pool(state, &job).await;
        return;
    };

    // 1. Identity from the job row: membership, feature, edit access, live agent \u2014 in order.
    //    The run row (read in the job tenant's transaction) is authoritative for the agent and
    //    the trial count; the payload's agentId is never trusted.
    let (access_error, run_agent_id, run_trials): (Option<&'static str>, Option<Uuid>, i32) = {
        let Ok(mut tx) = tenant_tx_for_actor(state, &actor).await else {
            complete_job_if_pool(state, &job).await;
            return;
        };
        let run_row: Option<(Uuid, String, Option<Uuid>, i32)> = sqlx::query_as(
            "SELECT agent_id, status, job_id, trials::integer FROM agent_eval_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(tx.conn())
        .await
        .unwrap_or(None);
        let Some((agent_id, run_status, run_job_id, trials)) = run_row else {
            // Another tenant\u2019s (or a missing) run: nothing here to finish, claim discarded.
            let _ = tx.commit().await;
            complete_job_if_pool(state, &job).await;
            return;
        };
        let valid_trials = if matches!(trials, 1 | 3 | 5) {
            trials
        } else {
            3
        };
        if !matches!(run_status.as_str(), "queued" | "running") || run_job_id != Some(job.id) {
            let _ = tx.commit().await;
            complete_job_if_pool(state, &job).await;
            return;
        }
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
             WHERE user_id = $1 AND status = 'active')",
        )
        .bind(actor.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .unwrap_or(false);
        if !member {
            let _ = tx.commit().await;
            finish_run_error(state, &actor, run_id, &job, "access_changed").await;
            return;
        }
        if require_member_feature(&mut tx, actor.user_id, WorkspaceFeature::Agents)
            .await
            .is_err()
        {
            let _ = tx.commit().await;
            finish_run_error(state, &actor, run_id, &job, "access_changed").await;
            return;
        }
        let edit_req = resource_request(
            actor.user_id,
            "agents",
            "agent",
            agent_id,
            "edit",
            AccessLevel::Edit,
        );
        if authorize(&mut tx, &edit_req, agents_kernel::ErrorCode::NotFound)
            .await
            .is_err()
        {
            let _ = tx.commit().await;
            finish_run_error(state, &actor, run_id, &job, "access_changed").await;
            return;
        }
        let agent_alive: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = $1 AND deleted_at IS NULL)",
        )
        .bind(agent_id)
        .fetch_one(tx.conn())
        .await
        .unwrap_or(false);
        let _ = tx.commit().await;
        (
            if !agent_alive {
                Some("agent_deleted")
            } else {
                None
            },
            Some(agent_id),
            valid_trials,
        )
    };
    if let Some(code) = access_error {
        finish_run_error(state, &actor, run_id, &job, code).await;
        return;
    }
    let Some(agent_id) = run_agent_id else {
        finish_run_error(state, &actor, run_id, &job, "access_changed").await;
        return;
    };

    // 2./3. Load draft config and cases at execution time; store what was actually evaluated.
    let prepared = match load_prepared(state, &actor, agent_id, run_id, &job).await {
        Ok(Some(prepared)) => prepared,
        Ok(None) => return, // already finished (no cases, cancelled, or lost ownership)
        Err(()) => {
            finish_run_error(state, &actor, run_id, &job, "internal").await;
            return;
        }
    };
    let trials_per_case = run_trials;

    // 4./5. Heartbeat while trials run outside any transaction.
    let completed = Arc::new(AtomicI32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let heartbeat = {
        let state = state.clone();
        let completed = Arc::clone(&completed);
        let stop = Arc::clone(&stop);
        let token = token.clone();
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
                    "SELECT status FROM agent_eval_runs WHERE id = $1 AND job_id = $2",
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
                    "UPDATE agent_eval_runs \
                     SET completed_trials = $1, heartbeat_at = now() \
                     WHERE id = $2 AND status IN ('queued', 'running') AND job_id = $3",
                )
                .bind(completed.load(Ordering::Relaxed))
                .bind(run_id)
                .bind(job.id)
                .execute(tx.conn())
                .await
                {
                    warn!(error = ?error, "eval heartbeat update failed");
                }
                let _ = tx.commit().await;
            }
        })
    };

    let prepared = Arc::new(prepared);
    let loop_ran = Arc::new(AtomicBool::new(false));
    let judge_ran = Arc::new(AtomicBool::new(false));
    let agent_id = prepared.agent_id;
    let mut results: Vec<Vec<Option<EvalTrialOutcomeDto>>> = prepared
        .cases
        .iter()
        .map(|_| vec![None; trials_per_case as usize])
        .collect();
    let mut tasks: JoinSet<(usize, usize, EvalTrialOutcomeDto)> = JoinSet::new();
    let mut cancelled = false;
    'spawn: for (case_index, case) in prepared.cases.iter().enumerate() {
        for trial_index in 0..trials_per_case as usize {
            if token.is_cancelled() || stop.load(Ordering::Relaxed) {
                cancelled = true;
                break 'spawn;
            }
            while tasks.len() >= TRIALS_IN_FLIGHT {
                match tasks.join_next().await {
                    Some(Ok((c, t, outcome))) => {
                        if let Some(slot) = results.get_mut(c).and_then(|row| row.get_mut(t)) {
                            *slot = Some(outcome);
                        }
                        completed.fetch_add(1, Ordering::Relaxed);
                    }
                    Some(Err(error)) => warn!(error = ?error, "eval trial task failed"),
                    None => break,
                }
                if token.is_cancelled() || stop.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'spawn;
                }
            }
            let state = state.clone();
            let outcome_token = token.clone();
            let loop_ran = Arc::clone(&loop_ran);
            let judge_ran = Arc::clone(&judge_ran);
            let prepared = Arc::clone(&prepared);
            let case = case.clone();
            tasks.spawn(async move {
                let outcome = run_trial(
                    &state,
                    &actor,
                    agent_id,
                    &prepared,
                    &case,
                    &loop_ran,
                    &judge_ran,
                    &outcome_token,
                )
                .await;
                (case_index, trial_index, outcome)
            });
        }
    }
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok((c, t, outcome)) => {
                if let Some(slot) = results.get_mut(c).and_then(|row| row.get_mut(t)) {
                    *slot = Some(outcome);
                }
                completed.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => warn!(error = ?error, "eval trial task failed"),
        }
    }
    heartbeat.abort();

    // Cancelled (by the owner) or stopped (shutdown/lease loss): write nothing further to the
    // run when the owner cancelled it; on shutdown the run becomes worker_interrupted.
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

    // 6. Finish in one fenced transaction.
    let mut case_outcomes: Vec<EvalCaseOutcomeDto> = Vec::with_capacity(prepared.cases.len());
    let mut case_results: Vec<CaseResult> = Vec::with_capacity(prepared.cases.len());
    let mut total_passes = 0_i32;
    let mut total_graded = 0_i32;
    let mut passed_cases = 0_i32;
    for (case_index, case) in prepared.cases.iter().enumerate() {
        let trials: Vec<EvalTrialOutcomeDto> = results
            .get(case_index)
            .map(|row| row.iter().filter_map(|slot| slot.clone()).collect())
            .unwrap_or_default();
        let passes =
            i32::try_from(trials.iter().filter(|t| t.status == "passed").count()).unwrap_or(0);
        let failures =
            i32::try_from(trials.iter().filter(|t| t.status == "failed").count()).unwrap_or(0);
        let errors =
            i32::try_from(trials.iter().filter(|t| t.status == "error").count()).unwrap_or(0);
        let result = case_result(passes, failures, errors);
        if result == CaseResult::Passed {
            passed_cases = passed_cases.saturating_add(1);
        }
        total_passes = total_passes.saturating_add(passes);
        total_graded = total_graded.saturating_add(passes.saturating_add(failures));
        case_results.push(result);
        case_outcomes.push(EvalCaseOutcomeDto {
            case_id: case.id,
            name: case.name.clone(),
            result: result.as_str().to_owned(),
            passes,
            failures,
            errors,
            flaky: is_flaky(passes, failures),
            trials,
        });
    }
    let status = run_status(&case_results);
    let total_cases = i32::try_from(case_outcomes.len()).unwrap_or(0);
    let total_trials = total_cases.saturating_mul(trials_per_case);
    let mut prompt_revs = prepared.base_prompt_revs.clone();
    if loop_ran.load(Ordering::Relaxed) {
        prompt_revs.push(' ');
        prompt_revs
            .push_str(&agents_prompts::prompt(agents_prompts::PromptId::ToolLoop).provenance());
    }
    if judge_ran.load(Ordering::Relaxed) {
        prompt_revs.push(' ');
        prompt_revs
            .push_str(&agents_prompts::prompt(agents_prompts::PromptId::EvalJudge).provenance());
    }
    let rate = pass_rate(total_passes, total_graded);
    let finished = finish_job_run(state, &actor, &job, |conn| {
        Box::pin(async move {
            sqlx::query(
                "UPDATE agent_eval_runs \
                 SET status = $1, passed_cases = $2, total_cases = $3, \
                     completed_trials = $4, total_trials = $5, pass_rate = $6, \
                     results_json = $7, prompt_revs = $8, finished_at = now(), heartbeat_at = now() \
                 WHERE id = $9 AND status = 'running' AND job_id = $10",
            )
            .bind(status)
            .bind(passed_cases)
            .bind(total_cases)
            .bind(total_trials)
            .bind(total_trials)
            .bind(rate)
            .bind(Jsonb(case_outcomes))
            .bind(Some(prompt_revs))
            .bind(run_id)
            .bind(job.id)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected())
        })
    })
    .await;
    if !finished {
        warn!(%run_id, "eval finish fenced out (lease, attempts or run state)");
    }
}

async fn current_run_status(
    state: &AppState,
    actor: &ActorRef,
    run_id: Uuid,
    job_id: Uuid,
) -> Option<String> {
    let mut tx = tenant_tx_for_actor(state, actor).await.ok()?;
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM agent_eval_runs WHERE id = $1 AND job_id = $2")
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
    agent_id: Uuid,
    run_id: Uuid,
    job: &QueuedJob,
) -> Result<Option<PreparedEval>, ()> {
    let mut tx = tenant_tx_for_actor(state, actor).await.map_err(|_| ())?;
    let row: AgentRow = sqlx::query_as(&format!(
        "SELECT {AGENT_COLUMNS} FROM agents WHERE id = $1 AND deleted_at IS NULL"
    ))
    .bind(agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ())?
    .ok_or(())?;
    let cases: Vec<EvalCaseRow> = sqlx::query_as(&format!(
        "SELECT {CASE_COLUMNS} FROM agent_eval_cases WHERE agent_id = $1 \
         ORDER BY created_at ASC LIMIT 30"
    ))
    .bind(agent_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ())?;

    if cases.is_empty() {
        drop(tx);
        finish_run_error(state, actor, run_id, job, "no_cases").await;
        return Ok(None);
    }

    let suite_cases: Vec<super::agent_eval_grading::SuiteCase<'_>> =
        cases.iter().map(|case| case.suite_case()).collect();
    let hash = suite_sha256(&suite_cases);
    let has_criteria = cases.iter().any(|case| !case.criteria.0.is_empty());
    let judge = has_criteria.then(|| judge_model(state));
    let total_cases = i32::try_from(cases.len()).unwrap_or(0);
    let claimed = sqlx::query(
        "UPDATE agent_eval_runs \
         SET status = 'running', draft_revision = $1, suite_sha256 = $2, judge_model = $3, \
             started_at = COALESCE(started_at, now()), heartbeat_at = now(), total_cases = $4 \
         WHERE id = $5 AND status IN ('queued', 'running') AND job_id = $6",
    )
    .bind(row.draft_revision)
    .bind(&hash)
    .bind(judge.clone())
    .bind(total_cases)
    .bind(run_id)
    .bind(job.id)
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;
    if claimed.rows_affected() == 0 {
        let _ = tx.commit().await;
        complete_job_if_pool(state, job).await;
        return Ok(None);
    }

    let agent_cfg = AgentConfig {
        agent_id: row.id,
        tenant_id: actor.tenant_id.as_uuid(),
        agent_version_id: Uuid::nil(),
        intended_purpose: row.intended_purpose,
        system_prompt: row.system_prompt,
        model_id: row.model_id.clone(),
        kb_ids: row.kb_ids,
        tool_ids: row.tool_ids,
        pipeline_ids: row.pipeline_ids,
        cite_sources: row.cite_sources,
        only_from_sources: row.only_from_sources,
        memory_enabled: false,
        answer_length: row.answer_length,
        refused_topics: row.refused_topics,
    };
    let is_kc = agent_cfg.intended_purpose == DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
    let kb_req = KbScope::narrow(&agent_cfg.kb_ids, None, is_kc);
    let kb_scope = resolve_authorized_kb_scope(&mut tx, actor.user_id, &kb_req)
        .await
        .map_err(|_| ())?;
    let user_ctx = load_user_context(&mut tx, actor.user_id, None, true, true, false, false)
        .await
        .map_err(|_| ())?;
    let mcp_runtime = load_mcp_runtime(
        &mut tx,
        actor.user_id,
        Some(agent_cfg.agent_id),
        &agent_cfg.tool_ids,
    )
    .await
    .map_err(|_| ())?;
    let mcp_tools = mcp_runtime.tools;
    let mcp_skills = render_mcp_skills_block(&mcp_runtime.skills);
    let bound_pipelines =
        load_authorized_bound_pipelines(&mut tx, actor.user_id, &agent_cfg.pipeline_ids)
            .await
            .map_err(|_| ())?;
    let mut tools: Vec<Value> = mcp_tools
        .iter()
        .map(AuthorizedMcpTool::to_openai_tool)
        .collect();
    tools.extend(
        bound_pipelines
            .iter()
            .map(AuthorizedBoundPipeline::to_openai_tool),
    );
    let has_kb_tools = !kb_scope.is_empty();
    if has_kb_tools {
        tools.extend(kb_tool_definitions());
    }
    let ai_policy = agents_db::ai_policy::AiPolicyStore::get(&mut tx)
        .await
        .map_err(|_| ())?;
    let policy = compiled_policy(state, actor.tenant_id, &ai_policy)?;
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let built = build_system_prompt_with_revs(&PromptInputs {
        agent: Some(&agent_cfg),
        org_instructions: &ai_policy.policy.instructions.text,
        org_canvas_style: ai_policy
            .policy
            .defaults
            .art_direction
            .as_ref()
            .map(|override_| override_.text.as_str()),
        user_ctx: &user_ctx,
        project_name: "",
        instructions: "",
        project_files: None,
        design_system: None,
        attached_prisms: None,
        attached_files: None,
        mcp_skills: mcp_skills.as_deref(),
        sources: &[],
        cite_sources: agent_cfg.cite_sources,
        is_knowledge_chat: is_kc,
        has_kb_tools,
        today: &today,
    });
    tx.commit().await.map_err(|_| ())?;
    Ok(Some(PreparedEval {
        agent_id,
        base_prompt: built.text,
        base_prompt_revs: built.prompt_revs,
        model_id: row.model_id,
        cite_sources: row.cite_sources,
        kb_scope,
        mcp_tools,
        bound_pipelines,
        tools,
        cases,
        policy,
    }))
}
