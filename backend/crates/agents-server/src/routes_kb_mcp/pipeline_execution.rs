//! Bridges asynchronous tenant authorization to the synchronous pipeline engine.

use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, RbacStore};
use agents_kernel::{ApiError, RunId, TenantId, UserId};
use agents_pipeline::{
    AdvanceOutcome, ApprovalRecord, PipelineEngine, PipelineError, PipelineRunState,
    PipelineStatus, PipelineStepDef, PipelineStepStatus, ReauthChecker, StepExecutor,
};
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use super::dto::{PipelineStepDto, PipelineStepStateDto};
use super::not_found;
use crate::routes_prisms_billing::shared::resource_request;
use crate::routes_workspace::common::internal;

pub(super) fn definitions(steps: &[PipelineStepDto]) -> Vec<PipelineStepDef> {
    let empty = json!({});
    let default_hash = agents_mcp::compute_schema_hash(&empty);
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| PipelineStepDef {
            index: step
                .index
                .unwrap_or_else(|| u8::try_from(index).unwrap_or(u8::MAX)),
            name: step.name.clone(),
            tool_name: step.tool_name.clone(),
            requires_approval: step.requires_approval.unwrap_or(false),
            schema_sha256: step
                .schema_sha256
                .clone()
                .unwrap_or_else(|| default_hash.clone()),
            args_hash: step
                .args_hash
                .clone()
                .unwrap_or_else(|| default_hash.clone()),
        })
        .collect()
}

async fn active_epoch(tx: &mut TenantTx<'_>, actor: UserId) -> Result<Option<i32>, ApiError> {
    sqlx::query_scalar(
        "SELECT authz_epoch FROM tenant_memberships WHERE user_id = $1 AND status = 'active'",
    )
    .bind(actor.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

struct StepAuthorization {
    tenant: TenantId,
    actor: UserId,
    epoch: i32,
    index: u8,
    decision: AuthzDecision,
}

impl ReauthChecker for StepAuthorization {
    fn check_execution_auth(
        &self,
        tenant: TenantId,
        actor: UserId,
        epoch: i32,
        step: &PipelineStepDef,
    ) -> AuthzDecision {
        if (tenant, actor, epoch, step.index) == (self.tenant, self.actor, self.epoch, self.index) {
            self.decision
        } else {
            AuthzDecision::DenyNotFound
        }
    }
}

struct LocalPipelineTools;

impl StepExecutor for LocalPipelineTools {
    fn execute_step(
        &self,
        step: &PipelineStepDef,
        prior_outputs: &[Value],
    ) -> Result<Value, String> {
        match step.tool_name.as_str() {
            "echo" => Ok(prior_outputs
                .last()
                .cloned()
                .unwrap_or_else(|| json!(step.name))),
            _ => Err("Pipeline tool is unavailable".to_owned()),
        }
    }
}

pub(super) async fn execute(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    pipeline_id: Uuid,
    version: i32,
    defs: &[PipelineStepDef],
    approved: &[usize],
) -> Result<PipelineRunState, ApiError> {
    let epoch = active_epoch(tx, principal.user_id)
        .await?
        .ok_or_else(not_found)?;
    let version = u32::try_from(version).map_err(|_| internal())?;
    let mut run = PipelineRunState::new(
        RunId::new(),
        principal.tenant_id,
        principal.user_id,
        epoch,
        version,
        defs.len(),
    );
    let authz = resource_request(
        principal.user_id,
        "pipelines",
        "pipeline",
        pipeline_id,
        "run",
        AccessLevel::Edit,
    );
    for (index, step) in defs.iter().enumerate() {
        let approved_here = approved.contains(&index);
        let approval = (step.requires_approval && approved_here).then(|| ApprovalRecord {
            tenant_id: run.tenant_id,
            actor_id: run.actor_id,
            resource_version: run.resource_version,
            tool_schema_sha256: step.schema_sha256.clone(),
            args_hash: step.args_hash.clone(),
            approved_at: Utc::now(),
        });
        let decision = if active_epoch(tx, principal.user_id).await? == Some(epoch) {
            RbacStore::authorize(tx, &authz)
                .await
                .map_err(|_| internal())?
        } else {
            AuthzDecision::DenyNotFound
        };
        let checker = StepAuthorization {
            tenant: run.tenant_id,
            actor: run.actor_id,
            epoch,
            index: step.index,
            decision,
        };
        // Each advance sees only the approved prefix, so its approval cannot unlock the next step.
        let prefix = defs.get(..=index).ok_or_else(internal)?;
        let tail = run.steps.split_off(index + 1);
        let result = PipelineEngine.advance(
            &mut run,
            prefix,
            approval.as_ref(),
            &checker,
            &LocalPipelineTools,
        );
        run.steps.extend(tail);
        match result {
            Ok(AdvanceOutcome::RunSucceeded { .. }) if index + 1 < defs.len() => {
                run.status = PipelineStatus::Running
            }
            Ok(_) | Err(PipelineError::AuthorizationRevoked | PipelineError::StepFailed { .. }) => {
                break;
            }
            Err(_) => return Err(internal()),
        }
    }
    Ok(run)
}

pub(super) fn run_status(status: PipelineStatus) -> &'static str {
    match status {
        PipelineStatus::Pending => "pending",
        PipelineStatus::AwaitingApproval => "awaiting_approval",
        PipelineStatus::Running => "running",
        PipelineStatus::Succeeded => "succeeded",
        PipelineStatus::Failed => "failed",
        PipelineStatus::Cancelled => "cancelled",
    }
}

pub(super) fn step_states(run: PipelineRunState) -> Vec<PipelineStepStateDto> {
    run.steps
        .into_iter()
        .map(|step| PipelineStepStateDto {
            index: step.index,
            status: match step.status {
                PipelineStepStatus::Pending => "pending",
                PipelineStepStatus::AwaitingApproval => "awaiting_approval",
                PipelineStepStatus::Running => "running",
                PipelineStepStatus::Succeeded => "succeeded",
                PipelineStepStatus::Failed => "failed",
                PipelineStepStatus::Cancelled => "cancelled",
            }
            .to_owned(),
            output: step.output,
        })
        .collect()
}
