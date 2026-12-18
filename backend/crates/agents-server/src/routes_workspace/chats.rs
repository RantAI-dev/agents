//! Chat session, message, and durable SSE replay routes (Slice P2-B).

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, FieldError, RunId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

mod chat_stream;
mod message_store;
mod turn;
mod turn_store;

use super::answer_scores::{AnswerScoreDto, SCORABLE, ScoreReason};
use super::chat_context::{load_agent, project_instructions};
use super::citation_access::settle_citations;
use super::common::{
    ApiResult, ChatAttachmentDto, ChatCitationDto, ChatDetailDto, ChatListQuery, ChatMessageDto,
    ChatPage, ChatRow, ChatSessionDto, CreateChatRequest, INCOGNITO_TTL, PostMessageRequest,
    StoredRequestContext, UpdateChatRequest, chat_dto, next_cursor, page_limit,
};
use super::decision::{MODE_AUTO, MODE_FIXED};
use super::project_access::require_project_access;
use super::project_dto::MoveChatProjectRequest;
use super::run_store;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

#[derive(sqlx::FromRow)]
struct MessageRow {
    motion_prism_id: Option<Uuid>,
    image_job_id: Option<Uuid>,
    job_proposal_id: Option<Uuid>,
    message_proposal_id: Option<Uuid>,
    id: Uuid,
    seq: i64,
    role: String,
    content: Jsonb<String>,
    exclude_from_memory: bool,
    created_at: DateTime<Utc>,
    citations: Jsonb<Vec<ChatCitationDto>>,
    attachments: Jsonb<Vec<ChatAttachmentDto>>,
    status: String,
    routed_agent_id: Option<Uuid>,
    route_step: Option<String>,
    routed_agent_name: Option<String>,
    is_stopped: bool,
    can_score: bool,
    helpful: Option<bool>,
    score_reason: Option<String>,
    finish_outcome: Option<String>,
    prism_draft_ordinals: Vec<i32>,
    request_context: Option<Jsonb<StoredRequestContext>>,
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_chats))
        .routes(routes!(create_chat))
        .routes(routes!(get_chat))
        .routes(routes!(update_chat))
        .routes(routes!(move_chat_project))
        .routes(routes!(delete_chat))
        .routes(routes!(post_chat_message))
        .merge(super::decision::router())
        .merge(super::chat_cancel::router())
        .merge(super::chat_replay::router())
}

#[utoipa::path(
    get,
    path = "/v1/chats",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("limit" = Option<i64>, Query, description = "Page size (1-100)"),
        ("cursor" = Option<Uuid>, Query, description = "Last session id from the previous page"),
        ("projectId" = Option<Uuid>, Query, description = "Only chats bound to this project"),
        ("q" = Option<String>, Query, description = "Case-insensitive title filter")
    ),
    responses(
        (status = 200, description = "Caller's non-deleted, non-incognito chat recents", body = ChatPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_chats(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<ChatListQuery>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let needle = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));
        let rows = sqlx::query_as::<_, ChatRow>(
            "SELECT id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at, \
                    routing_mode \
             FROM chat_sessions \
             WHERE user_id = $1 AND deleted_at IS NULL AND NOT is_incognito \
               AND ($2::uuid IS NULL OR id < $2::uuid) \
               AND ($4::uuid IS NULL OR project_id = $4::uuid) \
               AND ($5::text IS NULL OR title ILIKE $5 ESCAPE '\\') \
             ORDER BY id DESC LIMIT $3",
        )
        .bind(principal.user_id.as_uuid())
        .bind(query.cursor)
        .bind(page_limit(query.limit))
        .bind(query.project_id)
        .bind(needle.as_deref())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let cursor = next_cursor(&rows, |row| row.0, page_limit(query.limit));
        let data = rows.into_iter().map(chat_dto).collect();
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(ChatPage {
            data,
            next_cursor: cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/chats",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateChatRequest,
    responses(
        (status = 201, description = "Created chat session", body = ChatSessionDto),
        (status = 400, description = "Invalid chat parameters"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found")
    )
)]
async fn create_chat(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateChatRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let is_incognito = body.is_incognito.unwrap_or(false);
        if is_incognito && body.project_id.is_some() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        if let Some(project_id) = body.project_id {
            project_instructions(&mut tx, principal.user_id, project_id).await?;
        }
        if let Some(agent_id) = body.agent_id {
            load_agent(&mut tx, principal.user_id, agent_id).await?;
        }
        let expires_at = is_incognito.then(|| Utc::now() + chrono::TimeDelta::hours(INCOGNITO_TTL));
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, project_id, title, is_incognito, expires_at, agent_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .bind(body.title.unwrap_or_default())
        .bind(is_incognito)
        .bind(expires_at)
        .bind(body.agent_id)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let row = sqlx::query_as::<_, ChatRow>(
            "SELECT id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at, \
                    routing_mode \
             FROM chat_sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok((axum::http::StatusCode::CREATED, Json(chat_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/chats/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    responses(
        (status = 200, description = "Chat metadata with ordered messages", body = ChatDetailDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat not found for this user")
    )
)]
async fn get_chat(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let session = sqlx::query_as::<_, ChatRow>(
            "SELECT id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at, \
                    routing_mode \
             FROM chat_sessions \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        // Before the messages: a turn that ends in between then shows up twice for a moment instead
        // of not at all, and a client following the run reads the chat again at its end.
        let active_run_id = run_store::active(&mut tx, id).await?;
        let rows = sqlx::query_as::<_, MessageRow>(&format!(
            "SELECT m.id AS id, m.seq AS seq, m.role AS role, p.prism_id AS motion_prism_id, \
                    j.id AS image_job_id, j.proposal_id AS job_proposal_id, \
                    ip.id AS message_proposal_id, \
                    CASE WHEN m.status = 'retracted' THEN '\"\"'::jsonb ELSE m.content END AS content, \
                    m.exclude_from_memory AS exclude_from_memory, m.created_at AS created_at, \
                    CASE WHEN s.is_incognito THEN '[]'::jsonb ELSE m.citations END AS citations, \
                    m.attachments AS attachments, m.status AS status, \
                    m.routed_agent_id AS routed_agent_id, m.route_step AS route_step, \
                    (SELECT COALESCE(v.name, a.name) FROM agents a \
                     LEFT JOIN agent_versions v ON v.id = a.published_version_id \
                     WHERE a.id = m.routed_agent_id) AS routed_agent_name, \
                    m.stopped IS NOT NULL AS is_stopped, ({SCORABLE}) AS can_score, \
                    score.helpful AS helpful, score.reason AS score_reason, \
                    m.finish_outcome AS finish_outcome, \
                    m.prism_draft_ordinals AS prism_draft_ordinals, \
                    CASE WHEN m.role = 'user' THEN m.request_context ELSE NULL END AS request_context \
             FROM chat_messages m \
             JOIN chat_sessions s ON s.tenant_id = m.tenant_id AND s.id = m.session_id \
             LEFT JOIN prism_motion_proposals p ON m.role = 'tool' AND m.status = 'active' \
               AND p.tenant_id = m.tenant_id AND p.id = m.id AND p.owner_user_id = s.user_id \
             LEFT JOIN image_generation_jobs j ON m.role = 'tool' AND m.status = 'active' \
               AND j.tenant_id = m.tenant_id AND j.id = m.id AND j.actor_user_id = s.user_id \
             LEFT JOIN image_generation_proposals ip ON m.role = 'tool' AND m.status = 'active' \
               AND ip.tenant_id = m.tenant_id AND ip.id = m.id AND ip.chat_id = m.session_id \
               AND ip.actor_user_id = s.user_id \
             LEFT JOIN answer_scores score \
               ON score.tenant_id = m.tenant_id AND score.message_id = m.id \
             WHERE m.session_id = $1 ORDER BY m.seq ASC",
        ))
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let proposal_ids: Vec<Uuid> = rows
            .iter()
            .filter_map(|row| row.message_proposal_id.or(row.job_proposal_id))
            .collect();
        let proposals = crate::routes_image_generation::store::load_proposal_dtos_for_chat(
            &mut tx,
            id,
            principal.user_id.as_uuid(),
            &proposal_ids,
        )
        .await?;
        let mut messages: Vec<ChatMessageDto> = rows
            .into_iter()
            .map(|row| {
                let is_user = row.role == "user";
                ChatMessageDto {
                motion_prism_id: row.motion_prism_id,
                image_generation_job_id: row.image_job_id,
                image_proposal_id: row.job_proposal_id,
                image_proposal: row
                    .message_proposal_id
                    .or(row.job_proposal_id)
                    .and_then(|proposal_id| proposals.get(&proposal_id).cloned()),
                id: row.id,
                seq: row.seq,
                role: row.role,
                content: row.content.0,
                exclude_from_memory: row.exclude_from_memory,
                created_at: format_iso_utc(row.created_at),
                citations: row.citations.0,
                attachments: row.attachments.0,
                status: row.status,
                routed_agent_id: row.routed_agent_id,
                routed_agent_name: row.routed_agent_name,
                route_step: row.route_step,
                is_stopped: row.is_stopped,
                finish_outcome: row.finish_outcome,
                prism_draft_ordinals: row.prism_draft_ordinals,
                can_score: row.can_score,
                score: row.helpful.map(|helpful| AnswerScoreDto {
                    helpful,
                    reason: row.score_reason.as_deref().and_then(ScoreReason::parse),
                }),
                request_context: is_user
                    .then(|| row.request_context.map(|ctx| ctx.0.public()))
                    .flatten(),
            }
            })
            .collect();
        let mut citations: Vec<&mut ChatCitationDto> = messages
            .iter_mut()
            .flat_map(|message| &mut message.citations)
            .collect();
        settle_citations(&mut tx, principal.user_id, &mut citations).await?;
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(ChatDetailDto {
            session: chat_dto(session),
            messages,
            active_run_id,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch,
    path = "/v1/chats/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = UpdateChatRequest,
    responses(
        (status = 200, description = "Renamed chat session", body = ChatSessionDto),
        (status = 400, description = "Title must be 1-200 characters"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat not found for this user")
    )
)]
async fn update_chat(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateChatRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let title = body.title.trim();
        if title.is_empty() || title.chars().count() > 200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let row = sqlx::query_as::<_, ChatRow>(
            "UPDATE chat_sessions SET title = $3, renamed_at = now(), updated_at = now() \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now()) \
             RETURNING id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at, \
                    routing_mode",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(title)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(chat_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    put,
    path = "/v1/chats/{id}/project",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = MoveChatProjectRequest,
    responses(
        (status = 200, description = "Moved chat into or out of a project", body = ChatSessionDto),
        (status = 400, description = "Incognito chats cannot be assigned to a project"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat or destination project not found")
    )
)]
async fn move_chat_project(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<MoveChatProjectRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let is_incognito: Option<bool> = sqlx::query_scalar(
            "SELECT is_incognito FROM chat_sessions \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some(is_incognito) = is_incognito else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if is_incognito && body.project_id.is_some() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if let Some(pid) = body.project_id {
            require_project_access(&mut tx, principal.user_id, pid, AccessLevel::View).await?;
        }
        let row = sqlx::query_as::<_, ChatRow>(
            "UPDATE chat_sessions SET project_id = $3, updated_at = now() \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
             RETURNING id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at, \
                    routing_mode",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(chat_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/chats/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    responses(
        (status = 204, description = "Chat soft-deleted"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat not found for this user")
    )
)]
async fn delete_chat(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let affected = sqlx::query(
            "UPDATE chat_sessions SET deleted_at = now(), updated_at = now() \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(axum::http::StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/chats/{id}/messages",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = PostMessageRequest,
    responses(
        (status = 200, description = "Live SSE frames, ended by one `done`, `cancelled` or `failed` frame. The run goes on when the client disconnects; GET /v1/chats/{id}/runs/{runId}/stream rejoins it", body = String),
        (status = 400, description = "Empty message content, or `runId` is not a UUID v7"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat not found for this user"),
        (status = 409, description = "`runId` was already used in this chat. Nothing is asked again: rejoin the run, or read the chat")
    )
)]
async fn post_chat_message(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PostMessageRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut body = body;
        if let Some(retry_of) = body.retry_of {
            let mut tx = tenant_tx(&state, &principal).await?;
            let stored: Option<(Jsonb<String>, Option<Jsonb<StoredRequestContext>>)> =
                sqlx::query_as(
                    "SELECT m.content, m.request_context \
                     FROM chat_messages m \
                     JOIN chat_sessions s \
                       ON s.tenant_id = m.tenant_id AND s.id = m.session_id \
                     WHERE m.tenant_id = $1 AND m.session_id = $2 AND m.id = $3 \
                       AND m.role = 'user' AND s.user_id = $4 AND s.deleted_at IS NULL \
                       AND (s.expires_at IS NULL OR s.expires_at > now())",
                )
                .bind(principal.tenant_id.as_uuid())
                .bind(id)
                .bind(retry_of)
                .bind(principal.user_id.as_uuid())
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            let Some((content, request_context)) = stored else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            tx.commit()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            let ctx = request_context.map(|value| value.0).unwrap_or_default();
            body.content = content.0;
            body.prism_intent = ctx.prism_intent;
            body.prism_ids = None;
            body.prism_refs = Some(ctx.prism_refs);
            body.design_system_id = ctx.design_system_id;
            body.focus_prism = ctx.focus_prism;
            body.prisms_enabled_override = ctx.prisms_enabled;
            body.asset_selections = ctx.asset_selections;
            body.refresh_design = false;
        }
        let has_attachment_ids = body
            .attachment_ids
            .as_deref()
            .is_some_and(|ids| !ids.is_empty());
        if (body.content.trim().is_empty() && !has_attachment_ids) || body.content.contains('\0') {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if let Some(routing) = body.routing.as_deref()
            && routing != MODE_AUTO
            && routing != MODE_FIXED
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if body.run_id.is_some_and(|id| id.get_version_num() != 7) {
            return Err(ApiError::invalid(vec![FieldError::new(
                "runId",
                "invalid_value",
                "runId must be a UUID v7.",
            )]));
        }
        let validated_selections = crate::routes_assets::registration::validate_chat_selections(
            &state,
            &principal,
            id,
            body.asset_selections.as_deref(),
        )
        .await?;
        if body.asset_selections.is_some() {
            body.asset_selections = Some(validated_selections);
        }
        turn::start(turn::Turn {
            run_id: body.run_id.map_or_else(RunId::new, RunId::from_uuid),
            state,
            principal,
            session_id: id,
            body,
        })
        .await
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
