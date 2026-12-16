//! Wire DTOs for Motion storyboards: the editable creation checkpoint and Create draft (§3).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionStoryboardShot {
    pub id: String,
    pub copy: String,
    pub duration_frames: i64,
    pub asset_refs: Vec<Uuid>,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionStoryboardAudio {
    /// `none` or `licensed`.
    pub choice: String,
    pub file_id: Option<Uuid>,
    pub title: Option<String>,
    pub license: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateMotionStoryboardRequest {
    pub expected_revision: i32,
    pub title: String,
    pub shots: Vec<MotionStoryboardShot>,
    pub audio: MotionStoryboardAudio,
    pub assumptions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateMotionStoryboardDraftRequest {
    pub expected_revision: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionStoryboardDto {
    pub id: Uuid,
    pub chat_id: Uuid,
    pub message_id: Uuid,
    pub ordinal: i32,
    pub title: String,
    pub revision: i32,
    /// `draft`, `building`, `ready` or `failed`.
    pub state: String,
    pub shots: Vec<MotionStoryboardShot>,
    pub audio: MotionStoryboardAudio,
    pub assumptions: Vec<String>,
    pub design_system_id: Option<Uuid>,
    pub prism_id: Option<Uuid>,
    pub version: Option<i32>,
    pub error_code: Option<String>,
    pub diagnostics: Vec<String>,
    pub retry_after_ms: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionStoryboardPage {
    pub data: Vec<MotionStoryboardDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionStoryboardQuery {
    pub limit: Option<i64>,
    pub cursor: Option<Uuid>,
    pub message_id: Option<Uuid>,
}
