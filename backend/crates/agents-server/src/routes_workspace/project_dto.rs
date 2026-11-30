//! DTOs for Project detail, RBAC sharing, Group Projects, reusable files/snippets, linked KBs,
//! and chat-to-project assignment.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub(crate) const PROJECT_CAPACITY_TOKENS: i64 = 100_000;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectDetailDto {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub created_at: String,
    pub updated_at: String,
    pub owned_by_me: bool,
    pub can_view: bool,
    pub can_edit: bool,
    pub can_manage_access: bool,
    pub visibility: String,
    pub use_account_memory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_unit_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_unit_name: Option<String>,
    pub file_count: i64,
    pub kb_count: i64,
    pub total_tokens: i64,
    pub capacity_limit_tokens: i64,
    pub capacity_percent: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectGrantDto {
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub access_level: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub is_owner: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectGrantsResponse {
    pub owner_user_id: Uuid,
    pub tenant_id: Uuid,
    pub data: Vec<ProjectGrantDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpsertProjectGrantRequest {
    pub principal_kind: String,
    #[serde(default)]
    pub principal_id: Option<Uuid>,
    #[serde(default)]
    pub email: Option<String>,
    pub access_level: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectShareDirectoryEntryDto {
    pub kind: String,
    pub id: Uuid,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectShareDirectoryResponse {
    pub data: Vec<ProjectShareDirectoryEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectFileDto {
    pub id: Uuid,
    pub project_id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub source_kind: String,
    pub size_bytes: i64,
    pub token_estimate: i32,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
    pub content_url: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectFilesResponse {
    pub data: Vec<ProjectFileDto>,
    pub total_tokens: i64,
    pub capacity_limit_tokens: i64,
    pub capacity_percent: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadProjectFileRequest {
    pub filename: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateProjectTextRequest {
    pub title: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectKbDto {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub linked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectKbsResponse {
    pub data: Vec<ProjectKbDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkProjectKbRequest {
    pub kb_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MoveChatProjectRequest {
    pub project_id: Option<Uuid>,
}

pub(crate) fn compute_capacity_percent(total_tokens: i64) -> i32 {
    if total_tokens <= 0 {
        return 0;
    }
    let pct = (total_tokens * 100) / PROJECT_CAPACITY_TOKENS;
    i32::try_from(pct.clamp(1, 100)).unwrap_or(100)
}
