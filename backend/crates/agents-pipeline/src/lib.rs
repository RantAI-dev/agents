//! Agent-native 4-step pipelines with execution-time re-authorization and JCS approval binding (M3).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStepStatus {
    Pending,
    AwaitingApproval,
    Running,
    Succeeded,
    Failed,
}
