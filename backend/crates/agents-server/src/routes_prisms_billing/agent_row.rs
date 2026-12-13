//! The `agents` row every agent route reads, and the wire shape built from it.

use std::collections::HashMap;

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::default_agents;
use super::dto::AgentDto;
use super::shared::may_read_agent_draft;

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

/// The live version's value of every field a draft can change.
#[derive(sqlx::FromRow)]
struct PublishedConfig {
    version_id: Uuid,
    name: String,
    description: String,
    intended_purpose: String,
    risk_tier: String,
    system_prompt: String,
    model_id: String,
    opening_questions: Jsonb<Vec<String>>,
    route_examples: Vec<String>,
    cite_sources: bool,
    only_from_sources: bool,
    memory_enabled: bool,
    answer_length: String,
    refused_topics: String,
    kb_ids: Vec<Uuid>,
    tool_ids: Vec<Uuid>,
    pipeline_ids: Vec<Uuid>,
}

impl AgentRow {
    fn show_published(&mut self, live: PublishedConfig) {
        self.name = live.name;
        self.description = live.description;
        self.intended_purpose = live.intended_purpose;
        self.risk_tier = live.risk_tier;
        self.system_prompt = live.system_prompt;
        self.model_id = live.model_id;
        self.opening_questions = live.opening_questions;
        self.route_examples = live.route_examples;
        self.cite_sources = live.cite_sources;
        self.only_from_sources = live.only_from_sources;
        self.memory_enabled = live.memory_enabled;
        self.answer_length = live.answer_length;
        self.refused_topics = live.refused_topics;
        self.kb_ids = live.kb_ids;
        self.tool_ids = live.tool_ids;
        self.pipeline_ids = live.pipeline_ids;
        self.has_unpublished_changes = false;
        // Counts saves, so it would tell that editors are at work. Only a save sends it back.
        self.draft_revision = self.version;
    }
}

/// Drops the never-published agents the caller may not know about, see [`hide_drafts`].
pub(super) async fn without_hidden_drafts(
    tx: &mut TenantTx<'_>,
    viewer: UserId,
    mut ids: Vec<Uuid>,
) -> Result<Vec<Uuid>, ApiError> {
    let drafts: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM agents \
         WHERE id = ANY($1) AND published_version_id IS NULL AND owner_user_id <> $2 \
           AND deleted_at IS NULL",
    )
    .bind(&ids)
    .bind(viewer.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    for draft in drafts {
        if !may_read_agent_draft(tx, viewer, draft).await? {
            ids.retain(|id| *id != draft);
        }
    }
    Ok(ids)
}

/// Leaves only what the caller may read of rows they can already view: without edit access, an
/// agent shows its live version, and one that was never published is dropped. A member whose role
/// cannot edit may still create agents, so the one who made it always sees the draft.
pub(super) async fn hide_drafts(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    viewer: UserId,
    rows: Vec<AgentRow>,
) -> Result<Vec<AgentRow>, ApiError> {
    let mut hidden: Vec<Uuid> = Vec::new();
    for row in &rows {
        let has_draft = row.has_unpublished_changes || row.published_version_id.is_none();
        let made_it = row.owner_user_id == viewer.as_uuid()
            && !default_agents::is_default_agent(tenant_id, row.id);
        if has_draft && !made_it && !may_read_agent_draft(tx, viewer, row.id).await? {
            hidden.push(row.id);
        }
    }
    if hidden.is_empty() {
        return Ok(rows);
    }
    // By the version each row names, so a publish in between cannot mix two versions.
    let versions: Vec<Uuid> = rows
        .iter()
        .filter(|row| hidden.contains(&row.id))
        .filter_map(|row| row.published_version_id)
        .collect();
    let live: Vec<PublishedConfig> = sqlx::query_as(
        "SELECT v.id AS version_id, v.name, v.description, v.intended_purpose, v.risk_tier, \
                v.system_prompt, v.model_id, v.opening_questions, v.route_examples, \
                v.cite_sources, v.only_from_sources, v.memory_enabled, v.answer_length, \
                v.refused_topics, v.kb_ids, v.tool_ids, v.pipeline_ids \
         FROM agent_versions v WHERE v.id = ANY($1)",
    )
    .bind(&versions)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let mut live: HashMap<Uuid, PublishedConfig> = live
        .into_iter()
        .map(|config| (config.version_id, config))
        .collect();
    Ok(rows
        .into_iter()
        .filter_map(|mut row| {
            if hidden.contains(&row.id) {
                row.show_published(live.remove(&row.published_version_id?)?);
            }
            Some(row)
        })
        .collect())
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
