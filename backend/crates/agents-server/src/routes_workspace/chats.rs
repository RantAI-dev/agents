//! Chat session, message, and durable SSE replay routes (Slice P2-B).

use agents_kernel::{ApiError, ErrorCode, RunId, format_iso_utc};
use agents_memory::guard::MemoryAccessContext;
use agents_memory::guard::{guard_memory_read, guard_memory_write};
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::chat_context::{ChatContext, load_agent, project_instructions};
use super::chat_replies::{generate_reply, resolve_model_id};
use super::common::{
    ApiResult, ChatCitationDto, ChatDetailDto, ChatMessageDto, ChatPage, ChatRow, ChatSessionDto,
    CreateChatRequest, INCOGNITO_TTL, PageQuery, PostMessageRequest, append_stream, chat_dto,
    envelope_for, frame, internal, memory_scope, next_cursor, page_limit, sse_response,
};
use super::stream_store::{ReplayFrame, publish_frames};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_chats))
        .routes(routes!(create_chat))
        .routes(routes!(get_chat))
        .routes(routes!(post_chat_message))
        .merge(super::chat_replay::router())
}

// ---------------------------------------------------------------------------
// Reply generation
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/chats",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("limit" = Option<i64>, Query, description = "Page size (1-100)"),
        ("cursor" = Option<Uuid>, Query, description = "Last session id from the previous page")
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
    Query(query): Query<PageQuery>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows = sqlx::query_as::<_, ChatRow>(
            "SELECT id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at \
             FROM chat_sessions \
             WHERE user_id = $1 AND deleted_at IS NULL AND NOT is_incognito \
               AND ($2::uuid IS NULL OR id < $2::uuid) \
             ORDER BY id DESC LIMIT $3",
        )
        .bind(principal.user_id.as_uuid())
        .bind(query.cursor)
        .bind(page_limit(query.limit))
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let cursor = next_cursor(&rows, |row| row.0, page_limit(query.limit));
        let data = rows.into_iter().map(chat_dto).collect();
        tx.commit().await.map_err(|_| internal())?;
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
        let mut tx = tenant_tx(&state, &principal).await?;
        if let Some(project_id) = body.project_id {
            project_instructions(&mut tx, principal.user_id, project_id).await?;
        }
        if let Some(agent_id) = body.agent_id {
            load_agent(&mut tx, principal.user_id, agent_id).await?;
        }
        let is_incognito = body.is_incognito.unwrap_or(false);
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
        .map_err(|_| internal())?;
        let row = sqlx::query_as::<_, ChatRow>(
            "SELECT id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at \
             FROM chat_sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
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
            "SELECT id, title, project_id, agent_id, is_incognito, expires_at, created_at, updated_at \
             FROM chat_sessions \
             WHERE id = $1 AND deleted_at IS NULL AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        type MessageRow = (Uuid, i64, String, Jsonb<String>, bool, DateTime<Utc>, Jsonb<Vec<ChatCitationDto>>);
        let rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, seq, role, content, exclude_from_memory, created_at,
                    CASE WHEN $2 THEN '[]'::jsonb ELSE citations END \
             FROM chat_messages WHERE session_id = $1 ORDER BY seq ASC",
        )
        .bind(id)
        .bind(session.4)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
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
            })
            .collect();
        tx.commit().await.map_err(|_| internal())?;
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
    post,
    path = "/v1/chats/{id}/messages",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = PostMessageRequest,
    responses(
        (status = 200, description = "SSE delta frames followed by a done frame", body = String),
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
        if body.content.trim().is_empty() || body.content.contains('\0') {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let chat = {
            let mut read_tx = tenant_tx(&state, &principal).await?;
            let chat = ChatContext::load(&mut read_tx, principal.user_id, id, &body).await?;
            read_tx.commit().await.map_err(|_| internal())?;
            chat
        };
        let is_incognito = chat.is_incognito;
        let scope = memory_scope(chat.project_id);
        let context = MemoryAccessContext::new(scope, is_incognito);
        if !is_incognito {
            guard_memory_read(&scope, &context).map_err(|_| internal())?;
            guard_memory_write(&scope, &context).map_err(|_| internal())?;
        }

        // Outbound LLM calls must not hold a tenant database connection.
        let model = resolve_model_id(&state, chat.model.as_deref());
        let (raw_reply, input_tokens, output_tokens, provider_family) = generate_reply(
            &state, &body.content, &model, &chat.system_prompt, !chat.citations.is_empty(),
        ).await?;
        let reply = sanitize_markdown_images(&raw_reply, &state.image_proxy_prefix);
        let safe_user_text = sanitize_markdown_images(&body.content, &state.image_proxy_prefix);

        let mut tx = tenant_tx(&state, &principal).await?;
        // Serialize concurrent appends on the same chat session so MAX(seq)+1 never collides.
        let locked: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM chat_sessions \
             WHERE id = $1 AND deleted_at IS NULL AND (expires_at IS NULL OR expires_at > now()) \
             FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if locked.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }

        let next_seq = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let run_id = RunId::new();
        sqlx::query(
            "INSERT INTO chat_runs (id, tenant_id, session_id, user_id, status, last_seq) \
             VALUES ($1, $2, $3, $4, 'running', $5)",
        )
        .bind(run_id.as_uuid())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(next_seq.saturating_add(1))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;

        let citation_values = chat.citations.iter().map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>().map_err(|_| internal())?;
        for (seq, role, content, citations) in [
            (next_seq, "user", &safe_user_text, &[][..]),
            (next_seq + 1, "assistant", &reply, citation_values.as_slice()),
        ] {
            sqlx::query(
                "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, exclude_from_memory, citations) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(seq)
            .bind(role)
            .bind(Jsonb(content))
            .bind(is_incognito)
            .bind(Jsonb(citations))
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }

        // Incognito suppresses memory reads/writes and caller-safe usage telemetry entirely.
        if !is_incognito {
            sqlx::query(
                "INSERT INTO usage_events (id, tenant_id, user_id, run_id, provider_family, \
                 catalog_model, input_tokens, output_tokens, occurred_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(run_id.as_uuid())
            .bind(provider_family)
            .bind(model)
            .bind(i64::try_from(input_tokens).unwrap_or(0))
            .bind(i64::try_from(output_tokens).unwrap_or(0))
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
        sqlx::query(
            "UPDATE chat_runs SET status = 'completed', last_seq = $2, updated_at = now() WHERE id = $1",
        )
        .bind(run_id.as_uuid())
        .bind(next_seq.saturating_add(1))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        // The hidden RunStarted event is the resume sentinel for clients without Last-Event-ID.
        // On the Redis path no in-memory history is written, so a fresh pod's replay depends only
        // on the shared stream store.
        let mut kinds = vec![
            StreamEventKind::RunStarted,
            StreamEventKind::MessageDelta {
                text: safe_user_text,
            },
            StreamEventKind::MessageDelta { text: reply },
        ];
        if !citation_values.is_empty() {
            kinds.push(StreamEventKind::Citations { citations: citation_values });
        }
        kinds.push(StreamEventKind::RunCompleted);
        let envelopes: Vec<StreamEventEnvelope> = match state.redis_url.as_deref() {
            Some(url) => {
                let built: Vec<StreamEventEnvelope> = kinds
                    .into_iter()
                    .enumerate()
                    .map(|(index, kind)| {
                        envelope_for(run_id, u64::try_from(index).unwrap_or(0), kind)
                    })
                    .collect();
                let frames: Vec<ReplayFrame> = built.iter().map(ReplayFrame::from_envelope).collect();
                publish_frames(Some(url), run_id, &frames)
                    .await
                    .map_err(|_| internal())?;
                built
            }
            None => kinds
                .into_iter()
                .map(|kind| append_stream(run_id, kind))
                .collect(),
        };
        let body = envelopes.iter().map(frame).collect::<String>();
        Ok(sse_response(body, run_id))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
