//! Agent-native 4-step pipeline state machine.
//!
//! Every step is re-authorized immediately before it runs, including the step that resumes after
//! an approval gate. Approvals are cryptographically bound to `(tenant, actor, resource_version,
//! tool_schema_sha256, args_hash)` so a stale or cross-tenant approval can never unlock execution.

use agents_core::authz::AuthzDecision;
use agents_kernel::{RunId, TenantId, UserId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::PipelineStepStatus;

/// Maximum number of steps in an agent-native pipeline (blueprint §4.1).
pub const MAX_PIPELINE_STEPS: usize = 4;

/// One step of a pipeline definition. `schema_sha256` and `args_hash` pin the exact tool call an
/// approval is bound to; changing either invalidates the approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PipelineStepDef {
    pub index: u8,
    pub name: String,
    pub tool_name: String,
    pub requires_approval: bool,
    pub schema_sha256: String,
    pub args_hash: String,
}

/// A recorded human approval, bound to one run/step by all five fields below.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalRecord {
    pub tenant_id: TenantId,
    pub actor_id: UserId,
    pub resource_version: u32,
    pub tool_schema_sha256: String,
    pub args_hash: String,
    pub approved_at: DateTime<Utc>,
}

/// Re-runs the pure 5-layer authorization evaluator at execution time.
pub trait ReauthChecker {
    /// Returns `Allow` only when `actor_id` still holds the mutating grant for `step` in this
    /// tenant at the supplied `authz_epoch`.
    fn check_execution_auth(
        &self,
        tenant_id: TenantId,
        actor_id: UserId,
        authz_epoch: i32,
        step: &PipelineStepDef,
    ) -> AuthzDecision;
}

/// Executes a single step after authorization and approval gates have both passed.
pub trait StepExecutor {
    /// # Errors
    /// Returns the tool failure reason; the engine maps it to `PipelineError::StepFailed` without
    /// leaking the raw text through an API response.
    fn execute_step(
        &self,
        step: &PipelineStepDef,
        prior_outputs: &[Value],
    ) -> Result<Value, String>;
}

/// Run-level state; mirrors the step statuses plus a terminal `Cancelled` state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStatus {
    Pending,
    AwaitingApproval,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Durable state of one pipeline run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PipelineRunState {
    pub run_id: RunId,
    pub tenant_id: TenantId,
    pub actor_id: UserId,
    pub authz_epoch: i32,
    pub resource_version: u32,
    pub steps: Vec<StepRunState>,
    pub status: PipelineStatus,
}

impl PipelineRunState {
    /// Creates a run with `step_count` pending steps.
    #[must_use]
    pub fn new(
        run_id: RunId,
        tenant_id: TenantId,
        actor_id: UserId,
        authz_epoch: i32,
        resource_version: u32,
        step_count: usize,
    ) -> Self {
        let steps = (0..step_count)
            .map(|i| StepRunState {
                index: u8::try_from(i).unwrap_or(u8::MAX),
                status: PipelineStepStatus::Pending,
                output: None,
            })
            .collect();
        Self {
            run_id,
            tenant_id,
            actor_id,
            authz_epoch,
            resource_version,
            steps,
            status: PipelineStatus::Pending,
        }
    }
}

/// Per-step state inside a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StepRunState {
    pub index: u8,
    pub status: PipelineStepStatus,
    pub output: Option<Value>,
}

/// What an `advance` call accomplished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvanceOutcome {
    /// The run is paused; a matching approval must be supplied to resume.
    AwaitingApproval { step_index: u8 },
    /// Every step succeeded; `outputs` are in step order.
    RunSucceeded { outputs: Vec<Value> },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PipelineError {
    #[error("pipeline definition must contain between 1 and 4 steps, got {0}")]
    InvalidStepCount(usize),
    #[error("step indices must be contiguous starting at zero (expected {expected}, got {actual})")]
    InvalidStepIndex { expected: usize, actual: u8 },
    #[error("run has {run_steps} steps but the definition has {definitions}")]
    DefinitionMismatch {
        run_steps: usize,
        definitions: usize,
    },
    #[error("pipeline run is in terminal state {0:?}")]
    InvalidRunState(PipelineStatus),
    #[error("step {step_index} is not runnable ({status:?})")]
    StepNotRunnable {
        step_index: u8,
        status: PipelineStepStatus,
    },
    #[error("approval record does not match this run and step")]
    ApprovalMismatch,
    #[error("authorization was revoked before step execution")]
    AuthorizationRevoked,
    #[error("step {step_index} execution failed")]
    StepFailed { step_index: u8 },
}

/// Drives a run forward. Stateless so a single engine can serve every tenant.
#[derive(Debug, Default, Clone, Copy)]
pub struct PipelineEngine;

impl PipelineEngine {
    /// Rejects empty definitions and definitions larger than the 4-step blueprint limit.
    ///
    /// # Errors
    /// Returns `InvalidStepCount` or `InvalidStepIndex` for a malformed definition.
    pub fn validate_definitions(defs: &[PipelineStepDef]) -> Result<(), PipelineError> {
        if defs.is_empty() || defs.len() > MAX_PIPELINE_STEPS {
            return Err(PipelineError::InvalidStepCount(defs.len()));
        }
        for (expected, def) in defs.iter().enumerate() {
            let actual = usize::from(def.index);
            if actual != expected {
                return Err(PipelineError::InvalidStepIndex {
                    expected,
                    actual: def.index,
                });
            }
        }
        Ok(())
    }

    /// Advances the run until it pauses for approval, finishes, or fails.
    ///
    /// Re-authorization runs before *every* execution, including the resumed step immediately
    /// after an approval is accepted, so revocation between approval and execution always wins.
    ///
    /// # Errors
    /// Returns the first `PipelineError` that halts the run; the run state is updated to match.
    pub fn advance(
        &self,
        run: &mut PipelineRunState,
        defs: &[PipelineStepDef],
        approval: Option<&ApprovalRecord>,
        reauth: &dyn ReauthChecker,
        executor: &dyn StepExecutor,
    ) -> Result<AdvanceOutcome, PipelineError> {
        Self::validate_definitions(defs)?;
        if run.steps.len() != defs.len() {
            return Err(PipelineError::DefinitionMismatch {
                run_steps: run.steps.len(),
                definitions: defs.len(),
            });
        }
        if matches!(
            run.status,
            PipelineStatus::Succeeded | PipelineStatus::Failed | PipelineStatus::Cancelled
        ) {
            return Err(PipelineError::InvalidRunState(run.status));
        }

        // Validate a supplied approval up front so a tampered record never triggers execution of
        // any step, including steps that precede the gated one.
        if let (Some(record), Some(target)) = (approval, Self::approval_target(defs, run))
            && !Self::approval_matches(run, target, record)
        {
            return Err(PipelineError::ApprovalMismatch);
        }

        for step_def in defs {
            let step_index = usize::from(step_def.index);
            let Some(current) = run.steps.get(step_index) else {
                return Err(PipelineError::DefinitionMismatch {
                    run_steps: run.steps.len(),
                    definitions: defs.len(),
                });
            };
            match current.status {
                PipelineStepStatus::Succeeded => continue,
                PipelineStepStatus::Failed | PipelineStepStatus::Cancelled => {
                    return Err(PipelineError::StepNotRunnable {
                        step_index: step_def.index,
                        status: current.status,
                    });
                }
                PipelineStepStatus::Pending
                | PipelineStepStatus::AwaitingApproval
                | PipelineStepStatus::Running => {}
            }

            if step_def.requires_approval && approval.is_none() {
                if let Some(state) = run.steps.get_mut(step_index) {
                    state.status = PipelineStepStatus::AwaitingApproval;
                }
                run.status = PipelineStatus::AwaitingApproval;
                return Ok(AdvanceOutcome::AwaitingApproval {
                    step_index: step_def.index,
                });
            }

            // This check is deliberately repeated here (the up-front check already covered it):
            // re-authorization must happen after approval acceptance and before execution.
            let decision =
                reauth.check_execution_auth(run.tenant_id, run.actor_id, run.authz_epoch, step_def);
            if decision != AuthzDecision::Allow {
                if let Some(state) = run.steps.get_mut(step_index) {
                    state.status = PipelineStepStatus::Failed;
                }
                run.status = PipelineStatus::Failed;
                return Err(PipelineError::AuthorizationRevoked);
            }

            let prior_outputs: Vec<Value> = run
                .steps
                .iter()
                .filter(|state| state.status == PipelineStepStatus::Succeeded)
                .filter_map(|state| state.output.clone())
                .collect();

            if let Some(state) = run.steps.get_mut(step_index) {
                state.status = PipelineStepStatus::Running;
            }
            run.status = PipelineStatus::Running;

            match executor.execute_step(step_def, &prior_outputs) {
                Ok(output) => {
                    if let Some(state) = run.steps.get_mut(step_index) {
                        state.status = PipelineStepStatus::Succeeded;
                        state.output = Some(output);
                    }
                }
                Err(_reason) => {
                    if let Some(state) = run.steps.get_mut(step_index) {
                        state.status = PipelineStepStatus::Failed;
                    }
                    run.status = PipelineStatus::Failed;
                    return Err(PipelineError::StepFailed {
                        step_index: step_def.index,
                    });
                }
            }
        }

        run.status = PipelineStatus::Succeeded;
        let outputs: Vec<Value> = run
            .steps
            .iter()
            .filter_map(|state| state.output.clone())
            .collect();
        Ok(AdvanceOutcome::RunSucceeded { outputs })
    }

    /// Halts the run: succeeded steps are preserved, every other step is marked `Cancelled`.
    pub fn cancel(&self, run: &mut PipelineRunState) {
        run.status = PipelineStatus::Cancelled;
        for state in &mut run.steps {
            if !matches!(
                state.status,
                PipelineStepStatus::Succeeded | PipelineStepStatus::Failed
            ) {
                state.status = PipelineStepStatus::Cancelled;
            }
        }
    }

    fn approval_target<'a>(
        defs: &'a [PipelineStepDef],
        run: &PipelineRunState,
    ) -> Option<&'a PipelineStepDef> {
        defs.iter().find(|def| {
            def.requires_approval
                && run
                    .steps
                    .get(usize::from(def.index))
                    .is_some_and(|state| state.status != PipelineStepStatus::Succeeded)
        })
    }

    fn approval_matches(
        run: &PipelineRunState,
        step: &PipelineStepDef,
        record: &ApprovalRecord,
    ) -> bool {
        record.tenant_id == run.tenant_id
            && record.actor_id == run.actor_id
            && record.resource_version == run.resource_version
            && record.tool_schema_sha256 == step.schema_sha256
            && record.args_hash == step.args_hash
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use serde_json::json;

    use super::*;

    #[derive(Debug)]
    struct TestReauth {
        current_epoch: Cell<i32>,
    }

    impl TestReauth {
        fn new(epoch: i32) -> Self {
            Self {
                current_epoch: Cell::new(epoch),
            }
        }

        /// Simulates the actor losing the grant after an approval was recorded.
        fn revoke(&self) {
            self.current_epoch.set(self.current_epoch.get() + 1);
        }
    }

    impl ReauthChecker for TestReauth {
        fn check_execution_auth(
            &self,
            _tenant_id: TenantId,
            _actor_id: UserId,
            authz_epoch: i32,
            _step: &PipelineStepDef,
        ) -> AuthzDecision {
            if authz_epoch >= self.current_epoch.get() {
                AuthzDecision::Allow
            } else {
                AuthzDecision::DenyForbidden
            }
        }
    }

    #[derive(Debug, Default)]
    struct CountingExecutor {
        calls: RefCell<Vec<u8>>,
    }

    impl CountingExecutor {
        fn new() -> Self {
            Self {
                calls: RefCell::new(vec![0; MAX_PIPELINE_STEPS]),
            }
        }

        fn calls_for(&self, index: u8) -> u8 {
            self.calls
                .borrow()
                .get(usize::from(index))
                .copied()
                .unwrap_or(0)
        }
    }

    impl StepExecutor for CountingExecutor {
        fn execute_step(
            &self,
            step: &PipelineStepDef,
            prior_outputs: &[Value],
        ) -> Result<Value, String> {
            let mut calls = self.calls.borrow_mut();
            if let Some(slot) = calls.get_mut(usize::from(step.index)) {
                *slot = slot.saturating_add(1);
            }
            drop(calls);
            Ok(json!({ "step": step.index, "prior": prior_outputs.len() }))
        }
    }

    fn definitions_with_len(len: usize, approval_step: Option<u8>) -> Vec<PipelineStepDef> {
        (0..len)
            .map(|i| {
                let index = u8::try_from(i).unwrap_or(u8::MAX);
                PipelineStepDef {
                    index,
                    name: format!("step-{index}"),
                    tool_name: format!("tool-{index}"),
                    requires_approval: approval_step == Some(index),
                    schema_sha256: format!("schema-{index}"),
                    args_hash: format!("args-{index}"),
                }
            })
            .collect()
    }

    fn definitions(approval_step: Option<u8>) -> Vec<PipelineStepDef> {
        definitions_with_len(MAX_PIPELINE_STEPS, approval_step)
    }

    fn approval(
        tenant_id: TenantId,
        actor_id: UserId,
        resource_version: u32,
        schema: &str,
        args: &str,
    ) -> ApprovalRecord {
        ApprovalRecord {
            tenant_id,
            actor_id,
            resource_version,
            tool_schema_sha256: schema.to_owned(),
            args_hash: args.to_owned(),
            approved_at: Utc::now(),
        }
    }

    #[test]
    fn rejects_zero_step_and_five_step_definitions() {
        let engine = PipelineEngine;
        let tenant_id = TenantId::new();
        let actor_id = UserId::new();
        let reauth = TestReauth::new(1);
        let executor = CountingExecutor::new();

        let empty_defs: Vec<PipelineStepDef> = Vec::new();
        let mut empty_run = PipelineRunState::new(RunId::new(), tenant_id, actor_id, 1, 7, 0);
        assert_eq!(
            engine.advance(&mut empty_run, &empty_defs, None, &reauth, &executor),
            Err(PipelineError::InvalidStepCount(0))
        );

        let five_defs = definitions_with_len(5, None);
        let mut five_run = PipelineRunState::new(RunId::new(), tenant_id, actor_id, 1, 7, 5);
        assert_eq!(
            engine.advance(&mut five_run, &five_defs, None, &reauth, &executor),
            Err(PipelineError::InvalidStepCount(5))
        );
        assert_eq!(executor.calls_for(0), 0);
    }

    #[test]
    fn approval_gate_pauses_then_resumes_and_completes_all_four_steps() {
        let engine = PipelineEngine;
        let tenant_id = TenantId::new();
        let actor_id = UserId::new();
        let defs = definitions(Some(1));
        let mut run = PipelineRunState::new(RunId::new(), tenant_id, actor_id, 1, 7, defs.len());
        let reauth = TestReauth::new(1);
        let executor = CountingExecutor::new();

        let paused = engine.advance(&mut run, &defs, None, &reauth, &executor);
        assert_eq!(
            paused,
            Ok(AdvanceOutcome::AwaitingApproval { step_index: 1 })
        );
        assert_eq!(run.status, PipelineStatus::AwaitingApproval);
        assert_eq!(
            run.steps.get(1).map(|step| step.status),
            Some(PipelineStepStatus::AwaitingApproval)
        );
        assert_eq!(executor.calls_for(0), 1);
        assert_eq!(executor.calls_for(1), 0);
        assert_eq!(executor.calls_for(2), 0);
        assert_eq!(executor.calls_for(3), 0);

        let record = approval(tenant_id, actor_id, 7, "schema-1", "args-1");
        let finished = engine.advance(&mut run, &defs, Some(&record), &reauth, &executor);
        assert!(matches!(finished, Ok(AdvanceOutcome::RunSucceeded { .. })));
        assert_eq!(run.status, PipelineStatus::Succeeded);
        assert_eq!(
            run.steps
                .iter()
                .filter(|step| step.status == PipelineStepStatus::Succeeded)
                .count(),
            4
        );
        assert_eq!(executor.calls_for(0), 1);
        assert_eq!(executor.calls_for(1), 1);
        assert_eq!(executor.calls_for(2), 1);
        assert_eq!(executor.calls_for(3), 1);
    }

    #[test]
    fn revocation_after_approval_fails_before_the_approved_step_executes() {
        let engine = PipelineEngine;
        let tenant_id = TenantId::new();
        let actor_id = UserId::new();
        let defs = definitions(Some(1));
        let mut run = PipelineRunState::new(RunId::new(), tenant_id, actor_id, 1, 7, defs.len());
        let reauth = TestReauth::new(1);
        let executor = CountingExecutor::new();

        let paused = engine.advance(&mut run, &defs, None, &reauth, &executor);
        assert_eq!(
            paused,
            Ok(AdvanceOutcome::AwaitingApproval { step_index: 1 })
        );
        assert_eq!(executor.calls_for(0), 1);

        let record = approval(tenant_id, actor_id, 7, "schema-1", "args-1");

        // Permission is revoked (authz epoch bumped) after approval but before step 2 runs.
        reauth.revoke();

        let result = engine.advance(&mut run, &defs, Some(&record), &reauth, &executor);
        assert_eq!(result, Err(PipelineError::AuthorizationRevoked));
        assert_eq!(run.status, PipelineStatus::Failed);
        assert_eq!(
            run.steps.get(1).map(|step| step.status),
            Some(PipelineStepStatus::Failed)
        );
        // The M3 exit gate: the approved step's executor was never called, and neither was any
        // later step.
        assert_eq!(executor.calls_for(1), 0);
        assert_eq!(executor.calls_for(2), 0);
        assert_eq!(executor.calls_for(3), 0);
    }

    #[test]
    fn tampered_approvals_are_rejected_before_any_execution() {
        let engine = PipelineEngine;
        let tenant_id = TenantId::new();
        let actor_id = UserId::new();
        let defs = definitions(Some(0));
        let base = approval(tenant_id, actor_id, 7, "schema-0", "args-0");

        let tampered = [
            ApprovalRecord {
                args_hash: "tampered-args".to_owned(),
                ..base.clone()
            },
            ApprovalRecord {
                tool_schema_sha256: "tampered-schema".to_owned(),
                ..base.clone()
            },
            ApprovalRecord {
                resource_version: base.resource_version.saturating_add(1),
                ..base.clone()
            },
            ApprovalRecord {
                tenant_id: TenantId::new(),
                ..base.clone()
            },
            ApprovalRecord {
                actor_id: UserId::new(),
                ..base
            },
        ];

        for record in tampered {
            let mut run =
                PipelineRunState::new(RunId::new(), tenant_id, actor_id, 1, 7, defs.len());
            let reauth = TestReauth::new(1);
            let executor = CountingExecutor::new();
            let result = engine.advance(&mut run, &defs, Some(&record), &reauth, &executor);
            assert_eq!(result, Err(PipelineError::ApprovalMismatch));
            assert_eq!(run.status, PipelineStatus::Pending);
            assert_eq!(executor.calls_for(0), 0);
        }
    }

    #[test]
    fn cancel_halts_all_pending_steps() {
        let engine = PipelineEngine;
        let tenant_id = TenantId::new();
        let actor_id = UserId::new();
        let defs = definitions(Some(1));
        let mut run = PipelineRunState::new(RunId::new(), tenant_id, actor_id, 1, 7, defs.len());
        let reauth = TestReauth::new(1);
        let executor = CountingExecutor::new();

        let paused = engine.advance(&mut run, &defs, None, &reauth, &executor);
        assert_eq!(
            paused,
            Ok(AdvanceOutcome::AwaitingApproval { step_index: 1 })
        );

        engine.cancel(&mut run);
        assert_eq!(run.status, PipelineStatus::Cancelled);
        assert_eq!(
            run.steps.first().map(|step| step.status),
            Some(PipelineStepStatus::Succeeded)
        );
        assert_eq!(
            run.steps.get(1).map(|step| step.status),
            Some(PipelineStepStatus::Cancelled)
        );
        assert_eq!(
            run.steps.get(2).map(|step| step.status),
            Some(PipelineStepStatus::Cancelled)
        );
        assert_eq!(
            run.steps.get(3).map(|step| step.status),
            Some(PipelineStepStatus::Cancelled)
        );

        let record = approval(tenant_id, actor_id, 7, "schema-1", "args-1");
        assert!(
            engine
                .advance(&mut run, &defs, Some(&record), &reauth, &executor)
                .is_err()
        );
        assert_eq!(executor.calls_for(1), 0);
        assert_eq!(executor.calls_for(2), 0);
        assert_eq!(executor.calls_for(3), 0);
    }
}
