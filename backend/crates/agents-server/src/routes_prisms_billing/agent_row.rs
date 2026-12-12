//! The `agents` row every agent route reads, and the wire shape built from it.

use agents_kernel::format_iso_utc;
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::default_agents;
use super::dto::AgentDto;

pub(super) const AGENT_COLUMNS: &str = "id, owner_user_id, name, description, intended_purpose, \
    risk_tier, system_prompt, model_id, opening_questions, route_examples, routable, cite_sources, \
    only_from_sources, memory_enabled, answer_length, refused_topics, status, kb_ids, tool_ids, \
    pipeline_ids, version, published_version_id, draft_revision, has_unpublished_changes, \
    created_at, \
    (SELECT v.model_id FROM agent_versions v \
     WHERE v.id = published_version_id) AS published_model_id";

#[derive(sqlx::FromRow)]
pub(super) struct AgentRow {
    pub(super) id: Uuid,
    pub(super) owner_user_id: Uuid,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) intended_purpose: String,
    pub(super) risk_tier: String,
    pub(super) system_prompt: String,
    pub(super) model_id: String,
    pub(super) opening_questions: Jsonb<Vec<String>>,
    pub(super) route_examples: Vec<String>,
    pub(super) routable: bool,
    pub(super) cite_sources: bool,
    pub(super) only_from_sources: bool,
    pub(super) memory_enabled: bool,
    pub(super) answer_length: String,
    pub(super) refused_topics: String,
    pub(super) status: String,
    pub(super) kb_ids: Vec<Uuid>,
    pub(super) tool_ids: Vec<Uuid>,
    pub(super) pipeline_ids: Vec<Uuid>,
    pub(super) version: i32,
    pub(super) published_version_id: Option<Uuid>,
    pub(super) draft_revision: i32,
    pub(super) has_unpublished_changes: bool,
    pub(super) created_at: DateTime<Utc>,
    /// The live version's model. `model_id` is the draft's, which live chats do not run on.
    pub(super) published_model_id: Option<String>,
}

impl AgentRow {
    /// Points a row read before its snapshot existed at the version just published from it.
    pub(super) fn mark_published(&mut self, version_id: Uuid) {
        self.published_version_id = Some(version_id);
        self.published_model_id = Some(self.model_id.clone());
    }
}

pub(super) fn agent_dto(
    row: AgentRow,
    tenant_id: Uuid,
    viewer_id: Uuid,
    avatar_url: Option<String>,
) -> AgentDto {
    let owned_by_me =
        row.owner_user_id == viewer_id && !default_agents::is_default_agent(tenant_id, row.id);
    let uses_default_prompt = agents_prompts::uses_default_prompt(
        default_agents::is_default_agent(tenant_id, row.id),
        &row.intended_purpose,
        &row.system_prompt,
    );
    AgentDto {
        id: row.id,
        name: row.name,
        description: row.description,
        intended_purpose: row.intended_purpose,
        risk_tier: row.risk_tier,
        system_prompt: row.system_prompt,
        model_id: row.model_id,
        opening_questions: row.opening_questions.0,
        route_examples: row.route_examples,
        routable: row.routable,
        cite_sources: row.cite_sources,
        only_from_sources: row.only_from_sources,
        memory_enabled: row.memory_enabled,
        answer_length: row.answer_length,
        refused_topics: row.refused_topics,
        status: row.status,
        kb_ids: row.kb_ids,
        tool_ids: row.tool_ids,
        pipeline_ids: row.pipeline_ids,
        version: row.version,
        published_version_id: row.published_version_id,
        published_model_id: row.published_model_id,
        draft_revision: row.draft_revision,
        has_unpublished_changes: row.has_unpublished_changes,
        created_at: format_iso_utc(row.created_at),
        owned_by_me,
        uses_default_prompt,
        avatar_url,
    }
}
