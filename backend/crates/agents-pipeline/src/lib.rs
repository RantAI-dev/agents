//! Agent-native 4-step pipelines with execution-time re-authorization and JCS approval binding (M3).

pub mod engine;

pub use engine::{
    AdvanceOutcome, ApprovalRecord, MAX_PIPELINE_STEPS, PipelineEngine, PipelineError,
    PipelineRunState, PipelineStatus, PipelineStepDef, ReauthChecker, StepExecutor, StepRunState,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStepStatus {
    Pending,
    AwaitingApproval,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}
