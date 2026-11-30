//! Strict camelCase request and response types for Phase 4 routes.

use agents_kb::{
    RemoteBackendHealth, RemoteConfidenceDto, RemoteJobView, RemoteMultiVersionWarningDto,
    RemoteTableDto, RemoteTableRefDto,
};
use agents_sandbox::{DeckDocument, LayoutAuditReport, LayoutViolation};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::routes_workspace::common::ChatCitationDto;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDto {
    pub id: Uuid,
    pub external_kb_id: String,
    pub name: String,
    pub description: String,
    pub document_count: i64,
    #[serde(default = "default_local_backend")]
    pub backend_kind: String,
    pub created_at: String,
    /// Caller capabilities resolved by the single KB access evaluator, not by the client.
    #[serde(default)]
    pub owned_by_me: bool,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_manage_access: bool,
    #[serde(default)]
    pub visibility: Option<String>,
}

fn default_local_backend() -> String {
    "local".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbPage {
    pub data: Vec<KbDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateKbRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub external_kb_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdateKbRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbShareDirectoryEntryDto {
    pub kind: String,
    pub id: Uuid,
    pub label: String,
    #[serde(default)]
    pub secondary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbShareDirectoryResponse {
    pub data: Vec<KbShareDirectoryEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbGrantDto {
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub access_level: String,
    pub label: String,
    #[serde(default)]
    pub email: Option<String>,
    pub is_owner: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbGrantsResponse {
    #[serde(default)]
    pub owner_user_id: Option<Uuid>,
    pub tenant_id: Uuid,
    pub data: Vec<KbGrantDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpsertKbGrantRequest {
    pub principal_kind: String,
    #[serde(default)]
    pub principal_id: Option<Uuid>,
    #[serde(default)]
    pub email: Option<String>,
    pub access_level: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDocumentDto {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub title: String,
    pub source_type: String,
    pub filename: String,
    pub content_text: String,
    pub page_count: i32,
    pub status: String,
    pub error_message: Option<String>,
    #[serde(default)]
    pub external_doc_id: Option<String>,
    #[serde(default)]
    pub ingest_job_id: Option<String>,
    #[serde(default)]
    pub doc_key: Option<String>,
    #[serde(default)]
    pub doc_version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDocumentDetailDto {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub title: String,
    pub source_type: String,
    pub filename: String,
    pub content_text: String,
    pub page_count: i32,
    /// Paragraph-aware split of `content_text` into `page_count` roughly equal pages.
    pub pages: Vec<String>,
    pub status: String,
    pub error_message: Option<String>,
    #[serde(default)]
    pub external_doc_id: Option<String>,
    #[serde(default)]
    pub ingest_job_id: Option<String>,
    #[serde(default)]
    pub doc_key: Option<String>,
    #[serde(default)]
    pub doc_version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDocumentsPage {
    pub data: Vec<KbDocumentDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateKbDocumentRequest {
    pub title: String,
    #[serde(default)]
    pub source_type: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    pub content_text: String,
    #[serde(default)]
    pub page_count: Option<i32>,
    #[serde(default)]
    pub doc_key: Option<String>,
    #[serde(default)]
    pub doc_version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UploadKbFileRequest {
    pub filename: String,
    pub data_base64: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub doc_key: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
    #[serde(default)]
    pub acl_principals: Option<Vec<String>>,
    #[serde(default)]
    pub table_privacy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbCapabilitiesDto {
    pub backend: String,
    pub healthy: bool,
    pub version: String,
    pub tier: String,
    pub extensions: Vec<String>,
    pub max_file_bytes: u64,
    pub supports_outline: bool,
    pub supports_tables: bool,
    pub supports_temporal_search: bool,
    pub supports_ocr: bool,
    #[serde(default)]
    pub backends: Option<RemoteBackendHealth>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbJobDto {
    pub job: RemoteJobView,
    pub document_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbRetryJobResponse {
    pub job_id: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct KbContentQuery {
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub page_start: Option<i32>,
    #[serde(default)]
    pub page_end: Option<i32>,
    #[serde(default)]
    pub chunk_start: Option<i32>,
    #[serde(default)]
    pub chunk_end: Option<i32>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub max_chars: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbTablesResponse {
    pub tables: Vec<RemoteTableDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbTableQueryRequest {
    pub query: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbSearchRequest {
    pub query: String,
    #[serde(default)]
    pub kb_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub as_of: Option<String>,
    #[serde(default)]
    pub include_history: Option<bool>,
    #[serde(default)]
    pub max_per_document: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbSearchResponse {
    pub hits: Vec<ChatCitationDto>,
    #[serde(default)]
    pub confidence: Option<RemoteConfidenceDto>,
    #[serde(default)]
    pub degrades: Vec<Value>,
    #[serde(default)]
    pub multi_version_warning: Vec<RemoteMultiVersionWarningDto>,
    #[serde(default)]
    pub tables: Vec<RemoteTableRefDto>,
    #[serde(default = "default_local_backend")]
    pub backend: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct McpServerDto {
    pub id: Uuid,
    pub name: String,
    pub endpoint_url: String,
    pub credential_mode: String,
    pub is_enabled: bool,
    pub tools: Vec<McpToolDto>,
    pub created_at: String,
    #[serde(default)]
    pub owned_by_me: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct McpToolDto {
    pub id: Uuid,
    pub tool_name: String,
    pub description: String,
    pub schema_sha256: String,
    #[serde(default)]
    pub input_schema: Value,
    pub pinned_params: Value,
    pub is_delegated_enabled: bool,
    /// Per-action approval policy: `automatic`, `ask` (default), or `disabled`.
    pub approval_policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct McpServersPage {
    pub data: Vec<McpServerDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateMcpServerRequest {
    pub name: String,
    pub endpoint_url: String,
    pub credential_mode: String,
    #[serde(default)]
    pub tools: Option<Vec<CreateMcpToolInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateMcpToolInput {
    pub tool_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub pinned_params: Option<Value>,
    #[serde(default)]
    pub is_delegated_enabled: Option<bool>,
    /// Defaults to `ask`; validated against the `mcp_tools.approval_policy` CHECK constraint.
    #[serde(default)]
    pub approval_policy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdateMcpServerRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub is_enabled: Option<bool>,
    #[serde(default)]
    pub tool_updates: Option<Vec<UpdateMcpToolInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdateMcpToolInput {
    pub tool_id: Uuid,
    #[serde(default)]
    pub is_delegated_enabled: Option<bool>,
    #[serde(default)]
    pub approval_policy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct McpApprovalsPage {
    pub data: Vec<McpApprovalDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct McpApprovalDto {
    pub approval_id: Uuid,
    pub server_id: Uuid,
    pub tool_name: String,
    pub resource_version: i32,
    pub expires_at_unix: i64,
    pub consumed_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelineDto {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub steps: Vec<PipelineStepDto>,
    pub version: i32,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub owned_by_me: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelinesPage {
    pub data: Vec<PipelineDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreatePipelineRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub steps: Vec<PipelineStepDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelineStepDto {
    #[serde(default)]
    pub index: Option<u8>,
    pub name: String,
    pub tool_name: String,
    #[serde(default)]
    pub requires_approval: Option<bool>,
    #[serde(default)]
    pub schema_sha256: Option<String>,
    #[serde(default)]
    pub args_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RunPipelineRequest {
    #[serde(default)]
    pub approved_step_indices: Option<Vec<usize>>,
    #[serde(default)]
    pub input: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelineStepStateDto {
    pub index: u8,
    pub status: String,
    pub output: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelineRunDto {
    pub id: Uuid,
    pub pipeline_id: Uuid,
    pub status: String,
    pub step_states: Vec<PipelineStepStateDto>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ValidateDeckRequest {
    pub deck: DeckDocument,
    #[serde(default)]
    pub layout_report: Option<LayoutAuditReport>,
    /// When `true` and `layoutReport` is omitted, runs a real headless Chromium layout audit.
    #[serde(default)]
    pub audit_in_browser: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ValidateDeckResponse {
    pub valid: bool,
    pub deck_error: Option<Vec<DeckFieldError>>,
    pub layout_ok: bool,
    /// `"passed"`, `"failed"`, or `"not_run"` so an unmeasured deck never appears verified.
    pub layout_status: String,
    pub layout_violations: Vec<LayoutViolation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeckFieldError {
    pub field: String,
    pub code: String,
    pub message: String,
}
