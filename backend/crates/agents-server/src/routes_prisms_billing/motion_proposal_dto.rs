//! Wire DTOs for Motion edit proposals (§6).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionProposalThreadRef {
    pub root_id: Uuid,
    pub thread_revision: i32,
    pub placement_revision: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateMotionProposalRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<Uuid>,
    pub expected_base_version: i32,
    pub threads: Vec<MotionProposalThreadRef>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub allow_duration_change: bool,
    #[serde(default)]
    pub allow_asset_replacement: bool,
    #[serde(default)]
    pub allow_reparenting: bool,
    #[serde(default)]
    pub instruction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptMotionProposalRequest {
    pub expected_base_version: i32,
    pub candidate_digest: String,
    pub resolve_root_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionProposalCreatedDto {
    pub id: Uuid,
    pub state: String,
    pub retry_after_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionProposalOutcomeDto {
    pub root_id: Uuid,
    pub result: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionProposalDto {
    pub id: Uuid,
    pub base_version: i32,
    pub state: String,
    pub scope: String,
    pub allow_duration_change: bool,
    pub allow_asset_replacement: bool,
    pub allow_reparenting: bool,
    pub duration_delta_frames: i32,
    pub threads: Vec<MotionProposalThreadRef>,
    /// Validated operations. Each operation's `affectedFrames` is a list of half-open
    /// `[startFrame, endFrameExclusive)` spans on the candidate's FINAL timeline (film frames),
    /// after every `setShotDuration` ripple; it is never an intermediate-operation timeline.
    pub operations: Vec<Value>,
    pub outcomes: Vec<MotionProposalOutcomeDto>,
    /// Derived candidate scope. Its `frames` uses the same candidate FINAL timeline as each
    /// operation's `affectedFrames`.
    pub affected_scope: Value,
    /// Explicit lineage from `baseVersion` to this candidate: per-shot old/new frame maps,
    /// declared retime flags and deleted-shot tombstones. `null` until a valid candidate exists.
    #[serde(default)]
    pub lineage: Option<Value>,
    pub candidate_digest: Option<String>,
    pub candidate_body: Option<String>,
    pub error_code: Option<String>,
    pub diagnostics: Vec<String>,
    pub accepted_version: Option<i32>,
    pub expires_at: String,
    pub created_at: String,
    pub updated_at: String,
    pub retry_after_ms: Option<i64>,
}
