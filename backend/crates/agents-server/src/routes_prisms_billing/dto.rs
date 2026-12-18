//! Wire DTOs for the P2-C routes. Every struct is camelCase and strict.

use agents_billing::plans::PlanTier;
use agents_kernel::Money;
use agents_prism::patching::RidPatchOp;
use agents_prism::{ManifestFileEntry, PrismKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

/// Serde default for a flag that is on unless an agent's owner turns it off.
pub(crate) const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListQuery {
    pub cursor: Option<Uuid>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismListQuery {
    pub cursor: Option<Uuid>,
    pub limit: Option<i64>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismDto {
    pub id: Uuid,
    pub kind: String,
    pub title: String,
    pub latest_version: i32,
    /// The newest publishable version (passed check, unchecked source kind, or a person's own
    /// save); `null` when no version qualifies.
    #[serde(default)]
    pub published_version: Option<i32>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_system_id: Option<Uuid>,
    #[serde(default)]
    pub owned_by_me: bool,
    /// Same value as `publishedVersion`, kept for clients written before the rename.
    #[serde(default)]
    pub current_version: Option<i32>,
    /// Build-check state of the published version (`pending`, `checking`, `ok`, `invalid`,
    /// `unavailable`, `unchecked`); `unchecked` only for legacy rows and unchecked kinds.
    #[serde(default)]
    pub validation_status: String,
    /// Short build-check diagnostics for the current version; empty when it passed.
    #[serde(default)]
    pub validation_diagnostics: Vec<String>,
    /// Repair outcome for the current version of an answer artifact (`first_pass`, `repaired`,
    /// `failed`); `null` when no repair was attempted or needed.
    #[serde(default)]
    pub repair_status: Option<String>,
}

/// Trustworthy saved-build identity of one Motion version, resolved server-side. A non-ready or
/// unverifiable saved build stays explicit unavailable and never names the running engine.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionVersionIdentityDto {
    pub version: i32,
    pub state: String,
    pub engine_fingerprint: Option<String>,
    pub font_manifest_hash: Option<String>,
    pub source_sha256: String,
    pub media_manifest_sha256: Option<String>,
    pub design_revision: String,
    pub build_key: Option<String>,
    pub poster_sha256: Option<String>,
    pub proof_available: bool,
    pub legacy_recovered: bool,
    pub error_code: Option<String>,
}

impl From<agents_worker::motion::MotionVersionIdentity> for MotionVersionIdentityDto {
    fn from(value: agents_worker::motion::MotionVersionIdentity) -> Self {
        Self {
            version: value.version,
            state: value.state,
            engine_fingerprint: value.engine_fingerprint,
            font_manifest_hash: value.font_manifest_hash,
            source_sha256: value.source_sha256,
            media_manifest_sha256: value.media_manifest_sha256,
            design_revision: value.design_revision,
            build_key: value.build_key,
            poster_sha256: value.poster_sha256,
            proof_available: value.proof_available,
            legacy_recovered: value.legacy_recovered,
            error_code: value.error_code,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismVersionDto {
    pub id: Uuid,
    pub version: i32,
    pub manifest_object_key: String,
    pub content_sha256: String,
    pub body_content: String,
    pub created_at: String,
    /// Entry file stored for this version; `null` on rows written before it was recorded.
    #[serde(default)]
    pub entry_file: Option<String>,
    /// Script runtime stored for this version (`python`, `javascript`, `typescript`); `null`
    /// for non-code kinds and on rows written before it was recorded.
    #[serde(default)]
    pub language: Option<String>,
    /// Build-check state of this version (`pending`, `checking`, `ok`, `invalid`, `unavailable`,
    /// `unchecked`); rows from before validation existed read as `unchecked`.
    #[serde(default)]
    pub validation_status: String,
    /// Short build-check diagnostics; empty when the version passed or was not checked.
    #[serde(default)]
    pub validation_diagnostics: Vec<String>,
    /// Repair outcome recorded for this version (`first_pass`, `repaired`, `failed`).
    #[serde(default)]
    pub repair_status: Option<String>,
    /// This version's resolved theme as `--ds-*` names and values, so a viewer outside the
    /// app (the web SVG viewer) can paint `var(--ds-*)` references with the pinned palette.
    #[serde(default)]
    pub resolved_theme: std::collections::BTreeMap<String, String>,
    /// The model that wrote this version, when an AI did; an AI edit of it asks for the same one.
    #[serde(default)]
    pub model: Option<String>,
    /// Motion transition lineage from the previous version: per-shot frame maps, declared
    /// `setShotDuration` retimes and deleted-shot tombstones. `null` for non-Motion kinds, the first
    /// version, historical rows and versions whose transition could not be recorded.
    #[serde(default)]
    pub lineage: Option<serde_json::Value>,
    /// Saved-build identity for Motion versions; absent for other kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_identity: Option<MotionVersionIdentityDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismDetailDto {
    /// The viewer's most recently active saved conversation for this Prism.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<Uuid>,
    pub prism: PrismDto,
    pub versions: Vec<PrismVersionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismsPage {
    pub data: Vec<PrismDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePrismRequest {
    pub kind: PrismKind,
    pub title: String,
    pub entry_file: String,
    pub files: Vec<ManifestFileEntry>,
    #[serde(default)]
    pub body_content: Option<String>,
    #[serde(default)]
    pub design_system_id: Option<Uuid>,
    /// Script runtime for a `code` Prism; omitted derives it from the entry file extension.
    #[serde(default)]
    pub language: Option<agents_sandbox::CodeLanguage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePrismVersionRequest {
    pub entry_file: Option<String>,
    pub files: Option<Vec<ManifestFileEntry>>,
    pub base_html: Option<String>,
    pub patch: Option<Vec<RidPatchOp>>,
    #[serde(default)]
    pub body_content: Option<String>,
    /// Optimistic lock: if provided and != current `latest_version`, server returns `409 Conflict`.
    #[serde(default)]
    pub expected_base_version: Option<i32>,
    #[serde(default)]
    pub design_system_id: Option<Uuid>,
    /// Re-resolve the design snapshot even when the same design system is repeated.
    #[serde(default)]
    pub refresh_design: bool,
    /// Script runtime for a `code` version; omitted inherits the base version's language.
    #[serde(default)]
    pub language: Option<agents_sandbox::CodeLanguage>,
    /// Who made this version: omitted is `person`; `ai` for Quick Edit and Fix with AI.
    #[serde(default)]
    pub origin: Option<PrismVersionOrigin>,
    /// The model that wrote this version when made by AI (e.g. Studio Quick Edit / Fix with AI).
    #[serde(default)]
    pub model: Option<String>,
    /// Direct Motion overrides through the §11.14 operation allowlist instead of a full body.
    #[serde(default)]
    pub operations: Option<Vec<serde_json::Value>>,
    /// Allowlist operations in `operations` that need explicit approval (`replaceApprovedAsset`,
    /// `setShotDuration`, `setParent`).
    #[serde(default)]
    pub approved_operations: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrismVersionOrigin {
    Person,
    Ai,
}

impl PrismVersionOrigin {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Ai => "ai",
        }
    }

    #[must_use]
    pub const fn saved_by_person(self) -> bool {
        matches!(self, Self::Person)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdatePrismRequest {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DuplicatePrismRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPrismBindingDto {
    pub slug: String,
    /// The binding key this chat versions by (same value as `slug` today): a tag id, or a
    /// message-scoped key for an unnamed tag, a repeated id in one answer, or a fence.
    pub binding_key: String,
    pub prism_id: Uuid,
    pub kind: String,
    pub latest_version: i32,
    pub latest_sha256: String,
    /// `saved` when this binding still names the Prism's head, `conflict` when the head has
    /// moved past what this chat last knew, `failed` when the Prism is gone.
    pub status: String,
    /// The published version shown for this Prism; `null` when it is gone or not ready.
    #[serde(default)]
    pub current_version: Option<i32>,
    /// Build-check state of the binding's version.
    #[serde(default)]
    pub validation_status: String,
    #[serde(default)]
    pub validation_diagnostics: Vec<String>,
    /// Repair outcome for the occurrence that last saved onto this binding.
    #[serde(default)]
    pub repair_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPrismOccurrenceDto {
    pub message_id: String,
    pub ordinal: i32,
    pub slug: String,
    /// The binding key that produced this occurrence (same value as `slug` today).
    pub binding_key: String,
    pub prism_id: Uuid,
    pub version: i32,
    pub content_sha256: String,
    /// `saved` for a stored occurrence on a live Prism, `failed` when its Prism is gone.
    pub status: String,
    /// `saved` when this occurrence stored a version, `conflict` when a turn lost to a newer head.
    #[serde(default)]
    pub outcome: String,
    /// The Prism head the answer was built on, when the server knew it.
    #[serde(default)]
    pub base_version: Option<i32>,
    /// Build-check state of the version this occurrence points at.
    #[serde(default)]
    pub validation_status: String,
    #[serde(default)]
    pub validation_diagnostics: Vec<String>,
    /// Repair outcome for this occurrence (`repairing`, `first_pass`, `repaired`, `failed`).
    #[serde(default)]
    pub repair_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPrismRegistryDto {
    pub bindings: Vec<ChatPrismBindingDto>,
    pub occurrences: Vec<ChatPrismOccurrenceDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FenceArtifactRequest {
    pub kind: PrismKind,
    #[serde(default)]
    pub language: Option<agents_sandbox::CodeLanguage>,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveChatPrismRequest {
    pub message_id: Uuid,
    pub ordinal: i32,
    /// Save on top of versions made elsewhere since this chat last knew the Prism.
    #[serde(default)]
    pub replace_newer: bool,
    /// With `replaceNewer`, the exact current Prism head a recorded conflict may overwrite.
    #[serde(default)]
    pub expected_version: Option<i32>,
    /// Save a cut-off answer that the turn deliberately left unsaved.
    #[serde(default)]
    pub keep_incomplete: bool,
    /// A code block the person opened as a Prism. Without it the server parses the stored
    /// message itself and never trusts a body from the client.
    #[serde(default)]
    pub fence: Option<FenceArtifactRequest>,
    /// Pin a design system explicitly instead of the originating turn's snapshot.
    #[serde(default)]
    pub design_system_id: Option<Uuid>,
    /// Re-resolve the design snapshot even when the same design system is repeated.
    #[serde(default)]
    pub refresh_design: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveChatPrismResponse {
    pub occurrence: ChatPrismOccurrenceDto,
    pub prism_id: Uuid,
    pub latest_version: i32,
    pub binding_key: String,
    pub kind: String,
    /// Build-check state of the saved version; a person's save is stored either way.
    #[serde(default)]
    pub validation_status: String,
    #[serde(default)]
    pub validation_diagnostics: Vec<String>,
    #[serde(default)]
    pub repair_status: Option<String>,
    /// The published version this Prism shows; `null` when not ready.
    #[serde(default)]
    pub current_version: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismGrantDto {
    pub principal_kind: String,
    pub principal_id: Uuid,
    pub access_level: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareDirectoryEntryDto {
    pub kind: String,
    pub id: Uuid,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareDirectoryResponse {
    pub data: Vec<ShareDirectoryEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismGrantsResponse {
    pub owner_user_id: Uuid,
    pub tenant_id: Uuid,
    pub data: Vec<PrismGrantDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpsertPrismGrantRequest {
    pub principal_kind: String,
    #[serde(default)]
    pub principal_id: Option<Uuid>,
    #[serde(default)]
    pub email: Option<String>,
    pub access_level: String,
    /// Version shown to an email invitee; omitted uses the version the gallery shows.
    #[serde(default)]
    pub version: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismCommentPlacementDto {
    pub version: i32,
    pub anchor: serde_json::Value,
    pub mapping_state: String,
    pub placement_revision: i32,
    pub provenance: serde_json::Value,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismCommentDto {
    pub id: Uuid,
    pub prism_id: Uuid,
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_user_id: Option<Uuid>,
    pub author_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_email: Option<String>,
    pub anchor_kind: String,
    pub anchor: serde_json::Value,
    pub body: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_in_version: Option<i32>,
    pub created_at: String,
    /// Revision of the thread root covering replies, edits, resolution, reopening and deletion.
    #[serde(default)]
    pub revision: i32,
    #[serde(default)]
    pub placements: Vec<PrismCommentPlacementDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismCommentsResponse {
    pub can_resolve: bool,
    pub data: Vec<PrismCommentDto>,
    #[serde(default)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismCommentsQuery {
    pub version: Option<i32>,
    pub cursor: Option<Uuid>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutPrismCommentPlacementRequest {
    #[serde(default)]
    pub anchor: Option<serde_json::Value>,
    #[serde(default)]
    pub expected_placement_revision: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePrismCommentRequest {
    pub body: String,
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub anchor_kind: Option<String>,
    #[serde(default)]
    pub anchor: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdatePrismCommentRequest {
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub resolved_in_version: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePublicLinkRequest {
    pub ttl_seconds: Option<i64>,
    /// Specific immutable version to share; defaults to the version the gallery shows.
    #[serde(default)]
    pub version: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicLinkResponse {
    pub token: String,
    pub url: String,
    pub version: i32,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunPrismCodeRequest {
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub language: Option<agents_sandbox::CodeLanguage>,
    /// Optional unsaved code buffer to execute (requires Edit access on the Prism).
    #[serde(default)]
    pub source_override: Option<String>,
    /// Optional caller-scoped session identifier (e.g. conversation or prism ID) to reuse a
    /// persistent CubeSandbox KVM microVM with auto-pause across turns.
    #[serde(default)]
    pub session_id: Option<String>,
    /// When true with `session_id`, destroys any existing microVM for that session and starts fresh.
    #[serde(default)]
    pub reset_session: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismRunOutputDto {
    pub file_id: Uuid,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub content_url: String,
}

/// A file the run produced that was not kept, with the reason why.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkippedOutputDto {
    pub filename: String,
    /// Stable snake_case reason (`too_large`, `too_many`, `unsupported_type`, `empty`,
    /// `hidden`, `unreadable`, `unsaved`).
    pub reason: String,
}

impl SkippedOutputDto {
    /// A file that came back from the run but could not be stored.
    pub(super) fn unsaved(filename: String) -> Self {
        Self {
            filename,
            reason: "unsaved".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunPrismCodeResponse {
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub language: String,
    pub stdout: String,
    pub stderr: String,
    pub outputs: Vec<PrismRunOutputDto>,
    /// True when an existing session microVM was reused or auto-resumed from pause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_reused: Option<bool>,
    /// Sandbox backend that executed this run (`"cubesandbox"` or `"docker"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Files the run produced that were not kept, each with its reason.
    #[serde(default)]
    pub skipped_outputs: Vec<SkippedOutputDto>,
    /// True when `outputs` is not everything the run produced.
    #[serde(default)]
    pub is_partial: bool,
    /// True when the run's event stream ended without a valid terminal event.
    #[serde(default)]
    pub is_incomplete: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Low,
    Medium,
    High,
}

impl RiskTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDto {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub intended_purpose: String,
    pub risk_tier: String,
    pub system_prompt: String,
    pub model_id: String,
    pub opening_questions: Vec<String>,
    /// Example prompts the router matches this agent on (`docs/design/decision-engine.md` §3.2).
    #[serde(default)]
    pub route_examples: Vec<String>,
    /// Whether Auto routing may pick this agent. Its owner may switch it off (§10 decision 7).
    #[serde(default = "default_true")]
    pub routable: bool,
    pub cite_sources: bool,
    pub only_from_sources: bool,
    pub memory_enabled: bool,
    pub answer_length: String,
    pub refused_topics: String,
    pub status: String,
    pub kb_ids: Vec<Uuid>,
    pub tool_ids: Vec<Uuid>,
    #[serde(default)]
    pub pipeline_ids: Vec<Uuid>,
    pub version: i32,
    #[serde(default)]
    pub published_version_id: Option<Uuid>,
    /// The model live chats run on; `modelId` is the draft's. `null` until first published.
    #[serde(default)]
    pub published_model_id: Option<String>,
    #[serde(default)]
    pub draft_revision: i32,
    #[serde(default)]
    pub has_unpublished_changes: bool,
    pub created_at: String,
    #[serde(default)]
    pub owned_by_me: bool,
    /// Whether this is a seeded default agent answering with RantAI's registry persona
    /// instead of stored text (§4): its live `systemPrompt` is empty or a legacy seed.
    /// "Reset to default" clears the edit through the normal update (`systemPrompt: ""`).
    #[serde(default)]
    pub uses_default_prompt: bool,
    /// `/v1/avatars/{avatarId}` for this agent, or `null` when none is set.
    #[serde(default)]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentVersionDto {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub version: i32,
    pub published_by: Uuid,
    pub published_by_name: String,
    pub change_summary: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub model_id: String,
    pub opening_questions: Vec<String>,
    #[serde(default)]
    pub route_examples: Vec<String>,
    pub cite_sources: bool,
    pub only_from_sources: bool,
    pub memory_enabled: bool,
    pub answer_length: String,
    pub refused_topics: String,
    pub kb_ids: Vec<Uuid>,
    pub tool_ids: Vec<Uuid>,
    #[serde(default)]
    pub pipeline_ids: Vec<Uuid>,
    pub is_live: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentVersionsResponse {
    pub data: Vec<AgentVersionDto>,
    pub published_version_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentsPage {
    pub data: Vec<AgentDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAgentRequest {
    pub name: String,
    pub description: Option<String>,
    pub intended_purpose: Option<String>,
    pub risk_tier: Option<RiskTier>,
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub opening_questions: Option<Vec<String>>,
    #[serde(default)]
    pub route_examples: Option<Vec<String>>,
    #[serde(default)]
    pub routable: Option<bool>,
    #[serde(default)]
    pub cite_sources: Option<bool>,
    #[serde(default)]
    pub only_from_sources: Option<bool>,
    #[serde(default)]
    pub memory_enabled: Option<bool>,
    #[serde(default)]
    pub answer_length: Option<String>,
    #[serde(default)]
    pub refused_topics: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub kb_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub tool_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub pipeline_ids: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RollbackAgentRequest {
    /// The `draftRevision` the caller saw. A newer saved draft answers 409 instead of being lost.
    #[serde(default)]
    pub expected_draft_revision: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateAgentRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub intended_purpose: Option<String>,
    #[serde(default)]
    pub risk_tier: Option<RiskTier>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub opening_questions: Option<Vec<String>>,
    #[serde(default)]
    pub route_examples: Option<Vec<String>>,
    #[serde(default)]
    pub routable: Option<bool>,
    #[serde(default)]
    pub cite_sources: Option<bool>,
    #[serde(default)]
    pub only_from_sources: Option<bool>,
    #[serde(default)]
    pub memory_enabled: Option<bool>,
    #[serde(default)]
    pub answer_length: Option<String>,
    #[serde(default)]
    pub refused_topics: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub kb_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub tool_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub pipeline_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub publish: Option<bool>,
    #[serde(default)]
    pub skip_eval_gate: Option<bool>,
    #[serde(default)]
    pub expected_draft_revision: Option<i32>,
    #[serde(default)]
    pub change_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateApprovalRequest {
    pub server_id: Uuid,
    pub tool_name: String,
    pub resource_version: u32,
    pub tool_schema_sha256: String,
    /// Raw JSON arguments; canonicalized and hashed server-side into JCS form.
    pub args: Value,
    /// When set, the binding (server, tool, schema hash, argument digest, revision) is taken from
    /// this durable `mcp_invocations` row instead of from the fields above. That is what makes the
    /// legacy mint route work without ever sending the caller the raw arguments.
    #[serde(default)]
    pub invocation_id: Option<Uuid>,
    /// TTL in seconds (clamped to 10..=300 seconds server-side).
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalDto {
    pub approval_id: Uuid,
    pub server_id: Uuid,
    pub tool_name: String,
    pub resource_version: u32,
    pub expires_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifyApprovalRequest {
    pub approval_id: Uuid,
    pub server_id: Uuid,
    pub tool_name: String,
    pub resource_version: u32,
    pub tool_schema_sha256: String,
    /// Raw JSON arguments executed at call time; must match the server-stored JCS hash.
    pub args: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifyApprovalResponse {
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutKind {
    Plan,
    Topup,
}

impl CheckoutKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Topup => "topup",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutRequest {
    pub kind: CheckoutKind,
    /// Required for `plan` checkouts; must be a non-free rung of `PLAN_LADDER`.
    pub tier: Option<PlanTier>,
    /// Required for `topup` checkouts; whole Frontier credits.
    pub credits: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutResponse {
    pub order_id: Uuid,
    pub external_order_id: String,
    pub amount: Money,
    pub credits_granted: i64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditsResponse {
    pub included_remaining: i64,
    pub pooled_remaining: i64,
    pub topup_remaining: i64,
    pub total_remaining: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MidtransWebhookBody {
    #[serde(alias = "order_id")]
    pub order_id: String,
    #[serde(alias = "transaction_status")]
    pub transaction_status: String,
    #[serde(alias = "status_code")]
    pub status_code: String,
    #[serde(alias = "gross_amount")]
    pub gross_amount: String,
    #[serde(alias = "fraud_status")]
    pub fraud_status: Option<String>,
    #[serde(alias = "signature_key")]
    pub signature_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookResponse {
    pub received: bool,
    pub status: String,
    pub credited: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErasureRequest {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErasureResponse {
    pub state: String,
    pub requested_at: String,
}
