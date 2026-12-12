//! Agent CRUD and authenticated H8-hardened MCP approval verification.

use agents_db::rbac::{AccessLevel, AuthzRequest, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, FieldError, format_iso_utc};
use agents_mcp::verify_approval_binding;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::agent_eval_grading::load_publish_check;
use super::agent_versions::insert_version_snapshot;
use super::default_agents;
use super::dto::{
    AgentDto, AgentsPage, ApprovalDto, CreateAgentRequest, CreateApprovalRequest, ListQuery,
    RiskTier, UpdateAgentRequest, VerifyApprovalRequest, VerifyApprovalResponse,
};
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::mcp_grants::evaluate_mcp_access;
use crate::routes_kb_mcp::visible_resource_ids;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};

pub(super) const AGENT_COLUMNS: &str = "id, owner_user_id, name, description, intended_purpose, \
    risk_tier, system_prompt, model_id, opening_questions, route_examples, routable, cite_sources, \
    only_from_sources, memory_enabled, answer_length, refused_topics, status, kb_ids, tool_ids, \
    pipeline_ids, version, published_version_id, draft_revision, has_unpublished_changes, \
    created_at";

/// The router's card budget (`docs/design/decision-engine.md` §3.2: 3–8 example prompts).
pub(super) const MAX_ROUTE_EXAMPLES: usize = 8;
/// One example is a prompt line, not an instruction document.
pub(super) const MAX_ROUTE_EXAMPLE_CHARS: usize = 200;

/// Field errors for `routeExamples`: at most [`MAX_ROUTE_EXAMPLES`], each 1–200 characters.
pub(super) fn route_example_errors(field: &str, examples: &[String]) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if examples.len() > MAX_ROUTE_EXAMPLES {
        errors.push(FieldError::new(
            field,
            "too_many",
            format!("At most {MAX_ROUTE_EXAMPLES} examples."),
        ));
    }
    for (index, example) in examples.iter().enumerate() {
        let trimmed = example.trim();
        if trimmed.is_empty() {
            errors.push(FieldError::new(
                format!("{field}/{index}"),
                "required",
                "Must not be empty.",
            ));
        } else if trimmed.chars().count() > MAX_ROUTE_EXAMPLE_CHARS {
            errors.push(FieldError::new(
                format!("{field}/{index}"),
                "too_long",
                format!("At most {MAX_ROUTE_EXAMPLE_CHARS} characters."),
            ));
        }
    }
    errors
}

/// Field error for an `intendedPurpose` that poses as a seeded default agent (`default:*`).
/// Only the platform's seeded rows may carry that marker (§4); a custom agent wearing it would
/// inherit the registry persona at prompt-build time.
pub(super) fn default_purpose_error(purpose: &str) -> Option<FieldError> {
    purpose.trim_start().starts_with("default:").then(|| {
        FieldError::new(
            "/intendedPurpose",
            "reserved_prefix",
            "Must not start with 'default:'.",
        )
    })
}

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
        draft_revision: row.draft_revision,
        has_unpublished_changes: row.has_unpublished_changes,
        created_at: format_iso_utc(row.created_at),
        owned_by_me,
        uses_default_prompt,
        avatar_url,
    }
}

fn valid_agent_config(answer_length: Option<&str>, status: Option<&str>) -> bool {
    answer_length.is_none_or(|value| matches!(value, "short" | "balanced" | "thorough"))
        && status.is_none_or(|value| matches!(value, "draft" | "published"))
}

#[utoipa::path(
    get,
    path = "/v1/agents",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("cursor" = Option<Uuid>, Query, description = "Keyset cursor (last agent id)"),
        ("limit" = Option<i64>, Query, description = "Page size, capped at 200")
    ),
    responses(
        (status = 200, description = "Agents granted to the caller in this tenant", body = AgentsPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_agents(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if query.cursor.is_none()
        && let Err(err) = default_agents::ensure_default_agents(
            &mut tx,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
        )
        .await
    {
        return err.into_response(&req_id);
    }
    // Enforce exact L1-L5 RBAC parity with `get_agent` so listing never leaks agents that
    // direct access would deny.
    let visible_ids =
        match visible_resource_ids(&mut tx, principal.user_id, "agents", "agent", &[]).await {
            Ok(ids) => ids,
            Err(err) => return err.into_response(&req_id),
        };
    let rows: Vec<AgentRow> = if visible_ids.is_empty() {
        Vec::new()
    } else {
        match sqlx::query_as(&format!(
            "SELECT {AGENT_COLUMNS} \
             FROM agents a \
             WHERE a.tenant_id = $1 AND a.deleted_at IS NULL \
               AND a.id = ANY($3) \
               AND ($2::uuid IS NULL OR ( \
                 a.intended_purpose NOT IN ('default:just-chat', 'default:knowledge-chat') \
                 AND a.id < $2::uuid \
               )) \
             ORDER BY CASE a.intended_purpose \
               WHEN 'default:just-chat' THEN 0 \
               WHEN 'default:knowledge-chat' THEN 1 \
               ELSE 2 END, a.id DESC LIMIT $4",
        ))
        .bind(principal.tenant_id.as_uuid())
        .bind(query.cursor)
        .bind(&visible_ids)
        .bind(limit)
        .fetch_all(tx.conn())
        .await
        {
            Ok(value) => value,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        }
    };
    let next_cursor = if i64::try_from(rows.len()).unwrap_or_default() == limit {
        rows.last().map(|row| row.id)
    } else {
        None
    };
    let tenant_id = principal.tenant_id.as_uuid();
    let viewer_id = principal.user_id.as_uuid();
    // One query for the whole page: a per-agent lookup would be N+1 on every list.
    let agent_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let avatar_urls = match super::avatars::agent_avatar_urls(&mut tx, tenant_id, &agent_ids).await
    {
        Ok(urls) => urls,
        Err(err) => return err.into_response(&req_id),
    };
    let data = rows
        .into_iter()
        .map(|row| {
            let url = avatar_urls.get(&row.id).cloned();
            agent_dto(row, tenant_id, viewer_id, url)
        })
        .collect();
    match tx.commit().await {
        Ok(()) => Json(AgentsPage { data, next_cursor }).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/agents",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateAgentRequest,
    responses(
        (status = 200, description = "New tenant agent with an Admin grant for its creator", body = AgentDto),
        (status = 400, description = "Invalid agent metadata"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_agent(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateAgentRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let route_examples = body.route_examples.unwrap_or_default();
    let mut field_errors = route_example_errors("/routeExamples", &route_examples);
    if body.name.trim().is_empty() || body.name.chars().count() > 200 {
        field_errors.push(FieldError::new(
            "/name",
            "invalid_length",
            "Must be 1-200 characters.",
        ));
    }
    if !valid_agent_config(body.answer_length.as_deref(), body.status.as_deref()) {
        field_errors.push(FieldError::new(
            "/answerLength",
            "invalid_value",
            "Use short, balanced or thorough.",
        ));
    }
    if let Some(purpose) = body.intended_purpose.as_deref()
        && let Some(error) = default_purpose_error(purpose)
    {
        field_errors.push(error);
    }
    if !field_errors.is_empty() {
        return ApiError::invalid(field_errors).into_response(&req_id);
    }
    let name = body.name.trim().to_owned();
    let description = body.description.unwrap_or_default();
    let intended_purpose = body.intended_purpose.unwrap_or_default();
    let risk_tier = body.risk_tier.map_or("low", RiskTier::as_str);
    let system_prompt = body.system_prompt.unwrap_or_default();
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if let Err(err) =
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await
    {
        return err.into_response(&req_id);
    }
    let agent_uuid = Uuid::now_v7();
    let is_draft = body.status.as_deref() == Some("draft");
    let mut row: AgentRow = match sqlx::query_as(&format!(
        "INSERT INTO agents
           (id, tenant_id, owner_user_id, name, description, intended_purpose, risk_tier,
            system_prompt, model_id, opening_questions, route_examples, routable, cite_sources,
            only_from_sources, memory_enabled, answer_length, refused_topics, status, kb_ids,
            tool_ids, pipeline_ids, has_unpublished_changes)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, COALESCE($9, 'auto'),
                 COALESCE($10, '[]'::jsonb), COALESCE($11, '{{}}'), COALESCE($12, true),
                 COALESCE($13, true), COALESCE($14, false),
                 COALESCE($15, true), COALESCE($16, 'balanced'), COALESCE($17, ''),
                 COALESCE($18, 'published'), COALESCE($19, '{{}}'), COALESCE($20, '{{}}'),
                 COALESCE($21, '{{}}'), $22)
         RETURNING {AGENT_COLUMNS}"
    ))
    .bind(agent_uuid)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(&name)
    .bind(&description)
    .bind(&intended_purpose)
    .bind(risk_tier)
    .bind(&system_prompt)
    .bind(body.model_id)
    .bind(body.opening_questions.map(Jsonb))
    .bind(&route_examples)
    .bind(body.routable)
    .bind(body.cite_sources)
    .bind(body.only_from_sources)
    .bind(body.memory_enabled)
    .bind(body.answer_length)
    .bind(body.refused_topics)
    .bind(body.status)
    .bind(body.kb_ids)
    .bind(body.tool_ids)
    .bind(body.pipeline_ids)
    .bind(is_draft)
    .fetch_one(tx.conn())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if !is_draft {
        let ver_id = match insert_version_snapshot(
            &mut tx,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            &row,
            "Initial version",
        )
        .await
        {
            Ok(id) => id,
            Err(err) => return err.into_response(&req_id),
        };
        if sqlx::query("UPDATE agents SET published_version_id = $2 WHERE id = $1")
            .bind(agent_uuid)
            .bind(ver_id)
            .execute(tx.conn())
            .await
            .is_err()
        {
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
        row.published_version_id = Some(ver_id);
    }
    if RbacStore::upsert_resource_grant(
        &mut tx,
        "agent",
        agent_uuid,
        PrincipalKind::User,
        principal.user_id.as_uuid(),
        AccessLevel::Admin,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(agent_dto(
            row,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            None,
        ))
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Granted tenant agent", body = AgentDto),
        (status = 404, description = "Missing, ungranted, or cross-tenant agent"),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_agent(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let row: AgentRow = match sqlx::query_as(&format!(
        "SELECT {AGENT_COLUMNS} FROM agents WHERE id = $1 AND deleted_at IS NULL",
    ))
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return ApiError::new(ErrorCode::NotFound).into_response(&req_id),
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "agents".to_owned(),
            permission: "agent.view".to_owned(),
            resource_kind: "agent".to_owned(),
            resource_id: id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let avatar_url =
        match super::avatars::agent_avatar_url(&mut tx, principal.tenant_id.as_uuid(), id).await {
            Ok(url) => url,
            Err(err) => return err.into_response(&req_id),
        };
    match tx.commit().await {
        Ok(()) => Json(agent_dto(
            row,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            avatar_url,
        ))
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    patch, path = "/v1/agents/{id}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateAgentRequest,
    responses((status = 200, description = "Updated agent", body = AgentDto),
              (status = 400, description = "Invalid agent metadata"),
              (status = 404, description = "Agent not found"))
)]
async fn update_agent(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateAgentRequest>,
) -> Response {
    let result: Result<_, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.as_deref().map(str::trim);
        let mut field_errors: Vec<FieldError> = body
            .route_examples
            .as_deref()
            .map(|examples| route_example_errors("/routeExamples", examples))
            .unwrap_or_default();
        if name.is_some_and(|name| name.is_empty() || name.chars().count() > 200) {
            field_errors.push(FieldError::new(
                "/name",
                "invalid_length",
                "Must be 1-200 characters.",
            ));
        }
        if !valid_agent_config(body.answer_length.as_deref(), body.status.as_deref()) {
            field_errors.push(FieldError::new(
                "/answerLength",
                "invalid_value",
                "Use short, balanced or thorough.",
            ));
        }
        if !field_errors.is_empty() {
            return Err(ApiError::invalid(field_errors));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await?;
        let req = resource_request(principal.user_id, "agents", "agent", id, "edit", AccessLevel::Edit);
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        // Lock row to serialize concurrent draft saves/publishes and enforce optimistic concurrency.
        let current: AgentRow = sqlx::query_as(&format!(
            "SELECT {AGENT_COLUMNS} FROM agents \
             WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        // A `default:` purpose may only restate the marker a seeded default agent already
        // carries; anything else would let a custom agent pose as a default one (§4).
        if let Some(purpose) = body.intended_purpose.as_deref()
            && purpose.trim_start().starts_with("default:")
            && purpose != current.intended_purpose
            && let Some(error) = default_purpose_error(purpose)
        {
            return Err(ApiError::invalid(vec![error]));
        }
        let existing_published_id = current.published_version_id;
        let current_draft_rev = current.draft_revision;
        if let Some(expected) = body.expected_draft_revision
            && expected != current_draft_rev
        {
            return Err(ApiError::new(ErrorCode::Conflict));
        }

        let publish = body.publish == Some(true) || body.status.as_deref() == Some("published");
        if publish {
            let eval_case_count: i64 = sqlx::query_scalar(
                "SELECT count(*)::bigint FROM agent_eval_cases WHERE agent_id = $1",
            )
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

            if eval_case_count > 0 {
                if body.skip_eval_gate == Some(true) {
                    let admin_req = resource_request(
                        principal.user_id,
                        "agents",
                        "agent",
                        id,
                        "admin",
                        AccessLevel::Admin,
                    );
                    authorize(&mut tx, &admin_req, ErrorCode::PermissionDenied).await?;
                } else {
                    let behavioral_changed = body
                        .system_prompt
                        .as_deref()
                        .is_some_and(|v| v != current.system_prompt)
                        || body.model_id.as_deref().is_some_and(|v| v != current.model_id)
                        || body.kb_ids.as_ref().is_some_and(|v| v != &current.kb_ids)
                        || body.tool_ids.as_ref().is_some_and(|v| v != &current.tool_ids)
                        || body
                            .pipeline_ids
                            .as_ref()
                            .is_some_and(|v| v != &current.pipeline_ids)
                        || body
                            .cite_sources
                            .is_some_and(|v| v != current.cite_sources)
                        || body
                            .only_from_sources
                            .is_some_and(|v| v != current.only_from_sources)
                        || body
                            .memory_enabled
                            .is_some_and(|v| v != current.memory_enabled)
                        || body
                            .answer_length
                            .as_deref()
                            .is_some_and(|v| v != current.answer_length)
                        || body
                            .refused_topics
                            .as_deref()
                            .is_some_and(|v| v != current.refused_topics)
                        // The router matches on these, so changing them changes which turns the
                        // agent answers: a behavioural change, gated like the prompt.
                        || body
                            .route_examples
                            .as_ref()
                            .is_some_and(|v| v != &current.route_examples);
                    if behavioral_changed {
                        return Err(ApiError::new(ErrorCode::Conflict));
                    }
                    // Shared with the evals list: only the latest finished run for this draft,
                    // with a suite hash matching the current cases, satisfies the gate.
                    let publish_check =
                        load_publish_check(&mut tx, id, current_draft_rev)
                            .await
                            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
                    if !publish_check.satisfied {
                        return Err(ApiError::new(ErrorCode::Conflict));
                    }
                }
            }
        }
        // Preserve the built-in default marker (`default:just-chat` / `default:knowledge-chat`).
        let intended_purpose = if default_agents::is_default_agent(principal.tenant_id.as_uuid(), id) {
            None
        } else {
            body.intended_purpose
        };
        // Saving a draft on an already-published agent keeps `status = 'published'` and preserves
        // `published_version_id` untouched so live chats continue running the published snapshot.
        let next_status = if publish || existing_published_id.is_some() {
            "published"
        } else {
            "draft"
        };
        let mut row: AgentRow = sqlx::query_as(&format!(
            "UPDATE agents SET name = COALESCE($2, name), description = COALESCE($3, description),
              intended_purpose = COALESCE($4, intended_purpose), risk_tier = COALESCE($5, risk_tier),
              system_prompt = COALESCE($6, system_prompt), model_id = COALESCE($7, model_id),
              opening_questions = COALESCE($8, opening_questions), cite_sources = COALESCE($9, cite_sources),
              only_from_sources = COALESCE($10, only_from_sources), memory_enabled = COALESCE($11, memory_enabled),
              answer_length = COALESCE($12, answer_length), refused_topics = COALESCE($13, refused_topics),
              status = $15,
              kb_ids = COALESCE($16, kb_ids), tool_ids = COALESCE($17, tool_ids),
              pipeline_ids = COALESCE($18, pipeline_ids),
              route_examples = COALESCE($19, route_examples),
              routable = COALESCE($20, routable),
              version = version + CASE WHEN $14 THEN 1 ELSE 0 END,
              draft_revision = draft_revision + 1,
              has_unpublished_changes = CASE WHEN $14 THEN false ELSE true END,
              updated_at = now()
             WHERE id = $1 AND deleted_at IS NULL RETURNING {AGENT_COLUMNS}"
        ))
        .bind(id)
        .bind(name)
        .bind(body.description)
        .bind(intended_purpose)
        .bind(body.risk_tier.map(RiskTier::as_str))
        .bind(body.system_prompt)
        .bind(body.model_id)
        .bind(body.opening_questions.map(Jsonb))
        .bind(body.cite_sources)
        .bind(body.only_from_sources)
        .bind(body.memory_enabled)
        .bind(body.answer_length)
        .bind(body.refused_topics)
        .bind(publish)
        .bind(next_status)
        .bind(body.kb_ids)
        .bind(body.tool_ids)
        .bind(body.pipeline_ids)
        .bind(body.route_examples)
        .bind(body.routable)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        if publish {
            let summary = body
                .change_summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Published update");
            let new_ver_id = insert_version_snapshot(
                &mut tx,
                principal.tenant_id.as_uuid(),
                principal.user_id.as_uuid(),
                &row,
                summary,
            )
            .await?;
            sqlx::query("UPDATE agents SET published_version_id = $2 WHERE id = $1")
                .bind(id)
                .bind(new_ver_id)
                .execute(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            row.published_version_id = Some(new_ver_id);
        }
        let avatar_url = super::avatars::agent_avatar_url(
            &mut tx,
            principal.tenant_id.as_uuid(),
            id,
        )
        .await?;
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(agent_dto(
            row,
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            avatar_url,
        ))
        .into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/agents/{id}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204, description = "Agent soft-deleted"), (status = 404, description = "Agent not found"))
)]
async fn delete_agent(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<_, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if default_agents::is_default_agent(principal.tenant_id.as_uuid(), id) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await?;
        let req = resource_request(principal.user_id, "agents", "agent", id, "delete", AccessLevel::Admin);
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let updated = sqlx::query("UPDATE agents SET deleted_at = now(), updated_at = now() WHERE id = $1 AND deleted_at IS NULL")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if updated.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post,
    path = "/v1/mcp/approvals",
    tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateApprovalRequest,
    responses(
        (status = 201, description = "Server-stored single-use MCP approval minted", body = ApprovalDto),
        (status = 400, description = "Invalid approval payload"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_approval(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateApprovalRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut server_id = body.server_id;
    let mut tool_name = body.tool_name.trim().to_owned();
    let mut schema_sha256 = body.tool_schema_sha256.trim().to_owned();
    let mut resource_version = body.resource_version;
    let mut jcs_hash = agents_mcp::sha256_hex(&agents_mcp::canonical_json(&body.args));
    let ttl = body.ttl_seconds.unwrap_or(120).clamp(10, 300);
    let expires_at = Utc::now() + chrono::TimeDelta::seconds(ttl);
    let approval_id = Uuid::now_v7();
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if let Some(invocation_id) = body.invocation_id {
        // Derive the exact binding from the durable consent: the client never has to echo raw
        // arguments (they are sealed server-side), and the digest cannot be guessed wrong.
        let row: Option<(Uuid, String, String, String, i64)> = match sqlx::query_as(
            "SELECT server_id, tool_name, approved_schema_sha256, jcs_args_hash, \
                    security_revision \
             FROM mcp_invocations WHERE id = $1 AND actor_user_id = $2",
        )
        .bind(invocation_id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        {
            Ok(row) => row,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
        let Some((row_server, row_tool, row_schema, row_args_hash, row_revision)) = row else {
            let _ = tx.rollback().await;
            return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
        };
        let Ok(revision) = u32::try_from(row_revision.max(0)) else {
            let _ = tx.rollback().await;
            return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
        };
        server_id = row_server;
        tool_name = row_tool;
        schema_sha256 = row_schema;
        jcs_hash = row_args_hash;
        resource_version = revision;
    }
    if tool_name.is_empty() || schema_sha256.is_empty() {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let Ok(version_i32) = i32::try_from(resource_version) else {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    };
    // Tightened authorization: a real server must be visible to the caller before they can mint an
    // approval for it, so one member cannot pre-approve calls on a server they cannot see. A
    // non-existent id is still accepted for backward compatibility with clients that mint the
    // approval before registering the server; the row stays tenant+actor scoped either way and
    // dispatch re-authorizes the server on every call.
    let server_exists: bool =
        match sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM mcp_servers WHERE id = $1)")
            .bind(server_id)
            .fetch_one(tx.conn())
            .await
        {
            Ok(value) => value,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
    if server_exists
        && evaluate_mcp_access(&mut tx, principal.user_id, server_id)
            .await
            .ok()
            .flatten()
            .is_none()
    {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let inserted = sqlx::query(
        "INSERT INTO mcp_approvals \
           (id, tenant_id, actor_user_id, server_id, tool_name, resource_version, \
            tool_schema_sha256, jcs_args_hash, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(approval_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(server_id)
    .bind(&tool_name)
    .bind(version_i32)
    .bind(&schema_sha256)
    .bind(&jcs_hash)
    .bind(expires_at)
    .execute(tx.conn())
    .await;
    if inserted.is_err() || tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    (
        StatusCode::CREATED,
        Json(ApprovalDto {
            approval_id,
            server_id,
            tool_name,
            resource_version,
            expires_at_unix: expires_at.timestamp(),
        }),
    )
        .into_response()
}

#[utoipa::path(
    post,
    path = "/v1/mcp/approvals/verify",
    tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = VerifyApprovalRequest,
    responses(
        (status = 200, description = "Server-stored approval verified and consumed single-use", body = VerifyApprovalResponse),
        (status = 403, description = "Approval missing, already consumed, expired, or mismatched"),
        (status = 401, description = "Authentication required")
    )
)]
async fn verify_approval(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<VerifyApprovalRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    type StoredApprovalRow = (Uuid, String, i32, String, String, DateTime<Utc>);
    // Atomically claim the single-use approval row under FORCE RLS (tenant + actor scoped).
    let stored: Option<StoredApprovalRow> = match sqlx::query_as(
        "UPDATE mcp_approvals SET consumed_at = now() \
         WHERE id = $1 AND consumed_at IS NULL \
         RETURNING server_id, tool_name, resource_version, tool_schema_sha256, jcs_args_hash, expires_at",
    )
    .bind(body.approval_id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((server_id, tool_name, version_i32, schema_sha, args_hash, expires_at)) = stored
    else {
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    };
    let Ok(stored_version) = u32::try_from(version_i32) else {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    };
    let expected = agents_mcp::ApprovalBinding {
        approval_id: body.approval_id,
        tenant_id: principal.tenant_id,
        actor_id: principal.user_id,
        server_id,
        tool_name,
        resource_version: stored_version,
        tool_schema_sha256: schema_sha,
        jcs_args_hash: args_hash,
        expires_at_unix: expires_at.timestamp(),
    };
    let actual = agents_mcp::ApprovalBinding {
        approval_id: body.approval_id,
        tenant_id: principal.tenant_id,
        actor_id: principal.user_id,
        server_id: body.server_id,
        tool_name: body.tool_name,
        resource_version: body.resource_version,
        tool_schema_sha256: body.tool_schema_sha256,
        jcs_args_hash: agents_mcp::sha256_hex(&agents_mcp::canonical_json(&body.args)),
        expires_at_unix: expires_at.timestamp(),
    };
    if verify_approval_binding(&expected, &actual, Utc::now().timestamp()).is_err() {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(VerifyApprovalResponse { verified: true }).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agents))
        .routes(routes!(create_agent))
        .routes(routes!(get_agent))
        .routes(routes!(update_agent))
        .routes(routes!(delete_agent))
        .routes(routes!(create_approval))
        .routes(routes!(verify_approval))
}
