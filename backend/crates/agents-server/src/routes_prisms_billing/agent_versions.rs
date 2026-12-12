//! Immutable agent version history listing and 1-click rollback.

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::agent_row::{AGENT_COLUMNS, AgentRow, agent_dto};
use super::dto::{AgentDto, AgentVersionDto, AgentVersionsResponse, RollbackAgentRequest};
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;

/// Inserts an immutable snapshot row into `agent_versions` from an `AgentRow` and returns its ID.
pub(super) async fn insert_version_snapshot(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    published_by: Uuid,
    row: &AgentRow,
    change_summary: &str,
) -> Result<Uuid, ApiError> {
    let version_id = Uuid::now_v7();
    let summary: String = change_summary.trim().chars().take(240).collect();
    sqlx::query(
        "INSERT INTO agent_versions (
           id, tenant_id, agent_id, version, published_by, change_summary,
           name, description, intended_purpose, risk_tier, system_prompt, model_id,
           opening_questions, route_examples, cite_sources, only_from_sources, memory_enabled,
           answer_length, refused_topics, kb_ids, tool_ids, pipeline_ids
         )
         VALUES (
           $1, $2, $3, $4, $5, $6,
           $7, $8, $9, $10, $11, $12,
           $13, $14, $15, $16,
           $17, $18, $19, $20, $21, $22
         )",
    )
    .bind(version_id)
    .bind(tenant_id)
    .bind(row.id)
    .bind(row.version)
    .bind(published_by)
    .bind(summary)
    .bind(&row.name)
    .bind(&row.description)
    .bind(&row.intended_purpose)
    .bind(&row.risk_tier)
    .bind(&row.system_prompt)
    .bind(&row.model_id)
    .bind(Jsonb(row.opening_questions.0.clone()))
    .bind(&row.route_examples)
    .bind(row.cite_sources)
    .bind(row.only_from_sources)
    .bind(row.memory_enabled)
    .bind(&row.answer_length)
    .bind(&row.refused_topics)
    .bind(&row.kb_ids)
    .bind(&row.tool_ids)
    .bind(&row.pipeline_ids)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    // This version says which tools are bound, so the detach markers have done their job.
    sqlx::query("DELETE FROM agent_mcp_profiles WHERE agent_id = $1 AND detached_at IS NOT NULL")
        .bind(row.id)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(version_id)
}

#[derive(sqlx::FromRow)]
struct VersionRow {
    id: Uuid,
    agent_id: Uuid,
    version: i32,
    published_by: Uuid,
    published_by_name: String,
    change_summary: String,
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
    created_at: DateTime<Utc>,
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}/versions",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Immutable published version snapshots, newest first", body = AgentVersionsResponse),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Agent not found or not granted")
    )
)]
async fn list_agent_versions(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        let published_version_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT published_version_id FROM agents WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let rows: Vec<VersionRow> = sqlx::query_as(
            "SELECT v.id, v.agent_id, v.version, v.published_by, \
                    COALESCE(u.display_name, '') AS published_by_name, \
                    v.change_summary, v.name, v.description, v.intended_purpose, v.risk_tier, \
                    v.system_prompt, v.model_id, v.opening_questions, v.route_examples, \
                    v.cite_sources, v.only_from_sources, v.memory_enabled, v.answer_length, \
                    v.refused_topics, v.kb_ids, v.tool_ids, v.pipeline_ids, v.created_at \
             FROM agent_versions v \
             LEFT JOIN users u ON u.id = v.published_by \
             WHERE v.agent_id = $1 \
             ORDER BY v.version DESC \
             LIMIT 50",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let data = rows
            .into_iter()
            .map(|r| AgentVersionDto {
                is_live: published_version_id == Some(r.id),
                id: r.id,
                agent_id: r.agent_id,
                version: r.version,
                published_by: r.published_by,
                published_by_name: r.published_by_name,
                change_summary: r.change_summary,
                name: r.name,
                description: r.description,
                system_prompt: r.system_prompt,
                model_id: r.model_id,
                opening_questions: r.opening_questions.0,
                route_examples: r.route_examples,
                cite_sources: r.cite_sources,
                only_from_sources: r.only_from_sources,
                memory_enabled: r.memory_enabled,
                answer_length: r.answer_length,
                refused_topics: r.refused_topics,
                kb_ids: r.kb_ids,
                tool_ids: r.tool_ids,
                pipeline_ids: r.pipeline_ids,
                created_at: format_iso_utc(r.created_at),
            })
            .collect();
        Ok(Json(AgentVersionsResponse {
            data,
            published_version_id,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post,
    path = "/v1/agents/{id}/versions/{versionId}/rollback",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Agent UUID v7"),
        ("versionId" = Uuid, Path, description = "Target immutable version UUID")
    ),
    request_body = RollbackAgentRequest,
    responses(
        (status = 200, description = "Agent rolled back and published as a new immutable revision", body = AgentDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Agent or version not found"),
        (status = 409, description = "The draft was saved after the caller read it")
    )
)]
async fn rollback_agent_version(
    State(state): State<AppState>,
    Path((id, version_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        // Clients from before this field send no body at all.
        let expected = if body.is_empty() {
            None
        } else {
            serde_json::from_slice::<RollbackAgentRequest>(&body)
                .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?
                .expected_draft_revision
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "edit",
            AccessLevel::Edit,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        // Lock agent row before creating the new rollback revision so concurrent publishes serialize.
        let locked: Option<i32> = sqlx::query_scalar(
            "SELECT draft_revision FROM agents WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let draft_revision = locked.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        // Rolling back replaces the draft, so work saved since the caller looked must not vanish.
        if expected.is_some_and(|expected| expected != draft_revision) {
            return Err(ApiError::new(ErrorCode::Conflict));
        }

        let target: VersionRow = sqlx::query_as(
            "SELECT v.id, v.agent_id, v.version, v.published_by, '' AS published_by_name, \
                    v.change_summary, v.name, v.description, v.intended_purpose, v.risk_tier, \
                    v.system_prompt, v.model_id, v.opening_questions, v.route_examples, \
                    v.cite_sources, v.only_from_sources, v.memory_enabled, v.answer_length, \
                    v.refused_topics, v.kb_ids, v.tool_ids, v.pipeline_ids, v.created_at \
             FROM agent_versions v \
             WHERE v.agent_id = $1 AND v.id = $2",
        )
        .bind(id)
        .bind(version_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let mut row: AgentRow = sqlx::query_as(&format!(
            "UPDATE agents SET \
               name = $2, description = $3, intended_purpose = $4, risk_tier = $5, \
               system_prompt = $6, model_id = $7, opening_questions = $8, cite_sources = $9, \
               only_from_sources = $10, memory_enabled = $11, answer_length = $12, \
               refused_topics = $13, kb_ids = $14, tool_ids = $15, pipeline_ids = $16, \
               route_examples = $17, \
               status = 'published', version = version + 1, draft_revision = draft_revision + 1, \
               has_unpublished_changes = false, updated_at = now() \
             WHERE id = $1 AND deleted_at IS NULL \
             RETURNING {AGENT_COLUMNS}"
        ))
        .bind(id)
        .bind(&target.name)
        .bind(&target.description)
        .bind(&target.intended_purpose)
        .bind(&target.risk_tier)
        .bind(&target.system_prompt)
        .bind(&target.model_id)
        .bind(Jsonb(target.opening_questions.0))
        .bind(target.cite_sources)
        .bind(target.only_from_sources)
        .bind(target.memory_enabled)
        .bind(&target.answer_length)
        .bind(&target.refused_topics)
        .bind(&target.kb_ids)
        .bind(&target.tool_ids)
        .bind(&target.pipeline_ids)
        .bind(&target.route_examples)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let summary = format!("Rolled back to v{}", target.version);
        let new_ver_id = insert_version_snapshot(
            &mut tx,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            &row,
            &summary,
        )
        .await?;
        sqlx::query("UPDATE agents SET published_version_id = $2 WHERE id = $1")
            .bind(id)
            .bind(new_ver_id)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        row.mark_published(new_ver_id);

        let avatar_url =
            super::avatars::agent_avatar_url(&mut tx, principal.tenant_id.as_uuid(), id).await?;

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        Ok(Json(agent_dto(
            row,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            avatar_url,
        ))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agent_versions))
        .routes(routes!(rollback_agent_version))
}
