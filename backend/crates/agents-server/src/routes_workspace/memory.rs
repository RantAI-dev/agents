//! Memory scope and personalization routes (Slice P2-B).

use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_memory::guard::{
    MemoryAccessContext, MemorySource, guard_memory_read, guard_memory_write,
    validate_candidate_fact,
};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{
    ApiResult, CreateMemoryRequest, MemoryDto, MemoryPage, MemoryQuery,
    PatchPersonalizationRequest, PersonalizationDto, internal, memory_scope, next_cursor,
    page_limit,
};
use crate::AppState;
use crate::http::request_id;

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_memories))
        .routes(routes!(create_memory))
        .routes(routes!(delete_memory))
        .routes(routes!(get_personalization))
        .routes(routes!(patch_personalization))
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/memories",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("projectId" = Option<Uuid>, Query, description = "Project silo; omit for general memory only"),
        ("limit" = Option<i64>, Query, description = "Page size (1-100)"),
        ("cursor" = Option<Uuid>, Query, description = "Last entry id from the previous page")
    ),
    responses(
        (status = 200, description = "Active memories in exactly one scope", body = MemoryPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_memories(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<MemoryQuery>,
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
        let rows = sqlx::query_as::<_, (Uuid, Option<Uuid>, String, String, DateTime<Utc>)>(
            "SELECT id, project_id, source, content, created_at FROM memory_entries \
             WHERE user_id = $1 AND superseded_at IS NULL \
               AND (($2::uuid IS NULL AND project_id IS NULL) OR project_id = $2::uuid) \
               AND ($3::uuid IS NULL OR id < $3::uuid) \
             ORDER BY id DESC LIMIT $4",
        )
        .bind(principal.user_id.as_uuid())
        .bind(query.project_id)
        .bind(query.cursor)
        .bind(page_limit(query.limit))
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let context = MemoryAccessContext::new(memory_scope(query.project_id), false);
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let scope = memory_scope(row.1);
            // A project entry must never be returned in a general-scope query.
            if guard_memory_read(&scope, &context).is_err() {
                continue;
            }
            data.push(MemoryDto {
                id: row.0,
                project_id: row.1,
                source: row.2,
                content: row.3,
                created_at: format_iso_utc(row.4),
            });
        }
        let _ = tx.commit().await;
        Ok(Json(MemoryPage {
            next_cursor: next_cursor(&data, |row| row.id, page_limit(query.limit)),
            data,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/memories",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateMemoryRequest,
    responses(
        (status = 201, description = "Created manual memory in the requested scope", body = MemoryDto),
        (status = 400, description = "Empty or unsafe memory fact"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found")
    )
)]
async fn create_memory(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateMemoryRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let content = validate_candidate_fact(&body.content, MemorySource::Manual)
            .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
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
        let scope = memory_scope(body.project_id);
        let context = MemoryAccessContext::new(scope, false);
        guard_memory_write(&scope, &context).map_err(|_| internal())?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO memory_entries (id, tenant_id, user_id, project_id, source, content, valid_from) \
             VALUES ($1, $2, $3, $4, 'manual', $5, now())",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .bind(content.clone())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        let _ = tx.commit().await;
        Ok((
            axum::http::StatusCode::CREATED,
            Json(MemoryDto {
                id,
                project_id: body.project_id,
                source: "manual".to_owned(),
                content,
                created_at: format_iso_utc(Utc::now()),
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/memories/{id}",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Memory UUID v7")),
    responses(
        (status = 204, description = "Memory superseded"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Memory not found for this user")
    )
)]
async fn delete_memory(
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
        let affected = sqlx::query(
            "UPDATE memory_entries SET superseded_at = now() \
             WHERE id = $1 AND user_id = $2 AND superseded_at IS NULL",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let _ = tx.commit().await;
        Ok(axum::http::StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

// ---------------------------------------------------------------------------
// Personalization
// ---------------------------------------------------------------------------

type PersonalizationRow = (
    String,
    String,
    bool,
    bool,
    DateTime<Utc>,
    String,
    String,
    Jsonb<Value>,
);

const PERSONALIZATION_COLUMNS: &str = "display_role, style_preferences, memory_enabled, sensitive_topics_enabled, updated_at, \
     nickname, work_type, preferences_json";

fn personalization_dto(row: Option<PersonalizationRow>) -> PersonalizationDto {
    match row {
        Some(row) => PersonalizationDto {
            display_role: row.0,
            style_preferences: row.1,
            memory_enabled: row.2,
            sensitive_topics_enabled: row.3,
            updated_at: Some(format_iso_utc(row.4)),
            nickname: row.5,
            work_type: row.6,
            preferences_json: row.7.0,
        },
        None => PersonalizationDto {
            display_role: String::new(),
            style_preferences: String::new(),
            memory_enabled: true,
            sensitive_topics_enabled: false,
            updated_at: None,
            nickname: String::new(),
            work_type: String::new(),
            preferences_json: Value::Object(serde_json::Map::new()),
        },
    }
}

#[utoipa::path(
    get,
    path = "/v1/me/personalization",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller's personalization settings (defaults when unset)", body = PersonalizationDto),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_personalization(
    State(state): State<AppState>,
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
        let row = sqlx::query_as::<_, PersonalizationRow>(&format!(
            "SELECT {PERSONALIZATION_COLUMNS} FROM user_personalization WHERE user_id = $1"
        ))
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let _ = tx.commit().await;
        Ok(Json(personalization_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch,
    path = "/v1/me/personalization",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = PatchPersonalizationRequest,
    responses(
        (status = 200, description = "Upserted personalization settings", body = PersonalizationDto),
        (status = 400, description = "Invalid personalization fields"),
        (status = 401, description = "Authentication required")
    )
)]
async fn patch_personalization(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PatchPersonalizationRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        if body
            .display_role
            .as_deref()
            .is_some_and(|value| value.len() > 120)
            || body
                .style_preferences
                .as_deref()
                .is_some_and(|value| value.len() > 2000)
            || body.nickname.as_deref().is_some_and(|value| value.len() > 120)
            || body.work_type.as_deref().is_some_and(|value| value.len() > 120)
            || body.preferences_json.as_ref().is_some_and(|value| {
                serde_json::to_string(value).is_ok_and(|encoded| encoded.len() > 4096)
            })
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        sqlx::query(
            "INSERT INTO user_personalization \
               (tenant_id, user_id, display_role, style_preferences, memory_enabled, \
                sensitive_topics_enabled, nickname, work_type, preferences_json) \
             VALUES ($1, $2, COALESCE($3, ''), COALESCE($4, ''), COALESCE($5, true), \
                     COALESCE($6, false), COALESCE($7, ''), COALESCE($8, ''), \
                     COALESCE($9, '{}'::jsonb)) \
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET \
               display_role = COALESCE($3, user_personalization.display_role), \
               style_preferences = COALESCE($4, user_personalization.style_preferences), \
               memory_enabled = COALESCE($5, user_personalization.memory_enabled), \
               sensitive_topics_enabled = COALESCE($6, user_personalization.sensitive_topics_enabled), \
               nickname = COALESCE($7, user_personalization.nickname), \
               work_type = COALESCE($8, user_personalization.work_type), \
               preferences_json = COALESCE($9, user_personalization.preferences_json), \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.display_role)
        .bind(body.style_preferences)
        .bind(body.memory_enabled)
        .bind(body.sensitive_topics_enabled)
        .bind(body.nickname)
        .bind(body.work_type)
        .bind(body.preferences_json.map(Jsonb))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        let row = sqlx::query_as::<_, PersonalizationRow>(&format!(
            "SELECT {PERSONALIZATION_COLUMNS} FROM user_personalization WHERE user_id = $1"
        ))
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let _ = tx.commit().await;
        Ok(Json(personalization_dto(Some(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
