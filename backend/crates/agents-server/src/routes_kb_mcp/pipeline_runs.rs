//! Durable, resumable pipeline execution.
//!
//! A run is persisted — header plus one row per step — and committed *before* step 0's remote I/O,
//! so a crash, a revoked grant, or a consent gate can never lose work that already happened. Every
//! step is claimed with a conditional `UPDATE` that takes a lease and bumps a fencing token, and a
//! resumable pause is bound to a durable `mcp_invocations` row keyed by `{run_id}:{step_index}`.
//!
//! Three rules make the engine safe under concurrency:
//!
//! 1. **Claim before I/O, fence after.** The claim transaction commits the *before* a network call;
//!    the completion is a fenced conditional update, so a cancelled run or a newer attempt is never
//!    overwritten by a late worker.
//! 2. **Recover before reading.** A resume first resolves expired leases (see
//!    [`pipeline_store::recover_expired_leases`]) so a wedged step is either failed as
//!    `outcome_unknown` or safely reclaimed instead of staying invisible.
//! 3. **One runner.** A run belongs to the user who started it, whose personal MCP credentials and
//!    private KBs produced its outputs. Only that runner may resume it; anyone else may cancel it
//!    only with admin authority, and never resume.

use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::rbac::{AccessLevel, RbacStore};
use agents_kernel::{ApiError, ErrorCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::dto::PipelineStepStateDto;
use super::mcp_invocations::{AbandonedRequest, withdraw_pending};
use super::pipeline_execution::{
    RealStepResult, StepRunInput, active_epoch, definitions, is_mcp_step, run_real_step, validate,
};
use super::pipeline_runs_api::settled_run;
use super::pipeline_sources::{SOURCE_LOST, cited_steps, uses_a_lost_source};
use super::pipeline_store::{self, InvocationDecision, Lease, RunRow};
use super::retrieval::AuthorizedKbScope;
use super::{invalid, not_found};
use crate::AppState;
use crate::routes_prisms_billing::shared::{authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::internal;

/// Everything needed to start (or idempotently replay) one durable pipeline run.
pub(super) struct StartRun<'a> {
    pub pipeline_id: Uuid,
    pub input: Option<&'a Value>,
    pub approved_step_indices: &'a [usize],
    pub idempotency_key: Option<&'a str>,
    /// The run's persisted KB narrowing. `None` leaves the run unrestricted; `Some(ids)` — even an
    /// empty list — pins the run to exactly those KBs for its whole life, including every resume.
    pub kb_scope_ids: Option<&'a [Uuid]>,
    /// The chat's already-narrowed KB scope when this run came from an agent-bound pipeline.
    pub caller_kb_scope: Option<&'a AuthorizedKbScope>,
}

/// Starts a run: authorize, pin the version, persist everything, then advance.
pub(super) async fn start(
    state: &AppState,
    principal: &Principal,
    request: StartRun<'_>,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let req = resource_request(
        principal.user_id,
        "pipelines",
        "pipeline",
        request.pipeline_id,
        "run",
        AccessLevel::View,
    );
    authorize(&mut tx, &req, ErrorCode::NotFound).await?;
    let epoch = active_epoch(&mut tx, principal.user_id)
        .await?
        .ok_or_else(not_found)?;
    if let Some(key) = request.idempotency_key
        && let Some(existing) = pipeline_store::find_idempotent(
            &mut tx,
            request.pipeline_id,
            principal.user_id.as_uuid(),
            key,
        )
        .await?
    {
        // A replay never re-executes: the original run (and its outputs) is the answer.
        tx.commit().await.map_err(|_| internal())?;
        return Ok(pipeline_store::run_dto(existing));
    }
    let version: Option<i32> =
        sqlx::query_scalar("SELECT version FROM pipelines WHERE id = $1 AND deleted_at IS NULL")
            .bind(request.pipeline_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    let Some(version) = version else {
        return Err(not_found());
    };
    // Freeze (or reuse) the snapshot first, then read the steps *only* from it: what this run
    // executes is exactly what a later resume will find, with no mutable table in between.
    pipeline_store::ensure_version(&mut tx, request.pipeline_id, version).await?;
    let steps = pipeline_store::pinned_steps(&mut tx, request.pipeline_id, version).await?;
    let defs = definitions(&steps);
    validate(&defs)?;
    if request
        .approved_step_indices
        .iter()
        .any(|&index| index >= steps.len())
    {
        return Err(invalid());
    }
    tx.commit().await.map_err(|_| internal())?;

    let run_id = Uuid::now_v7();
    let pending: Vec<PipelineStepStateDto> = (0..steps.len())
        .map(|index| PipelineStepStateDto {
            index: u8::try_from(index).unwrap_or(u8::MAX),
            status: pipeline_store::PENDING.to_owned(),
            output: None,
            invocation_id: None,
            attempt: Some(0),
            error: None,
            output_withheld: None,
        })
        .collect();

    // The whole run is committed before step 0 touches the network.
    let mut tx = tenant_tx(state, principal).await?;
    let inserted = pipeline_store::insert_run(
        &mut tx,
        run_id,
        request.pipeline_id,
        principal.user_id.as_uuid(),
        version,
        pipeline_store::PENDING,
        &pending,
        request.idempotency_key,
        request.input,
        request.kb_scope_ids,
        epoch,
    )
    .await?;
    if inserted.is_none() {
        let key = request.idempotency_key.unwrap_or_default();
        let existing = pipeline_store::find_idempotent(
            &mut tx,
            request.pipeline_id,
            principal.user_id.as_uuid(),
            key,
        )
        .await?
        .ok_or_else(internal)?;
        tx.commit().await.map_err(|_| internal())?;
        return Ok(pipeline_store::run_dto(existing));
    }
    pipeline_store::insert_steps(&mut tx, run_id, &steps).await?;
    tx.commit().await.map_err(|_| internal())?;

    advance(
        state,
        principal,
        run_id,
        request.approved_step_indices,
        request.caller_kb_scope,
    )
    .await
}

/// Drives a persisted run forward until it pauses, finishes, or fails.
pub(super) async fn advance(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    pre_approved: &[usize],
    caller_kb_scope: Option<&AuthorizedKbScope>,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    // Resolve expired leases before reading the state: a step whose worker died is either failed
    // as `outcome_unknown` (side effects) or returned to `pending` (safe to repeat).
    {
        let mut tx = tenant_tx(state, principal).await?;
        pipeline_store::recover_expired_leases(&mut tx, Some(run_id)).await?;
        tx.commit().await.map_err(|_| internal())?;
    }
    let (run, steps) = {
        let mut tx = tenant_tx(state, principal).await?;
        let run = pipeline_store::load_run(&mut tx, run_id)
            .await?
            .ok_or_else(not_found)?;
        let steps = pipeline_store::load_steps(&mut tx, run_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        (run, steps)
    };
    if run.actor_user_id != principal.user_id.as_uuid() {
        // A non-runner must never inherit the runner's approvals or MCP credentials.
        return Err(permission_denied());
    }
    if pipeline_store::is_terminal(&run.status) {
        return Ok(pipeline_store::run_dto(run));
    }
    let pinned = {
        let mut tx = tenant_tx(state, principal).await?;
        let pinned =
            pipeline_store::pinned_steps(&mut tx, run.pipeline_id, run.pipeline_version).await?;
        tx.commit().await.map_err(|_| internal())?;
        pinned
    };
    let defs = definitions(&pinned);
    validate(&defs)?;

    // Succeeded outputs are reused verbatim; a resume never repeats step 0. Indexed by step index so
    // a mapping can address `{{steps.<index>}}` precisely.
    let mut outputs: Vec<Option<Value>> = vec![None; pinned.len()];
    for row in &steps {
        if row.status != pipeline_store::SUCCEEDED {
            continue;
        }
        let Ok(index) = usize::try_from(row.step_index) else {
            continue;
        };
        if let Some(slot) = outputs.get_mut(index) {
            *slot = row.output_json.as_ref().map(|json| json.0.clone());
        }
    }
    let run_scope = run.kb_narrowing();
    // One identifier per attempt of this run drive; the lease and the fence are what actually
    // protect the step, the owner is for forensics.
    let lease_owner = Uuid::now_v7();

    for row in &steps {
        if row.status == pipeline_store::SUCCEEDED {
            continue;
        }
        if row.status == pipeline_store::OUTCOME_UNKNOWN {
            return fail_run(
                state,
                principal,
                run_id,
                None,
                None,
                pipeline_store::OUTCOME_UNKNOWN_RUN_SUMMARY,
            )
            .await;
        }
        if pipeline_store::is_terminal(&row.status) {
            return fail_run(
                state,
                principal,
                run_id,
                None,
                None,
                "Pipeline step is not runnable",
            )
            .await;
        }
        let Ok(index) = usize::try_from(row.step_index) else {
            return fail_run(
                state,
                principal,
                run_id,
                None,
                None,
                "Pipeline definition changed",
            )
            .await;
        };
        let (Some(step), Some(def)) = (pinned.get(index), defs.get(index)) else {
            return fail_run(
                state,
                principal,
                run_id,
                None,
                None,
                "Pipeline definition changed",
            )
            .await;
        };

        // Re-authorization immediately before execution, including the post-approval step.
        if !step_allowed(state, principal, run.pipeline_id, run.authz_epoch).await? {
            return fail_run(
                state,
                principal,
                run_id,
                Some(row.step_index),
                None,
                "Authorization revoked",
            )
            .await;
        }

        // A run can wait for days, and a passage an earlier step found is only as readable as its
        // document is now.
        let version = (run.pipeline_id, run.pipeline_version);
        if uses_a_lost_source(state, principal, version, &outputs, index).await? {
            return fail_run(
                state,
                principal,
                run_id,
                Some(row.step_index),
                None,
                SOURCE_LOST,
            )
            .await;
        }

        // A step waiting on a durable consent is driven by that decision, never by a blind retry.
        let mut approved_by_invocation = false;
        if let Some(invocation_id) = row.invocation_id {
            let decision = {
                let mut tx = tenant_tx(state, principal).await?;
                let decision = pipeline_store::invocation_decision(
                    &mut tx,
                    invocation_id,
                    principal.user_id.as_uuid(),
                )
                .await?;
                tx.commit().await.map_err(|_| internal())?;
                decision
            };
            match decision {
                InvocationDecision::Approved => approved_by_invocation = true,
                InvocationDecision::Pending => {
                    return Ok(pipeline_store::run_dto(
                        current_run(state, principal, run_id).await?,
                    ));
                }
                InvocationDecision::Expired => {
                    return fail_run(
                        state,
                        principal,
                        run_id,
                        Some(row.step_index),
                        None,
                        "Approval expired",
                    )
                    .await;
                }
                InvocationDecision::Denied | InvocationDecision::Missing => {
                    return fail_run(
                        state,
                        principal,
                        run_id,
                        Some(row.step_index),
                        None,
                        "Approval denied",
                    )
                    .await;
                }
            }
        }

        let mcp = is_mcp_step(step);
        let approved_here = approved_by_invocation || pre_approved.contains(&index);
        // MCP steps realize their gate through the durable invocation, so they always dispatch.
        if def.requires_approval && !mcp && !approved_here {
            return pause_step(state, principal, run_id, row.step_index, None, None, None).await;
        }

        // The claim (with its lease and fence) is committed before the outbound call.
        let Some(lease) = claim(state, principal, run_id, row.step_index, lease_owner).await?
        else {
            return lost_claim(state, principal, run_id).await;
        };

        let origin_call_id = format!("{run_id}:{}", row.step_index);
        let force_approval = def.requires_approval && mcp;
        let outcome = run_real_step(
            state,
            principal,
            &StepRunInput {
                step,
                def,
                step_index: index,
                step_outputs: &outputs,
                initial_input: run.input_value(),
                run_kb_scope: run_scope.as_deref(),
                caller_kb_scope,
                origin_call_id: &origin_call_id,
                force_approval,
            },
        )
        .await;

        match outcome {
            RealStepResult::Output(Ok(value)) => {
                let completion = Completion {
                    step_status: pipeline_store::SUCCEEDED,
                    run_status: pipeline_store::RUNNING,
                    invocation_id: None,
                    output: Some(value.clone()),
                    step_error: None,
                    run_error: None,
                };
                match write_step(state, principal, run_id, row.step_index, lease, completion)
                    .await?
                {
                    StepWrite::FencedOut(row) => return Ok(pipeline_store::run_dto(row)),
                    StepWrite::Applied(row) => {
                        if pipeline_store::is_terminal(&row.status) {
                            return Ok(pipeline_store::run_dto(row));
                        }
                        if let Some(slot) = outputs.get_mut(index) {
                            *slot = Some(value);
                        }
                    }
                }
            }
            RealStepResult::Output(Err(reason)) => {
                return fail_run(
                    state,
                    principal,
                    run_id,
                    Some(row.step_index),
                    Some(lease),
                    &reason,
                )
                .await;
            }
            RealStepResult::AwaitingMcpApproval {
                invocation_id,
                approval_request,
            } => {
                let output = json!({ "approvalRequest": approval_request });
                return pause_step(
                    state,
                    principal,
                    run_id,
                    row.step_index,
                    Some(lease),
                    invocation_id,
                    Some(&output),
                )
                .await;
            }
        }
    }

    finish(state, principal, run_id, pipeline_store::SUCCEEDED, None).await
}

/// Cancels a run that has not reached a terminal state.
///
/// The runner may always cancel. Another caller may only cancel with admin authority on the
/// pipeline — a read grant is not enough, because cancelling destroys someone else's in-flight work.
pub(super) async fn cancel(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let run = pipeline_store::load_run(&mut tx, run_id)
        .await?
        .ok_or_else(not_found)?;
    let view = resource_request(
        principal.user_id,
        "pipelines",
        "pipeline",
        run.pipeline_id,
        "view",
        AccessLevel::View,
    );
    authorize(&mut tx, &view, ErrorCode::NotFound).await?;
    if run.actor_user_id != principal.user_id.as_uuid() {
        let admin = resource_request(
            principal.user_id,
            "pipelines",
            "pipeline",
            run.pipeline_id,
            "delete",
            AccessLevel::Admin,
        );
        authorize(&mut tx, &admin, ErrorCode::PermissionDenied).await?;
    }
    if pipeline_store::is_terminal(&run.status) {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    // Succeeded and failed steps are preserved; everything still open is cancelled. Clearing the
    // lease makes any in-flight completion fail its fence instead of resurrecting the step.
    sqlx::query(
        "UPDATE pipeline_run_steps \
         SET status = 'cancelled', lease_owner = NULL, lease_expires_at = NULL, \
             finished_at = now(), updated_at = now() \
         WHERE run_id = $1 AND status IN ('pending', 'awaiting_approval', 'running')",
    )
    .bind(run_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    let row = pipeline_store::sync_run(&mut tx, run_id, pipeline_store::CANCELLED, None).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(pipeline_store::run_dto(row))
}

/// Ends a run that waits for an approval nobody will be asked for, together with that approval.
pub(crate) async fn abandon_bound_run(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
) -> Result<(), ApiError> {
    let cancelled = cancel(state, principal, run_id).await;
    // Also when the run could not be cancelled: an approval left over could still start its tool.
    withdraw_pending(state, principal, AbandonedRequest::PipelineRun(run_id)).await?;
    cancelled.map(|_| ())
}

/// How a pipeline run called from a chat stands when the call returns.
pub(crate) struct BoundPipelineRun {
    pub run_id: Uuid,
    pub ok: bool,
    pub awaiting_approval: bool,
    pub summary: String,
    pub payload: Value,
    /// For each step, the steps whose sources its text can cite.
    pub cites: Vec<Vec<usize>>,
}

/// Runs an authorized pipeline bound to an agent from inside the agentic tool loop.
pub(crate) async fn run_bound_pipeline(
    state: &AppState,
    principal: &Principal,
    pipeline_id: Uuid,
    input: Option<&str>,
    caller_kb_scope: Option<&AuthorizedKbScope>,
) -> Result<BoundPipelineRun, ApiError> {
    // The agent's KB scope is persisted on the run (not just handed to this call) so a step that
    // runs after a pause cannot silently widen back to every KB the runner can see.
    let caller_kb_ids = caller_kb_scope.map(AuthorizedKbScope::all_local_ids);
    let bound_input = input.map(|text| Value::String(text.to_owned()));
    let run = start(
        state,
        principal,
        StartRun {
            pipeline_id,
            input: bound_input.as_ref(),
            approved_step_indices: &[],
            idempotency_key: None,
            kb_scope_ids: caller_kb_ids.as_deref(),
            caller_kb_scope,
        },
    )
    .await?;
    let run = settled_run(state, principal, run).await?;
    let cites = cited_steps(state, principal, &run).await?;
    let ok = run.status == pipeline_store::SUCCEEDED;
    let summary = format!("Pipeline {} ({} steps)", run.status, run.step_states.len());
    let payload = json!({
        "runId": run.id,
        "pipelineId": run.pipeline_id,
        "status": run.status,
        "stepStates": run.step_states,
    });
    Ok(BoundPipelineRun {
        run_id: run.id,
        ok,
        awaiting_approval: run.status == pipeline_store::AWAITING_APPROVAL,
        summary,
        payload,
        cites,
    })
}

fn permission_denied() -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied)
}

async fn current_run(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
) -> Result<RunRow, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let row = pipeline_store::load_run(&mut tx, run_id)
        .await?
        .ok_or_else(not_found)?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(row)
}

/// The answer for a step that this caller did not get, with the run and the step left as they are.
async fn lost_claim(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let current = current_run(state, principal, run_id).await?;
    if pipeline_store::is_terminal(&current.status) {
        // Cancelled concurrently: report the real state instead of pretending to run.
        return Ok(pipeline_store::run_dto(current));
    }
    // Another resume already claimed this step; it owns the upstream call.
    Err(ApiError::new(ErrorCode::Conflict))
}

/// Epoch equality plus a fresh RBAC evaluation, in one short transaction.
async fn step_allowed(
    state: &AppState,
    principal: &Principal,
    pipeline_id: Uuid,
    epoch: i32,
) -> Result<bool, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let current = active_epoch(&mut tx, principal.user_id).await?;
    let allowed = if current == Some(epoch) {
        let req = resource_request(
            principal.user_id,
            "pipelines",
            "pipeline",
            pipeline_id,
            "run",
            AccessLevel::View,
        );
        match RbacStore::authorize(&mut tx, &req).await {
            Ok(AuthzDecision::Allow) => true,
            Ok(_) => false,
            Err(_) => return Err(internal()),
        }
    } else {
        false
    };
    tx.commit().await.map_err(|_| internal())?;
    Ok(allowed)
}

/// Claims one step for this caller; `None` means a concurrent caller won the race.
async fn claim(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    step_index: i32,
    lease_owner: Uuid,
) -> Result<Option<Lease>, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let lease = pipeline_store::claim_step(
        &mut tx,
        run_id,
        step_index,
        lease_owner,
        pipeline_store::LEASE_SECONDS,
    )
    .await?;
    if lease.is_some() {
        pipeline_store::sync_run(&mut tx, run_id, pipeline_store::RUNNING, None).await?;
    }
    tx.commit().await.map_err(|_| internal())?;
    Ok(lease)
}

/// One step transition, expressed as the step status plus the run status it implies.
struct Completion<'a> {
    step_status: &'a str,
    run_status: &'a str,
    invocation_id: Option<Uuid>,
    output: Option<Value>,
    step_error: Option<&'a str>,
    run_error: Option<&'a str>,
}

enum StepWrite {
    Applied(RunRow),
    /// The fence rejected the write (cancel won, or the lease was reclaimed); this is the truth.
    FencedOut(RunRow),
}

/// Applies a fenced completion and syncs the run header in the same transaction.
async fn write_step(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    step_index: i32,
    lease: Lease,
    completion: Completion<'_>,
) -> Result<StepWrite, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let applied = pipeline_store::complete_step(
        &mut tx,
        run_id,
        step_index,
        lease,
        completion.step_status,
        completion.invocation_id,
        completion.output.as_ref(),
        completion.step_error,
    )
    .await?;
    if !applied {
        let row = pipeline_store::load_run(&mut tx, run_id)
            .await?
            .ok_or_else(not_found)?;
        tx.commit().await.map_err(|_| internal())?;
        return Ok(StepWrite::FencedOut(row));
    }
    let row =
        pipeline_store::sync_run(&mut tx, run_id, completion.run_status, completion.run_error)
            .await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(StepWrite::Applied(row))
}

async fn finish(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    status: &str,
    error_summary: Option<&str>,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let row = pipeline_store::sync_run(&mut tx, run_id, status, error_summary).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(pipeline_store::run_dto(row))
}

async fn pause_step(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    step_index: i32,
    lease: Option<Lease>,
    invocation_id: Option<Uuid>,
    output: Option<&Value>,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    // A pause that happens after the claim is fenced like any other completion: a cancel that
    // landed during the outbound call must not be overwritten by `awaiting_approval`.
    if let Some(lease) = lease {
        let completion = Completion {
            step_status: pipeline_store::AWAITING_APPROVAL,
            run_status: pipeline_store::AWAITING_APPROVAL,
            invocation_id,
            output: output.cloned(),
            step_error: None,
            run_error: None,
        };
        return match write_step(state, principal, run_id, step_index, lease, completion).await? {
            StepWrite::Applied(row) | StepWrite::FencedOut(row) => Ok(pipeline_store::run_dto(row)),
        };
    }
    let mut tx = tenant_tx(state, principal).await?;
    let is_marked = pipeline_store::mark_step(
        &mut tx,
        run_id,
        step_index,
        pipeline_store::AWAITING_APPROVAL,
        invocation_id,
        output,
        None,
    )
    .await?;
    if !is_marked {
        drop(tx);
        return lost_claim(state, principal, run_id).await;
    }
    let row =
        pipeline_store::sync_run(&mut tx, run_id, pipeline_store::AWAITING_APPROVAL, None).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(pipeline_store::run_dto(row))
}

/// Fails the run, and optionally the step, reporting whatever the database actually holds.
///
/// With a `lease` the step write is fenced: if the run was cancelled while the step executed, the
/// cancellation stands and the cancelled run is returned instead of a fabricated `failed` one.
/// Without one the step was refused before it was claimed, so a step that somebody else has claimed
/// meanwhile is left to them.
async fn fail_run(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    step_index: Option<i32>,
    lease: Option<Lease>,
    reason: &str,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    if let (Some(index), Some(lease)) = (step_index, lease) {
        let completion = Completion {
            step_status: pipeline_store::FAILED,
            run_status: pipeline_store::FAILED,
            invocation_id: None,
            output: None,
            step_error: Some(reason),
            run_error: Some(reason),
        };
        return match write_step(state, principal, run_id, index, lease, completion).await? {
            StepWrite::Applied(row) | StepWrite::FencedOut(row) => Ok(pipeline_store::run_dto(row)),
        };
    }
    let mut tx = tenant_tx(state, principal).await?;
    if let Some(index) = step_index {
        let is_marked = pipeline_store::mark_step(
            &mut tx,
            run_id,
            index,
            pipeline_store::FAILED,
            None,
            None,
            Some(reason),
        )
        .await?;
        if !is_marked {
            drop(tx);
            return lost_claim(state, principal, run_id).await;
        }
    }
    let row =
        pipeline_store::sync_run(&mut tx, run_id, pipeline_store::FAILED, Some(reason)).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(pipeline_store::run_dto(row))
}
