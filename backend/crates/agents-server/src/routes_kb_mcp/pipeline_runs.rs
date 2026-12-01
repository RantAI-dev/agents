//! Durable, resumable pipeline execution.
//!
//! A run is persisted — header plus one row per step — and committed *before* step 0's remote I/O,
//! so a crash, a revoked grant, or a consent gate can never lose work that already happened. Every
//! step is claimed with a conditional `UPDATE`, and a resumable pause is bound to a durable
//! `mcp_invocations` row keyed by `{run_id}:{step_index}`.

use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::rbac::{AccessLevel, RbacStore};
use agents_kernel::{ApiError, ErrorCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::dto::{PipelineStepDto, PipelineStepStateDto};
use super::pipeline_execution::{
    RealStepResult, StepRunInput, active_epoch, definitions, is_mcp_step, run_real_step, validate,
};
use super::pipeline_store::{self, InvocationDecision, RunRow};
use super::retrieval::AuthorizedKbScope;
use super::{invalid, not_found};
use crate::AppState;
use crate::routes_prisms_billing::shared::{authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::internal;

/// Everything needed to start (or idempotently replay) one durable pipeline run.
pub(super) struct StartRun<'a> {
    pub pipeline_id: Uuid,
    pub input: Option<&'a str>,
    pub approved_step_indices: &'a [usize],
    pub idempotency_key: Option<&'a str>,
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
    let pinned: Option<(i32, sqlx::types::Json<Vec<PipelineStepDto>>)> = sqlx::query_as(
        "SELECT version, steps_json FROM pipelines WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(request.pipeline_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((version, steps)) = pinned else {
        return Err(not_found());
    };
    let defs = definitions(&steps.0);
    validate(&defs)?;
    if request
        .approved_step_indices
        .iter()
        .any(|&index| index >= steps.0.len())
    {
        return Err(invalid());
    }
    pipeline_store::ensure_version(&mut tx, request.pipeline_id, version).await?;
    tx.commit().await.map_err(|_| internal())?;

    let run_id = Uuid::now_v7();
    let pending: Vec<PipelineStepStateDto> = (0..steps.0.len())
        .map(|index| PipelineStepStateDto {
            index: u8::try_from(index).unwrap_or(u8::MAX),
            status: pipeline_store::PENDING.to_owned(),
            output: None,
            invocation_id: None,
            attempt: Some(0),
            error: None,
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
    pipeline_store::insert_steps(&mut tx, run_id, &steps.0).await?;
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
        return Err(not_found());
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

    // Succeeded steps are reused verbatim; a resume never repeats step 0.
    let mut prior_outputs: Vec<Value> = steps
        .iter()
        .filter(|row| row.status == pipeline_store::SUCCEEDED)
        .filter_map(|row| row.output_json.as_ref().map(|json| json.0.clone()))
        .collect();

    for row in &steps {
        if row.status == pipeline_store::SUCCEEDED {
            continue;
        }
        if pipeline_store::is_terminal(&row.status) {
            return fail_run(
                state,
                principal,
                run_id,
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
                "Authorization revoked",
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
            return pause_step(state, principal, run_id, row.step_index, None, None).await;
        }

        if !claim(state, principal, run_id, row.step_index).await? {
            // Another resume already claimed this step; it owns the upstream call.
            return Err(ApiError::new(ErrorCode::Conflict));
        }

        let origin_call_id = format!("{run_id}:{}", row.step_index);
        let force_approval = def.requires_approval && mcp;
        let outcome = run_real_step(
            state,
            principal,
            &StepRunInput {
                step,
                def,
                prior_outputs: &prior_outputs,
                initial_input: run.input(),
                run_kb_scope: run.kb_scope_ids.as_deref(),
                caller_kb_scope,
                origin_call_id: &origin_call_id,
                force_approval,
            },
        )
        .await;

        match outcome {
            RealStepResult::Output(Ok(value)) => {
                let mut tx = tenant_tx(state, principal).await?;
                pipeline_store::mark_step(
                    &mut tx,
                    run_id,
                    row.step_index,
                    pipeline_store::SUCCEEDED,
                    None,
                    Some(&value),
                    None,
                )
                .await?;
                pipeline_store::sync_run(&mut tx, run_id, pipeline_store::RUNNING, None).await?;
                tx.commit().await.map_err(|_| internal())?;
                prior_outputs.push(value);
            }
            RealStepResult::Output(Err(reason)) => {
                return fail_run(state, principal, run_id, Some(row.step_index), &reason).await;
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
pub(super) async fn cancel(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let run = pipeline_store::load_run(&mut tx, run_id)
        .await?
        .ok_or_else(not_found)?;
    if run.actor_user_id != principal.user_id.as_uuid() {
        return Err(not_found());
    }
    let req = resource_request(
        principal.user_id,
        "pipelines",
        "pipeline",
        run.pipeline_id,
        "view",
        AccessLevel::View,
    );
    authorize(&mut tx, &req, ErrorCode::NotFound).await?;
    if pipeline_store::is_terminal(&run.status) {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    // Succeeded and failed steps are preserved; everything still open is cancelled.
    sqlx::query(
        "UPDATE pipeline_run_steps \
         SET status = 'cancelled', finished_at = now(), updated_at = now() \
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

/// Runs an authorized pipeline bound to an agent from inside the agentic tool loop.
pub(crate) async fn run_bound_pipeline(
    state: &AppState,
    principal: &Principal,
    pipeline_id: Uuid,
    input: Option<&str>,
    caller_kb_scope: Option<&AuthorizedKbScope>,
) -> Result<(bool, String, Value), ApiError> {
    let run = start(
        state,
        principal,
        StartRun {
            pipeline_id,
            input,
            approved_step_indices: &[],
            idempotency_key: None,
            kb_scope_ids: None,
            caller_kb_scope,
        },
    )
    .await?;
    let ok = run.status == pipeline_store::SUCCEEDED;
    let summary = format!("Pipeline {} ({} steps)", run.status, run.step_states.len());
    let payload = json!({
        "runId": run.id,
        "pipelineId": run.pipeline_id,
        "status": run.status,
        "stepStates": run.step_states,
    });
    Ok((ok, summary, payload))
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

/// Claims one step for this caller; `false` means a concurrent caller won the race.
async fn claim(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    step_index: i32,
) -> Result<bool, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let claimed = pipeline_store::claim_step(&mut tx, run_id, step_index)
        .await?
        .is_some();
    if claimed {
        pipeline_store::sync_run(&mut tx, run_id, pipeline_store::RUNNING, None).await?;
    }
    tx.commit().await.map_err(|_| internal())?;
    Ok(claimed)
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
    invocation_id: Option<Uuid>,
    output: Option<&Value>,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    pipeline_store::mark_step(
        &mut tx,
        run_id,
        step_index,
        pipeline_store::AWAITING_APPROVAL,
        invocation_id,
        output,
        None,
    )
    .await?;
    let row =
        pipeline_store::sync_run(&mut tx, run_id, pipeline_store::AWAITING_APPROVAL, None).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(pipeline_store::run_dto(row))
}

async fn fail_run(
    state: &AppState,
    principal: &Principal,
    run_id: Uuid,
    step_index: Option<i32>,
    reason: &str,
) -> Result<super::dto::PipelineRunDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    if let Some(index) = step_index {
        pipeline_store::mark_step(
            &mut tx,
            run_id,
            index,
            pipeline_store::FAILED,
            None,
            None,
            Some(reason),
        )
        .await?;
    }
    let row =
        pipeline_store::sync_run(&mut tx, run_id, pipeline_store::FAILED, Some(reason)).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(pipeline_store::run_dto(row))
}
