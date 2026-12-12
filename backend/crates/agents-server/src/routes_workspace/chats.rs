//! Chat session, message, and durable SSE replay routes (Slice P2-B).

use std::convert::Infallible;

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, RunId, format_iso_utc};
use agents_memory::guard::MemoryAccessContext;
use agents_memory::guard::{guard_memory_read, guard_memory_write};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use tokio::sync::mpsc;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

mod chat_stream;
mod message_store;

use super::chat_context::{
    ChatContext, append_sources_to_prompt, load_agent, project_instructions,
};
use super::chat_grounding::fetch_attachment_vision_parts;
use super::chat_replies::resolve_model_for_turn;
use super::common::{
    ApiResult, ChatAttachmentDto, ChatCitationDto, ChatDetailDto, ChatListQuery, ChatMessageDto,
    ChatPage, ChatRow, ChatSessionDto, CreateChatRequest, INCOGNITO_TTL, PostMessageRequest,
    UpdateChatRequest, chat_dto, memory_scope, next_cursor, page_limit, sse_stream_response,
};
use super::decision::{MODE_AUTO, MODE_FIXED, route_turn};
use super::project_access::require_project_access;
use super::project_dto::MoveChatProjectRequest;
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::kb_remote::{HybridSearchOptions, hybrid_kb_search};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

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
        type MessageRow = (
            Uuid,
            i64,
            String,
            Jsonb<String>,
            bool,
            DateTime<Utc>,
            Jsonb<Vec<ChatCitationDto>>,
            Jsonb<Vec<ChatAttachmentDto>>,
            String,
            Option<Uuid>,
            Option<String>,
            Option<String>,
        );
        let rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, seq, role, \
                    CASE WHEN status = 'retracted' THEN '\"\"'::jsonb ELSE content END, \
                    exclude_from_memory, created_at, \
                    CASE WHEN $2 THEN '[]'::jsonb ELSE citations END, \
                    attachments, status, routed_agent_id, route_step, \
                    (SELECT COALESCE(v.name, a.name) FROM agents a \
                     LEFT JOIN agent_versions v ON v.id = a.published_version_id \
                     WHERE a.id = chat_messages.routed_agent_id) \
             FROM chat_messages WHERE session_id = $1 ORDER BY seq ASC",
        )
        .bind(id)
        .bind(session.4)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let messages = rows
            .into_iter()
            .map(|row| ChatMessageDto {
                id: row.0,
                seq: row.1,
                role: row.2,
                content: row.3.0,
                exclude_from_memory: row.4,
                created_at: format_iso_utc(row.5),
                citations: row.6.0,
                attachments: row.7.0,
                status: row.8,
                routed_agent_id: row.9,
                routed_agent_name: row.11,
                route_step: row.10,
            })
            .collect();
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(ChatDetailDto {
            session: chat_dto(session),
            messages,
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
            "UPDATE chat_sessions SET title = $3, updated_at = now() \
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
        (status = 200, description = "Live SSE delta frames followed by a done frame", body = String),
        (status = 400, description = "Empty message content"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Chat not found for this user")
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
        // Routing and the L1 verdict come first, in a committed read transaction of their own, so
        // the decision call never runs while a Postgres connection is held (§5).
        let route = route_turn(&state, &principal, id, &body, &body.content).await?;
        // An Auto turn runs the agent the router chose, which is not the session's bound agent.
        let mut load_body = body.clone();
        if route.is_auto
            && let Some(agent_id) = route.agent_id
        {
            load_body.agent_id = Some(agent_id);
        }
        // Compiling is pure CPU work, deliberately before the transaction opens so a turn never holds
        // a Postgres connection while the rule set is built.
        let policy =
            super::chat_guard::compiled_policy(&state, principal.tenant_id, &route.ai_policy)
                .map_err(|()| ApiError::new(ErrorCode::Internal))?;
        let mut chat = {
            let mut read_tx = tenant_tx(&state, &principal).await?;
            let chat = ChatContext::load(
                &mut read_tx,
                principal.user_id,
                id,
                &load_body,
                route.ai_policy.clone(),
                &policy,
            )
            .await?;
            read_tx
                .commit()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            chat
        };
        if body.content.trim().is_empty() && chat.attachments.is_empty() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        // Fetch S3/local bytes for visual attachments and run hybrid KB pre-search strictly AFTER
        // releasing the DB transaction so no outbound network call holds a Postgres connection.
        if !chat.visual_refs.is_empty() {
            chat.vision_parts =
                fetch_attachment_vision_parts(&state.storage, &chat.visual_refs).await?;
        }
        // The search leaves the server before the run starts, so the run's own scan is too late.
        let input = super::chat_guard::scan_input(&policy, &body.content);
        let refused = input.blocked || route.blocked_reason.is_some();
        if !refused
            && !chat.is_incognito
            && !chat.kb_scope.is_empty()
            && !body.content.trim().is_empty()
        {
            let query: String = input.masked.trim().chars().take(1000).collect();
            let search = hybrid_kb_search(
                &state,
                &principal.actor(),
                &chat.kb_scope,
                &HybridSearchOptions {
                    query,
                    limit: 5,
                    ..HybridSearchOptions::default()
                },
            )
            .await?;
            append_sources_to_prompt(&mut chat.system_prompt, &search.hits, chat.cite_sources);
            if chat.cite_sources {
                chat.citations = search.hits;
            }
        }
        let is_incognito = chat.is_incognito;
        let scope = memory_scope(chat.project_id);
        let context = MemoryAccessContext::new(scope, is_incognito);
        if !is_incognito {
            guard_memory_read(&scope, &context).map_err(|_| ApiError::new(ErrorCode::Internal))?;
            guard_memory_write(&scope, &context).map_err(|_| ApiError::new(ErrorCode::Internal))?;
        }

        // Outbound LLM calls must not hold a tenant database connection.
        let model =
            resolve_model_for_turn(&state, chat.model.as_deref(), !chat.vision_parts.is_empty());
        let run_id = RunId::new();
        let (tx, rx) = mpsc::channel::<Result<String, Infallible>>(64);
        tokio::spawn(chat_stream::run(chat_stream::RunRequest {
            state: state.clone(),
            principal,
            session_id: id,
            content: body.content,
            chat,
            model,
            policy,
            route,
            run_id,
            tx,
        }));
        Ok(sse_stream_response(rx, run_id))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
