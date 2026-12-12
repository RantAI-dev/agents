//! Shared DTOs, tenant helpers, and SSE framing for the workspace vertical routes.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use agents_kernel::{ApiError, ErrorCode, ProjectId, RunId, format_iso_utc};
use agents_memory::guard::MemoryScope;
use agents_runtime::stream::{
    DEFAULT_DISCONNECT_GRACE_SECS, InMemoryStreamLog, ReplayError, StreamEventEnvelope,
    StreamEventKind,
};
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::Response;
use chrono::{DateTime, Utc};
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use utoipa::ToSchema;
use uuid::Uuid;

const MAX_PAGE_SIZE: i64 = 100;
const INCOGNITO_TTL_HOURS: i64 = 24;
const STREAM_WINDOW: usize = 512;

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
    pub created_at: String,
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
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatDetailDto {
    pub session: ChatSessionDto,
    pub messages: Vec<ChatMessageDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PostMessageRequest {
    pub content: String,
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
    #[serde(default)]
    pub prism_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub tool_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub attachment_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub use_memory: Option<bool>,
    /// `auto` opts a brand-new chat into per-turn routing; `fixed` is today's single-agent chat.
    /// Only the first message of an empty session can set it (§3.4).
    #[serde(default)]
    pub routing: Option<String>,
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

/// Process-local stand-in for the Redis Stream writer (`XADD run:{id} MAXLEN`), using the
/// runtime's durable `{run_id}:{seq}` envelopes and disconnect-grace replay semantics.
static RUN_STREAMS: OnceLock<Mutex<InMemoryStreamLog>> = OnceLock::new();

fn stream_log() -> &'static Mutex<InMemoryStreamLog> {
    RUN_STREAMS.get_or_init(|| {
        Mutex::new(InMemoryStreamLog::new(
            STREAM_WINDOW,
            Duration::from_secs(DEFAULT_DISCONNECT_GRACE_SECS),
        ))
    })
}

pub(crate) fn append_stream(run_id: RunId, kind: StreamEventKind) -> StreamEventEnvelope {
    let mut log = stream_log()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    log.append(run_id, kind)
}

/// Builds the same durable envelope without touching the process-local log. Used by the Redis
/// path so a fresh pod's replay provably depends only on the shared stream store.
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
        StreamEventKind::RunCompleted => "done",
        StreamEventKind::RunFailed { .. } => "failed",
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
    if event == "done" {
        format!("event: {event}\ndata: {data}\n\n")
    } else {
        format!("id: {}\nevent: {event}\ndata: {data}\n\n", envelope.cursor)
    }
}

pub(crate) fn sse_response(body: String, run_id: RunId) -> Response {
    let mut res = Response::new(Body::from(body));
    set_sse_headers(res.headers_mut(), run_id);
    res
}

/// A zero-dependency adapter from `mpsc::Receiver` to the `Stream` trait expected by
/// `Body::from_stream`, so each SSE frame reaches the wire as soon as it is produced.
pub(crate) struct SseStream {
    rx: mpsc::Receiver<Result<String, Infallible>>,
}

impl SseStream {
    pub(crate) fn new(rx: mpsc::Receiver<Result<String, Infallible>>) -> Self {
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
pub(crate) fn sse_stream_response(
    rx: mpsc::Receiver<Result<String, Infallible>>,
    run_id: RunId,
) -> Response {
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

/// Replays every frame after the caller's exclusive cursor. Unknown/gap cursors are caller errors;
/// the run's ownership is checked by the HTTP handler before this is called.
pub(crate) fn replay_stream(cursor: &str) -> Result<Vec<StreamEventEnvelope>, ReplayError> {
    let log = stream_log()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match log.replay_after(cursor)? {
        agents_runtime::stream::ReplayResult::Events(events) => Ok(events),
        agents_runtime::stream::ReplayResult::Gap(gap) => {
            Err(ReplayError::CursorNotFound(gap.requested))
        }
    }
}
