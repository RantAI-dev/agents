//! Shared DTOs, tenant helpers, and SSE framing for the workspace vertical routes.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use agents_kernel::{ApiError, ErrorCode, FieldError, ProjectId, RunId, format_iso_utc};
use agents_memory::guard::MemoryScope;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::Response;
use chrono::{DateTime, Utc};
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::run_log::LiveReceiver;
use crate::routes_image_generation::dto::ImageProposalDto;

const MAX_PAGE_SIZE: i64 = 100;
const INCOGNITO_TTL_HOURS: i64 = 24;

pub(crate) const INCOGNITO_TTL: i64 = INCOGNITO_TTL_HOURS;

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectDto {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub owned_by_me: bool,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_manage_access: bool,
    #[serde(default)]
    pub use_account_memory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_unit_id: Option<Uuid>,
    #[serde(default)]
    pub file_count: i64,
    #[serde(default)]
    pub kb_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectPage {
    pub data: Vec<ProjectDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub org_unit_id: Option<Uuid>,
    #[serde(default)]
    pub use_account_memory: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateProjectRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub use_account_memory: Option<bool>,
    #[serde(default)]
    pub org_unit_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageQuery {
    pub limit: Option<i64>,
    pub cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatListQuery {
    pub limit: Option<i64>,
    pub cursor: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub q: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatSessionDto {
    pub id: Uuid,
    pub title: String,
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub agent_id: Option<Uuid>,
    /// `auto` when the router picks an agent per turn, `fixed` when one agent answers the whole
    /// chat (`docs/design/decision-engine.md` §3.4).
    pub routing_mode: String,
    pub is_incognito: bool,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPage {
    pub data: Vec<ChatSessionDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateChatRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub agent_id: Option<Uuid>,
    #[serde(default)]
    pub is_incognito: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateChatRequest {
    pub title: String,
}

pub use super::files::ChatAttachmentDto;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatMessageDto {
    /// For a Motion tool message, its id also identifies the proposal on this Prism.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_prism_id: Option<Uuid>,
    /// Set on the durable job tool message written by `insert_job_tool_message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_generation_job_id: Option<Uuid>,
    /// The proposal that approved the durable job tool message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_proposal_id: Option<Uuid>,
    /// Proposal-card data for a stored `generate_image` tool message. Only the chat owner
    /// receives it, following the message's existing access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_proposal: Option<ImageProposalDto>,
    pub id: Uuid,
    pub seq: i64,
    pub role: String,
    /// Empty for a retracted message: its text is never returned or replayed.
    pub content: String,
    #[serde(default)]
    pub citations: Vec<ChatCitationDto>,
    #[serde(default)]
    pub attachments: Vec<ChatAttachmentDto>,
    pub exclude_from_memory: bool,
    /// `active`, `retracted` or `superseded`. A retracted answer is a tombstone.
    pub status: String,
    /// The agent that produced this answer. On an Auto session it is what the router chose, not
    /// what the chat is bound to (§3.4). `null` for user rows and for answers with no agent.
    #[serde(default)]
    pub routed_agent_id: Option<Uuid>,
    /// That agent's published name, so history can say who answered.
    #[serde(default)]
    pub routed_agent_name: Option<String>,
    /// Which rule chose that agent: `named`, `sticky`, `decided` or `fallback`.
    #[serde(default)]
    pub route_step: Option<String>,
    /// The person stopped the turn this message ends: a partial answer, or a question that got none.
    #[serde(default)]
    pub is_stopped: bool,
    /// How an assistant answer ended: `completed`, `failed` or `truncated` (cut off at the model
    /// output limit), so a partial never reads as finished after a reload. `null` on user rows, on
    /// stopped and retracted answers, and on rows written before this was stored; `null` reads as
    /// `completed`. A stopped answer is told apart by `is_stopped`.
    #[serde(default)]
    pub finish_outcome: Option<String>,
    /// Artifact ordinals a tool loop closed synthetically between steps (drafts, not deliverables).
    #[serde(default)]
    pub prism_draft_ordinals: Vec<i32>,
    /// Whether the reader can say if this answer helped.
    #[serde(default)]
    pub can_score: bool,
    /// What the reader said about it.
    #[serde(default)]
    pub score: Option<super::answer_scores::AnswerScoreDto>,
    /// What a user turn asked for, so a reload or retry uses the same Prisms, design system and
    /// focused Prism. `null` on assistant rows and on rows written before it was stored.
    #[serde(default)]
    pub request_context: Option<RequestContextDto>,
    pub created_at: String,
}

/// One Prism named by a turn: attached for reference, or open beside the chat.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismRef {
    pub prism_id: Uuid,
    #[serde(default)]
    pub version: Option<i32>,
}

/// The public shape of a user turn's stored request context. The database row also keeps the
/// resolved design snapshot internally so a later manual save of a fence carries it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestContextDto {
    #[serde(default)]
    pub prism_intent: Option<PrismIntent>,
    #[serde(default)]
    pub prism_refs: Vec<PrismRef>,
    #[serde(default)]
    pub design_system_id: Option<Uuid>,
    #[serde(default)]
    pub focus_prism: Option<PrismRef>,
    /// Whether Prisms were enabled for this turn; `None` on legacy rows written before A4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prisms_enabled: Option<bool>,
}

/// One Prism shown to the model on a turn, with both the shown version and the physical head
/// observed when the prompt was built. Stored inside `chat_messages.request_context` (not exposed
/// on the wire) so manual saves retain the turn's exact conflict baseline.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredKnownPrism {
    pub prism_id: Uuid,
    #[serde(default)]
    pub shown_version: Option<i32>,
    #[serde(default)]
    pub head_version: Option<i32>,
}

/// The stored JSONB shape of a user turn's request context, including the design snapshot the
/// turn pinned (not exposed on the wire).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredRequestContext {
    #[serde(default)]
    pub prism_intent: Option<PrismIntent>,
    #[serde(default)]
    pub prism_refs: Vec<PrismRef>,
    #[serde(default)]
    pub design_system_id: Option<Uuid>,
    #[serde(default)]
    pub focus_prism: Option<PrismRef>,
    #[serde(default)]
    pub design_snapshot: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prisms_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_prisms: Option<Vec<StoredKnownPrism>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_selections: Option<Vec<crate::routes_assets::dto::AssetSelection>>,
}

impl StoredRequestContext {
    #[must_use]
    pub fn public(&self) -> RequestContextDto {
        RequestContextDto {
            prism_intent: self.prism_intent.clone(),
            prism_refs: self.prism_refs.clone(),
            design_system_id: self.design_system_id,
            focus_prism: self.focus_prism.clone(),
            prisms_enabled: self.prisms_enabled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatCitationDto {
    pub index: u32,
    pub doc_id: Uuid,
    pub kb_id: Uuid,
    pub title: String,
    pub filename: String,
    pub snippet: String,
    pub page: i32,
    pub score: f64,
    /// Durable `kb_evidence_items` receipt for this citation. `None` when the citation came from a
    /// path that does not persist evidence, so an unverifiable quote never looks verified.
    #[serde(default)]
    pub evidence_id: Option<Uuid>,
    /// Whether the reader may open this source now. Worked out for every response and never taken
    /// from what is stored. When `false`, `title`, `filename` and `snippet` are empty, `evidenceId`
    /// is `null` and `score` is 0; `index` still matches the marker in the answer.
    #[serde(default = "source_available")]
    pub available: bool,
}

fn source_available() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatDetailDto {
    pub session: ChatSessionDto,
    pub messages: Vec<ChatMessageDto>,
    /// The turn still being answered. Neither its question nor its answer is in `messages` yet:
    /// follow `GET /v1/chats/{id}/runs/{runId}/stream` from the start to get both.
    #[serde(default)]
    pub active_run_id: Option<Uuid>,
}

/// What this turn asks for in Prisms, when the person says so outright instead of leaving
/// the model to guess from the chat text: a new Prism, or an edit of one version of an
/// existing Prism.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PrismIntent {
    Create(PrismCreateIntent),
    Edit(PrismEditIntent),
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismCreateIntent {
    /// The suggested kind. A format the person names in their text wins over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<agents_prism::PrismKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismEditIntent {
    pub prism_id: Uuid,
    pub version: i32,
    /// The person chose to restore an older version over the current head.
    #[serde(default)]
    pub restore: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PostMessageRequest {
    #[serde(default)]
    pub content: String,
    /// A UUID v7 the client makes, so it can stop or rejoin this run before the first byte of the
    /// answer arrives. It names one attempt: repeating it in the same chat is answered with 409 and
    /// asks nothing. Without it the server makes one; either way `x-run-id` carries it.
    #[serde(default)]
    pub run_id: Option<Uuid>,
    #[serde(default)]
    pub model: Option<String>,
    /// Built-in default chat mode (`just-chat` or `knowledge-chat`), orthogonal to the LLM model.
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub agent_id: Option<Uuid>,
    #[serde(default)]
    pub kb_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub design_system_id: Option<Uuid>,
    /// Re-pin the design system snapshot on the next saved version even when the same design
    /// system id is repeated.
    #[serde(default)]
    pub refresh_design: bool,
    #[serde(default)]
    pub prism_ids: Option<Vec<Uuid>>,
    /// The attached Prisms, optionally at a chosen version; a superset of `prismIds`.
    #[serde(default)]
    pub prism_refs: Option<Vec<PrismRef>>,
    /// The Prism open beside the chat: an ordinary follow-up uses it instead of the most recently
    /// touched bound Prism.
    #[serde(default)]
    pub focus_prism: Option<PrismRef>,
    /// Retry this earlier user message: use its stored content and request context instead of
    /// anything else in the body, except the model and run id.
    #[serde(default)]
    pub retry_of: Option<Uuid>,
    /// An explicit creation or edit intent for this turn (B2b). Absent, the turn follows
    /// the chat's bound Prisms and the person's Prism setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prism_intent: Option<PrismIntent>,
    #[serde(default)]
    pub tool_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub attachment_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub asset_selections: Option<Vec<crate::routes_assets::dto::AssetSelection>>,
    #[serde(default)]
    pub use_memory: Option<bool>,
    /// `auto` opts a brand-new chat into per-turn routing; `fixed` is today's single-agent chat.
    /// Only the first message of an empty session can set it (§3.4).
    #[serde(default)]
    pub routing: Option<String>,
    /// Internal override restored from `StoredRequestContext.prisms_enabled` on `retryOf`.
    #[serde(skip)]
    pub(crate) prisms_enabled_override: Option<bool>,
}

/// How a run stands after a cancel.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CancelRunResponse {
    pub id: Uuid,
    /// `cancelled`, or the end the run had reached before: `completed` or `failed`.
    pub status: String,
}

/// Body of `POST /v1/chats/{id}/pin-agent`: the "switch" beside an answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PinAgentRequest {
    pub agent_id: Uuid,
    /// True only when the switch is on the newest reply: records a routing correction when the
    /// server-side conditions hold (F3). Absent or false records nothing.
    #[serde(default)]
    pub corrects_latest: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryDto {
    pub id: Uuid,
    pub project_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub section: agents_memory::MemorySection,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub source: String,
    pub content: String,
    pub pinned: bool,
    pub is_sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_chat_id: Option<Uuid>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryPage {
    pub data: Vec<MemoryDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryQuery {
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub section: Option<agents_memory::MemorySection>,
    /// When true (with `projectId` omitted), returns general memories plus cards belonging to
    /// every project the caller is currently authorized to access (for the Settings Projects view).
    #[serde(default)]
    pub include_all_projects: Option<bool>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateMemoryRequest {
    pub content: String,
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub section: Option<agents_memory::MemorySection>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchMemoryRequest {
    #[serde(default)]
    pub section: Option<agents_memory::MemorySection>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryCommandRequest {
    pub instruction: String,
    #[serde(default)]
    pub project_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryCommandChangeDto {
    /// `"created"`, `"updated"`, or `"deleted"`.
    pub action: String,
    pub id: Uuid,
    pub section: agents_memory::MemorySection,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryCommandResponse {
    pub summary: String,
    pub changes: Vec<MemoryCommandChangeDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonalizationDto {
    pub display_role: String,
    pub style_preferences: String,
    pub memory_enabled: bool,
    pub memory_paused: bool,
    pub reference_past_chats_enabled: bool,
    pub sensitive_topics_enabled: bool,
    pub nickname: String,
    pub work_type: String,
    pub preferences_json: serde_json::Value,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchPersonalizationRequest {
    #[serde(default)]
    pub display_role: Option<String>,
    #[serde(default)]
    pub style_preferences: Option<String>,
    #[serde(default)]
    pub memory_enabled: Option<bool>,
    #[serde(default)]
    pub memory_paused: Option<bool>,
    #[serde(default)]
    pub reference_past_chats_enabled: Option<bool>,
    #[serde(default)]
    pub sensitive_topics_enabled: Option<bool>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub work_type: Option<String>,
    #[serde(default)]
    pub preferences_json: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) type ApiResult = Result<Response, ApiError>;
pub(crate) type ChatRow = (
    Uuid,
    String,
    Option<Uuid>,
    Option<Uuid>,
    bool,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
    DateTime<Utc>,
    String,
);

pub(crate) fn invalid_field(field: &str, code: &'static str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

pub(crate) fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

/// Tri-state patch fields: outer `None` is "absent" (keep the stored value), `Some(None)` is an
/// explicit `null` (reset/clear), `Some(Some(value))` is "set". Pair with `#[serde(default)]`.
pub(crate) mod double_option {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

pub(crate) fn page_limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(MAX_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE)
}

pub(crate) fn next_cursor<T>(rows: &[T], id_of: impl Fn(&T) -> Uuid, limit: i64) -> Option<Uuid> {
    if i64::try_from(rows.len()).unwrap_or(0) == limit {
        rows.last().map(id_of)
    } else {
        None
    }
}

pub(crate) fn chat_dto(row: ChatRow) -> ChatSessionDto {
    ChatSessionDto {
        id: row.0,
        title: row.1,
        project_id: row.2,
        agent_id: row.3,
        is_incognito: row.4,
        expires_at: row.5.map(format_iso_utc),
        created_at: format_iso_utc(row.6),
        updated_at: format_iso_utc(row.7),
        routing_mode: row.8,
    }
}

pub(crate) fn memory_scope(project_id: Option<Uuid>) -> MemoryScope {
    project_id.map_or(MemoryScope::UserGeneral, |id| {
        MemoryScope::ProjectSiloed(ProjectId::from_uuid(id))
    })
}

pub(crate) fn envelope_for(run_id: RunId, seq: u64, kind: StreamEventKind) -> StreamEventEnvelope {
    StreamEventEnvelope {
        cursor: format!("{run_id}:{seq}"),
        seq,
        kind,
    }
}

pub(crate) fn event_name(kind: &StreamEventKind) -> &'static str {
    match kind {
        StreamEventKind::MessageDelta { .. } => "delta",
        StreamEventKind::Citations { .. } => "citations",
        StreamEventKind::RunCompleted { .. } => "done",
        StreamEventKind::RunCancelled { .. } => "cancelled",
        StreamEventKind::RunFailed { .. } => "failed",
        StreamEventKind::RunTruncated { .. } => "truncated",
        StreamEventKind::RunStarted { .. } => "start",
        StreamEventKind::ToolCallStarted { .. } => "tool_call",
        StreamEventKind::ToolResult { .. } => "tool_result",
        StreamEventKind::Heartbeat => "heartbeat",
        StreamEventKind::Retract { .. } => "retract",
        StreamEventKind::Redact { .. } => "redact",
        StreamEventKind::Route { .. } => "route",
    }
}

/// Canonical SSE frame: cursors only on data frames, so a reconnect's `Last-Event-ID` is always
/// an issued `{run_id}:{seq}` cursor.
pub(crate) fn frame(envelope: &StreamEventEnvelope) -> String {
    let data = serde_json::to_string(&envelope.kind).unwrap_or_else(|_| "{}".to_owned());
    let event = event_name(&envelope.kind);
    if matches!(event, "done" | "cancelled" | "truncated") {
        format!("event: {event}\ndata: {data}\n\n")
    } else {
        format!("id: {}\nevent: {event}\ndata: {data}\n\n", envelope.cursor)
    }
}

/// A zero-dependency adapter from a run's live channel to the `Stream` trait expected by
/// `Body::from_stream`, so each SSE frame reaches the wire as soon as it is produced.
pub(crate) struct SseStream {
    rx: LiveReceiver,
}

impl SseStream {
    pub(crate) fn new(rx: LiveReceiver) -> Self {
        Self { rx }
    }
}

impl Stream for SseStream {
    type Item = Result<String, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

/// Builds a live SSE response; headers (including `x-run-id`) are set before any body byte exists.
pub(crate) fn sse_stream_response(rx: LiveReceiver, run_id: RunId) -> Response {
    let mut res = Response::new(Body::from_stream(SseStream::new(rx)));
    set_sse_headers(res.headers_mut(), run_id);
    res
}

fn set_sse_headers(headers: &mut axum::http::HeaderMap, run_id: RunId) {
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    if let Ok(value) = HeaderValue::from_str(&run_id.to_string()) {
        headers.insert(HeaderName::from_static("x-run-id"), value);
    }
}
