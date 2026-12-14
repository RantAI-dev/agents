//! Strict camelCase request and response types for Phase 4 routes.

use agents_kb::{
    KbConfigProblem, RemoteBackendHealth, RemoteConfidenceDto, RemoteJobView,
    RemoteMultiVersionWarningDto, RemoteTableDto, RemoteTableRefDto,
};
use agents_sandbox::{DeckDocument, LayoutAuditReport, LayoutViolation};
use chrono::{DateTime, Utc};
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
    /// Lowercase hex SHA-256 of `content_text`; `None` for documents indexed before Wave 2.
    #[serde(default)]
    pub content_sha256: Option<String>,
    /// Set when another document in the same KB already had this exact content. The document is
    /// still created — the flag tells the client it did not add new information.
    #[serde(default)]
    pub duplicate_of_doc_id: Option<Uuid>,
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
    /// `false` while there is a `configProblem`, however well the service itself is.
    pub healthy: bool,
    /// What an operator has to repair. `null` also when the service could not be asked.
    #[serde(default)]
    pub config_problem: Option<KbConfigProblem>,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KbContentQuery {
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
pub(crate) struct McpServerDto {
    pub id: Uuid,
    pub name: String,
    pub endpoint_url: String,
    pub credential_mode: String,
    pub is_enabled: bool,
    pub tools: Vec<McpToolDto>,
    pub created_at: String,
    #[serde(default)]
    pub owned_by_me: bool,
    #[serde(default)]
    pub security_revision: i64,
    #[serde(default)]
    pub catalog_generation: i64,
    #[serde(default)]
    pub last_sync_at: Option<String>,
    #[serde(default)]
    pub last_sync_status: Option<String>,
    #[serde(default)]
    pub last_sync_error: Option<String>,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_manage_access: bool,
    /// Set when the server was created from a built-in catalog entry.
    #[serde(default)]
    pub catalog_id: Option<String>,
    /// Workspace-level integration (built-in catalog app or `tenant_service` server). Its
    /// configuration is tenant-admin-only; every member may still connect and use it.
    #[serde(default)]
    pub is_global: bool,
    /// Built-in usage guidance for the LLM, editable by a tenant admin.
    #[serde(default)]
    pub skill_md: String,
    /// `true` when this caller may change the server's configuration: a tenant admin, or the
    /// owner/manager of a non-global (personal or individually shared) server.
    #[serde(default)]
    pub can_admin_server: bool,
    /// The caller's own activation switch, independent of the workspace-wide `is_enabled`.
    #[serde(default = "default_user_enabled")]
    pub user_enabled: bool,
    /// Tools the caller personally switched off. Never changes what anyone else can run.
    #[serde(default)]
    pub user_disabled_tool_ids: Vec<Uuid>,
}

fn default_user_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpToolDto {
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
    /// The hash a human actually approved; drift never moves this without `approveObservedSchema`.
    pub approved_schema_sha256: String,
    /// The hash most recently observed from the upstream server.
    pub observed_schema_sha256: String,
    /// `active`, `drift`, or `removed`.
    pub catalog_state: String,
    pub last_seen_generation: i64,
    /// Upstream `annotations` verbatim. Untrusted evidence for an admin, never an authorization
    /// input: `readOnlyHint` alone cannot widen what the write floor allows.
    #[serde(default)]
    pub annotations: Value,
    /// The schema the upstream last served, kept even while the approved pin stays frozen.
    #[serde(default)]
    pub observed_input_schema: Option<Value>,
    /// `read_only`, `write`, `destructive`, or `unknown` (the fail-safe default).
    #[serde(default = "default_capability_classification")]
    pub capability_classification: String,
}

fn default_capability_classification() -> String {
    "unknown".to_owned()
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
    /// Built-in LLM guidance for this integration. Capped so prompt size stays an availability
    /// control rather than an admin footgun.
    #[serde(default)]
    pub skill_md: Option<String>,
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
    /// Pinned MCP target. When set, the step resolves that exact authorized tool instead of an
    /// ambiguous `mcp:<name>` lookup, so a same-named tool on another server can never be reached.
    #[serde(default)]
    pub server_id: Option<Uuid>,
    #[serde(default)]
    pub tool_id: Option<Uuid>,
    /// Step-level KB narrowing. Intersected with the caller's authorized KBs and the run scope;
    /// it can only ever narrow, never widen. An explicitly empty list restricts the step to zero
    /// KBs (it never means "unrestricted"), matching the run-level `kbScopeIds` semantics.
    #[serde(default)]
    pub kb_ids: Option<Vec<Uuid>>,
    /// Typed template mapping that builds this step's arguments from `{{input}}`, `{{prev}}` and
    /// `{{steps.<index>.<path>}}` placeholders. Evaluated by `pipeline_mapping`.
    #[serde(default)]
    pub input_mapping: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdatePipelineRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub steps: Option<Vec<PipelineStepDto>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RunPipelineRequest {
    #[serde(default)]
    pub approved_step_indices: Option<Vec<usize>>,
    /// The run's initial input. Any JSON value: a string is passed through verbatim, and an object
    /// or array can be addressed from a step's `inputMapping` (`{{input.field}}`) with its types
    /// preserved.
    #[serde(default)]
    pub input: Option<Value>,
    /// Collapses repeated starts into one run for the same (pipeline, actor, key).
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Per-run KB narrowing, intersected with the caller's authorized KBs. `[]` restricts the run
    /// to zero KBs; omitting the field leaves the run unrestricted. The distinction is persisted
    /// (`pipelineRuns.kbScopeMode`) so a resume can never widen an empty scope.
    #[serde(default)]
    pub kb_scope_ids: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ResumePipelineRunRequest {
    /// Steps whose pipeline-native approval gate (no `mcp_invocations` row) is now satisfied.
    #[serde(default)]
    pub approved_step_indices: Option<Vec<usize>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelineStepStateDto {
    pub index: u8,
    pub status: String,
    /// Step output. `null` on a same-tenant view of another user's run: outputs are runner-scoped,
    /// because a step may have used that runner's personal MCP credentials or private KBs.
    pub output: Option<Value>,
    /// `mcp_invocations` row the step paused on, so a resume can inspect the human decision.
    #[serde(default)]
    pub invocation_id: Option<Uuid>,
    #[serde(default)]
    pub attempt: Option<i32>,
    /// Step error. Runner-scoped for the same reason as `output`.
    #[serde(default)]
    pub error: Option<String>,
    /// `true` when the runner's own `output` is left out because the step was made from a source
    /// they can no longer read; absent otherwise.
    // Absent and not null, because this type is also what `pipeline_runs.step_states_json` holds,
    // and a server from before this field refuses a row that names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_withheld: Option<bool>,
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
    #[serde(default)]
    pub pipeline_version: Option<i32>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub error_summary: Option<String>,
    /// `true` when this response was projected for a viewer other than the run's runner, so
    /// outputs, step errors, invocation handles and the idempotency key were withheld. `null`
    /// (absent) for the runner and for the responses returned by start/resume/cancel.
    #[serde(default)]
    pub outputs_redacted: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PipelineRunsPage {
    pub data: Vec<PipelineRunDto>,
    pub next_cursor: Option<Uuid>,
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

// =============================================================================
// Wave 2 — verifiable evidence, version timeline, diagnostics
// =============================================================================

/// One citation receipt plus the context needed to verify it without trusting the cache.
///
/// `pageText` is re-derived from the live document at read time, so a caller who lost the KB grant
/// or the document ACL cannot read a quote out of a stored evidence row.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct EvidenceDetailDto {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub doc_id: Uuid,
    pub kind: String,
    pub title: String,
    pub filename: String,
    pub page_number: i32,
    #[serde(default)]
    pub section_id: Option<String>,
    pub quote: String,
    #[serde(default)]
    pub table_receipt: Option<Value>,
    pub score: f64,
    #[serde(default)]
    pub doc_version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
    /// `"missing"` when the document behind the receipt no longer exists.
    pub document_status: String,
    #[serde(default)]
    pub page_text: Option<String>,
    #[serde(default)]
    pub page_count: Option<i32>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDocumentVersionDto {
    pub doc_id: Uuid,
    pub title: String,
    pub filename: String,
    #[serde(default)]
    pub doc_version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
    pub status: String,
    pub page_count: i32,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDocumentVersionsResponse {
    #[serde(default)]
    pub doc_key: Option<String>,
    pub versions: Vec<KbDocumentVersionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbDiagnosticsDto {
    pub kb_id: Uuid,
    pub backend_kind: String,
    pub total_documents: i64,
    pub ready_documents: i64,
    pub indexing_documents: i64,
    pub failed_documents: i64,
    /// Documents whose `content_sha256` is shared with at least one sibling in the same KB.
    pub duplicate_documents: i64,
    pub pending_outbox_deletions: i64,
    pub connectors_count: i64,
    pub max_file_bytes: u64,
    pub max_pages: i32,
    #[serde(default)]
    pub last_ingest_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbReconcileResponse {
    pub processed: i64,
    pub succeeded: i64,
    pub remaining: i64,
}

// =============================================================================
// Wave 3 — enterprise corpus connectors and idempotent sync
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbConnectorRow {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub kind: String,
    pub name: String,
    pub config_json: Value,
    #[serde(default)]
    pub schedule_cron: Option<String>,
    pub status: String,
    #[serde(default)]
    pub last_sync_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbConnectorDto {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub kind: String,
    pub name: String,
    /// Host of the configured `url`. The configuration itself is write-only: it can hold secrets.
    #[serde(default)]
    pub source_host: Option<String>,
    #[serde(default)]
    pub schedule_cron: Option<String>,
    pub status: String,
    #[serde(default)]
    pub last_sync_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbConnectorsResponse {
    pub data: Vec<KbConnectorDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateKbConnectorRequest {
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub config_json: Option<Value>,
    #[serde(default)]
    pub schedule_cron: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SyncItemInput {
    pub title: String,
    #[serde(default)]
    pub filename: Option<String>,
    pub content_text: String,
    #[serde(default)]
    pub doc_key: Option<String>,
    #[serde(default)]
    pub doc_version: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TriggerKbSyncRequest {
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub items: Option<Vec<SyncItemInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbSyncRunRow {
    pub id: Uuid,
    pub connector_id: Uuid,
    pub kb_id: Uuid,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub status: String,
    pub items_total: i32,
    pub items_indexed: i32,
    pub items_deduped: i32,
    pub items_failed: i32,
    #[serde(default)]
    pub error_summary: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbSyncRunDto {
    pub id: Uuid,
    pub connector_id: Uuid,
    pub kb_id: Uuid,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub status: String,
    pub items_total: i32,
    pub items_indexed: i32,
    pub items_deduped: i32,
    pub items_failed: i32,
    #[serde(default)]
    pub error_summary: Option<String>,
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KbSyncRunsResponse {
    pub data: Vec<KbSyncRunDto>,
}
