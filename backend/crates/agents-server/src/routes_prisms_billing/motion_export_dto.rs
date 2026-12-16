//! Wire DTOs for Motion MP4 export jobs (§6, §7).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MotionExportProfile {
    Proof720,
    Delivery1080,
}

impl MotionExportProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proof720 => "proof720",
            Self::Delivery1080 => "delivery1080",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateMotionExportRequest {
    pub format: String,
    pub profile: MotionExportProfile,
    #[serde(default)]
    pub audio_file_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionExportErrorDto {
    pub code: String,
    pub message: String,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionExportListQuery {
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionExportPage {
    pub data: Vec<MotionExportDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionExportDto {
    pub id: Uuid,
    pub prism_id: Uuid,
    pub version: i32,
    pub format: String,
    pub profile: String,
    pub status: String,
    pub stage: Option<String>,
    pub has_audio: bool,
    pub build_key: String,
    pub engine_fingerprint: String,
    pub attempts: i32,
    pub completed_frames: i32,
    pub frame_count: i32,
    pub error: Option<MotionExportErrorDto>,
    pub output_sha256: Option<String>,
    pub output_bytes: Option<i64>,
    pub output_duration_ms: Option<i64>,
    pub expires_at: Option<String>,
    pub retry_after_ms: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}
