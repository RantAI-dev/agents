//! Chat session, message, and durable SSE replay routes (Slice P2-B).

use agents_egress::EgressPolicy;
use agents_kernel::{ApiError, ErrorCode, RunId, format_iso_utc};
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use agents_memory::guard::MemoryAccessContext;
use agents_memory::guard::{guard_memory_read, guard_memory_write};
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{
    ApiResult, ChatDetailDto, ChatMessageDto, ChatPage, ChatSessionDto, CreateChatRequest,
    INCOGNITO_TTL, PageQuery, PostMessageRequest, append_stream, chat_dto, envelope_for, frame,
    internal, memory_scope, next_cursor, page_limit, sse_response,
};
use super::stream_store::{ReplayFrame, StoreError, publish_frames, replay_after};
use crate::AppState;
use crate::http::request_id;

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_chats))
        .routes(routes!(create_chat))
        .routes(routes!(get_chat))
        .routes(routes!(post_chat_message))
        .routes(routes!(replay_chat_stream))
}

// ---------------------------------------------------------------------------
// Reply generation
// ---------------------------------------------------------------------------

/// Only literal loopback destinations are operator-explicit test/dev stubs. Every other base URL
/// goes through the DNS-pinning private-address refusal in `agents-egress`.
fn is_loopback_base_url(base_url: &str) -> bool {
    let authority = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .unwrap_or(base_url);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Resolves semantic UI model aliases (`auto`, `nano`, `swift`/`fast`, `prime`) to concrete
/// TokenHub model IDs while passing explicit catalog IDs straight through.
fn resolve_model_id(state: &AppState, requested: Option<&str>) -> String {
    let raw = requested.map(str::trim).filter(|s| !s.is_empty());
    match raw {
        None | Some("auto") => state.llm_default_model.to_string(),
        Some("nano") => std::env::var("RANTAI_LLM_NANO_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hy4-flash".to_owned()),
        Some("swift" | "fast") => std::env::var("RANTAI_LLM_SWIFT_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("RANTAI_LLM_FAST_MODEL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "deepseek-v4.1-flash-1017".to_owned()),
        Some("prime") => std::env::var("RANTAI_LLM_PRIME_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hy4".to_owned()),
        Some(explicit) => explicit.to_owned(),
    }
}

fn detect_provider_family(base_url: &str) -> &'static str {
    let lower = base_url.to_ascii_lowercase();
    if lower.contains("tencentcloudmaas.") || lower.contains("tencentmaas.") {
        "tokenhub"
    } else {
        "openai-compatible"
    }
}

/// Streams an OpenAI-compatible reply, aggregating text deltas and provider token usage. With no
/// base URL configured the deterministic echo path is preserved for local contract tests.
async fn generate_reply(
    state: &AppState,
    content: &str,
    model: Option<&str>,
) -> Result<(String, u64, u64, &'static str), ApiError> {
    let Some(base_url) = state.llm_base_url.as_deref() else {
        return Ok((format!("Echo: {content}"), 0, 0, "local"));
    };
    let model = resolve_model_id(state, model);
    let provider_family = detect_provider_family(base_url);
    let mut builder = LlmClient::builder().deadlines(state.llm_deadlines);
    if is_loopback_base_url(base_url) {
        // Explicit loopback stub for local dev / integration tests only; public destinations stay pinned.
        builder = builder.allow_loopback_for_tests();
    } else {
        builder = builder.egress_policy(EgressPolicy::default());
    }
    let client = builder.build();
    let mut request = LlmRequest::new(
        provider_family,
        model,
        base_url,
        state.llm_api_key.as_deref().unwrap_or(""),
    );
    request.messages = vec![json!({"role": "user", "content": content})];
    let mut stream = client.stream(request, Cancel::never());
    let mut text = String::new();
    let mut input_tokens = 0;
    let mut output_tokens = 0;
    while let Some(delta) = stream.next_delta().await {
        match delta {
            Ok(LlmDelta::Done) => break,
            Ok(LlmDelta::Text(part)) => text.push_str(&part),
            Ok(LlmDelta::Usage(usage)) => {
                input_tokens = usage.input_tokens;
                output_tokens = usage.output_tokens;
            }
            Ok(LlmDelta::ToolCallDelta(_)) => {}
            Err(_) => return Err(internal()),
        }
    }
    Ok((text, input_tokens, output_tokens, provider_family))
}

// ---------------------------------------------------------------------------
// Chats & durable streams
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
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<Uuid>,
                bool,
                Option<DateTime<Utc>>,
                DateTime<Utc>,
                DateTime<Utc>,
            ),
        >(
            "SELECT id, title, project_id, is_incognito, expires_at, created_at, updated_at \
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
        let _ = tx.commit().await;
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
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        if let Some(project_id) = body.project_id {
            let found = sqlx::query_scalar::<_, Uuid>(
                "SELECT p.id FROM projects p \
                 WHERE p.id = $1 AND p.deleted_at IS NULL \
                   AND (p.owner_user_id = $2 OR EXISTS ( \
                     SELECT 1 FROM resource_grants g \
                     WHERE g.tenant_id = p.tenant_id \
                       AND g.resource_kind = 'project' \
                       AND g.resource_id = p.id \
                       AND ((g.principal_kind = 'user' AND g.principal_id = $2) \
                            OR g.principal_kind = 'tenant')))",
            )
            .bind(project_id)
            .bind(principal.user_id.as_uuid())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            if found.is_none() {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
        }
        let is_incognito = body.is_incognito.unwrap_or(false);
        let expires_at = is_incognito.then(|| Utc::now() + chrono::TimeDelta::hours(INCOGNITO_TTL));
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, project_id, title, is_incognito, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .bind(body.title.unwrap_or_default())
        .bind(is_incognito)
        .bind(expires_at)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        let row = sqlx::query_as::<_, (
            Uuid,
            String,
            Option<Uuid>,
            bool,
            Option<DateTime<Utc>>,
            DateTime<Utc>,
            DateTime<Utc>,
        )>(
            "SELECT id, title, project_id, is_incognito, expires_at, created_at, updated_at \
             FROM chat_sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let _ = tx.commit().await;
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
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        let session = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<Uuid>,
                bool,
                Option<DateTime<Utc>>,
                DateTime<Utc>,
                DateTime<Utc>,
            ),
        >(
            "SELECT id, title, project_id, is_incognito, expires_at, created_at, updated_at \
             FROM chat_sessions \
             WHERE id = $1 AND deleted_at IS NULL AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let rows = sqlx::query_as::<_, (Uuid, i64, String, Jsonb<String>, bool, DateTime<Utc>)>(
            "SELECT id, seq, role, content, exclude_from_memory, created_at \
             FROM chat_messages WHERE session_id = $1 ORDER BY seq ASC",
        )
        .bind(id)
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
            })
            .collect();
        let _ = tx.commit().await;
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
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        if body.content.trim().is_empty() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let (project_id, is_incognito) = {
            let mut read_tx = pool
                .begin_tenant(principal.tenant_id, Some(principal.user_id))
                .await
                .map_err(|_| internal())?;
            let session = sqlx::query_as::<_, (Option<Uuid>, bool)>(
                "SELECT project_id, is_incognito FROM chat_sessions \
                 WHERE id = $1 AND deleted_at IS NULL AND (expires_at IS NULL OR expires_at > now())",
            )
            .bind(id)
            .fetch_optional(read_tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
            let _ = read_tx.rollback().await;
            session
        };
        let scope = memory_scope(project_id);
        let context = MemoryAccessContext::new(scope, is_incognito);
        if !is_incognito {
            guard_memory_read(&scope, &context).map_err(|_| internal())?;
            guard_memory_write(&scope, &context).map_err(|_| internal())?;
        }

        // Run outbound LLM call outside any DB transaction so connections are never held across I/O.
        let (raw_reply, input_tokens, output_tokens, provider_family) =
            generate_reply(&state, &body.content, body.model.as_deref()).await?;
        let reply = sanitize_markdown_images(&raw_reply, &state.image_proxy_prefix);
        let safe_user_text = sanitize_markdown_images(&body.content, &state.image_proxy_prefix);

        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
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

        for (seq, role, content) in [
            (next_seq, "user", safe_user_text.clone()),
            (next_seq + 1, "assistant", reply.clone()),
        ] {
            sqlx::query(
                "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, exclude_from_memory) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(seq)
            .bind(role)
            .bind(Jsonb(content))
            .bind(is_incognito)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }

        // Incognito suppresses memory reads/writes and caller-safe usage telemetry entirely.
        if !is_incognito {
            let catalog_model = body
                .model
                .clone()
                .unwrap_or_else(|| state.llm_default_model.to_string());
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
            .bind(catalog_model)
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
        let _ = tx.commit().await;

        // The hidden RunStarted event is the resume sentinel for clients without Last-Event-ID.
        // On the Redis path no in-memory history is written, so a fresh pod's replay depends only
        // on the shared stream store.
        let kinds = [
            StreamEventKind::RunStarted,
            StreamEventKind::MessageDelta {
                text: safe_user_text,
            },
            StreamEventKind::MessageDelta { text: reply },
            StreamEventKind::RunCompleted,
        ];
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

#[utoipa::path(
    get,
    path = "/v1/chats/{id}/runs/{runId}/stream",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("runId" = Uuid, Path, description = "Chat run UUID v7")
    ),
    responses(
        (status = 200, description = "SSE frames after Last-Event-ID", body = String),
        (status = 400, description = "Malformed Last-Event-ID cursor"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Run not found for this chat and user")
    )
)]
async fn replay_chat_stream(
    State(state): State<AppState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        let found = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM chat_runs WHERE id = $1 AND session_id = $2 AND user_id = $3",
        )
        .bind(run_id)
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if found.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let _ = tx.commit().await;

        let typed_run = RunId::from_uuid(run_id);
        let last_event_id = headers
            .get("last-event-id")
            .and_then(|value| value.to_str().ok());
        let cursor = match last_event_id {
            Some(raw) => {
                let (run, _) = raw
                    .rsplit_once(':')
                    .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
                if run != run_id.to_string() {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
                raw.to_owned()
            }
            None => format!("{run_id}:0"),
        };
        let outcome = replay_after(state.redis_url.as_deref(), typed_run, Some(&cursor))
            .await
            .map_err(|err| match err {
                StoreError::InvalidCursor => ApiError::new(ErrorCode::InvalidRequest),
                StoreError::NotFound => ApiError::new(ErrorCode::NotFound),
                StoreError::InvalidUrl
                | StoreError::Transport
                | StoreError::Protocol
                | StoreError::Redis => internal(),
            })?;
        let body = outcome.events.iter().map(frame).collect();
        Ok(sse_response(body, typed_run))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{detect_provider_family, resolve_model_id};
    use crate::AppState;

    #[test]
    fn tokenhub_provider_detection_and_model_aliases_resolve_cleanly() {
        assert_eq!(
            detect_provider_family("https://tokenhub-intl.tencentcloudmaas.com/v1"),
            "tokenhub"
        );
        assert_eq!(
            detect_provider_family("https://tokenhub.tencentmaas.com/v1"),
            "tokenhub"
        );
        assert_eq!(
            detect_provider_family("https://api.openai.com/v1"),
            "openai-compatible"
        );

        let state = AppState {
            llm_default_model: Arc::from("hy4-flash"),
            ..AppState::default()
        };
        assert_eq!(resolve_model_id(&state, None), "hy4-flash");
        assert_eq!(resolve_model_id(&state, Some("auto")), "hy4-flash");
        assert_eq!(resolve_model_id(&state, Some("nano")), "hy4-flash");
        assert_eq!(
            resolve_model_id(&state, Some("swift")),
            "deepseek-v4.1-flash-1017"
        );
        assert_eq!(resolve_model_id(&state, Some("prime")), "hy4");
        for explicit in [
            "mimo-v2.6-pro",
            "kimi-k3.1-pro",
            "glm-5.3",
            "glm-5.3-flash",
            "minimax-m3.1-flash",
            "minimax-m3",
        ] {
            assert_eq!(resolve_model_id(&state, Some(explicit)), explicit);
        }
    }
}
