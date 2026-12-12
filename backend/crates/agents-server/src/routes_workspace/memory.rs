//! Claude-style structured 5-section Memory & Personalization routes.
//!
//! Security guarantees:
//! - Every DB write checks `tx.commit().await` before returning success.
//! - Project-scoped reads (`projectId` or `includeAllProjects=true`) and writes re-authorize
//!   live project access on every call (revoked projects fail closed with 404 or are omitted).
//! - `DELETE /v1/memories/{id}` hard-purges plaintext from `memory_entries`.
//! - All manual and natural-language (`POST /v1/memories/command`) writes pass through
//!   `agents_memory::validate_memory_card` (anti-poisoning, URL/secret/email, sensitive-topic gate).

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use agents_memory::guard::{
    MemoryAccessContext, MemorySource, guard_memory_read, guard_memory_write,
};
use agents_memory::{MemorySection, validate_memory_card};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{
    ApiResult, CreateMemoryRequest, MemoryCommandRequest, MemoryCommandResponse, MemoryDto,
    MemoryPage, MemoryQuery, PatchMemoryRequest, PatchPersonalizationRequest, PersonalizationDto,
    internal, memory_scope, next_cursor, page_limit,
};
use super::memory_engine::run_memory_command;
use crate::AppState;
use crate::http::request_id;

mod preview;

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_memories))
        .routes(routes!(create_memory))
        .routes(routes!(patch_memory))
        .routes(routes!(delete_memory))
        .routes(routes!(memory_command))
        .routes(routes!(get_personalization))
        .routes(routes!(patch_personalization))
        .merge(preview::router())
}

#[derive(sqlx::FromRow)]
pub(crate) struct MemoryRow {
    pub id: Uuid,
    pub project_id: Option<Uuid>,
    pub project_name: Option<String>,
    pub section: String,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub source: String,
    pub content: String,
    pub pinned: bool,
    pub is_sensitive: bool,
    pub source_chat_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub(crate) fn row_to_dto(row: MemoryRow) -> MemoryDto {
    let section = MemorySection::parse(&row.section).unwrap_or_else(|| {
        if row.project_id.is_some() {
            MemorySection::Projects
        } else {
            MemorySection::Topics
        }
    });
    MemoryDto {
        id: row.id,
        project_id: row.project_id,
        project_name: row.project_name,
        section,
        slug: row.slug,
        title: row.title,
        summary: row.summary,
        source: row.source,
        content: row.content,
        pinned: row.pinned,
        is_sensitive: row.is_sensitive,
        source_chat_id: row.source_chat_id,
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
    }
}

/// Checks whether the caller holds active View access on `project_id`, returning its name.
pub(crate) async fn verify_project_access(
    tx: &mut TenantTx<'_>,
    user: UserId,
    project_id: Uuid,
) -> Result<Option<String>, ApiError> {
    if super::project_access::evaluate_project_access(tx, user, project_id)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    sqlx::query_scalar::<_, String>(
        "SELECT name FROM projects WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(project_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

pub(crate) async fn user_sensitive_topics_enabled(
    tx: &mut TenantTx<'_>,
    user: UserId,
) -> Result<bool, ApiError> {
    let enabled: Option<bool> = sqlx::query_scalar(
        "SELECT sensitive_topics_enabled FROM user_personalization WHERE user_id = $1",
    )
    .bind(user.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(enabled.unwrap_or(false))
}

// ---------------------------------------------------------------------------
// Memory CRUD & Natural-Language Command Bar
// ---------------------------------------------------------------------------

// The list endpoint pages over `ORDER BY pinned DESC, updated_at DESC, id DESC`. The wire cursor
// is the last returned card's id; the server resolves that row's full `(pinned, updated_at, id)`
// sort key in SQL (see the row-comparison predicate below), so a tie between two cards with the
// same `updated_at` can never repeat or skip a row across pages. Keeping the token a UUID also
// keeps the existing contract/frontend generation unchanged.

#[utoipa::path(
    get,
    path = "/v1/memories",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("projectId" = Option<Uuid>, Query, description = "Project silo; omit for general memory only"),
        ("section" = Option<agents_memory::MemorySection>, Query, description = "Filter by section (you|topics|areas|people|projects)"),
        ("includeAllProjects" = Option<bool>, Query, description = "Include cards across all currently authorized projects"),
        ("q" = Option<String>, Query, description = "Case-insensitive substring filter over title, summary, and content"),
        ("limit" = Option<i64>, Query, description = "Page size (1-100)"),
        ("cursor" = Option<Uuid>, Query, description = "Last card id from the previous page (resolved to its full sort key)")
    ),
    responses(
        (status = 200, description = "Active structured memories in authorized scope(s)", body = MemoryPage),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found or access revoked")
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

        // Re-authorize project access on every read so revoked projects fail closed.
        if let Some(pid) = query.project_id
            && verify_project_access(&mut tx, principal.user_id, pid)
                .await?
                .is_none()
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }

        let include_all = query.include_all_projects.unwrap_or(false) && query.project_id.is_none();
        let search_q = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{s}%"));
        let section_str = query.section.map(|s| s.as_str().to_owned());
        let limit = page_limit(query.limit);
        let cursor = query.cursor;

        let rows = if include_all {
            sqlx::query_as::<_, MemoryRow>(
                "SELECT m.id, m.project_id, p.name AS project_name, m.section, m.slug, m.title, \
                        m.summary, m.source, m.content, m.pinned, m.is_sensitive, \
                        m.source_chat_id, m.created_at, m.updated_at \
                 FROM memory_entries m \
                 LEFT JOIN projects p ON p.tenant_id = m.tenant_id AND p.id = m.project_id \
                   AND p.deleted_at IS NULL \
                 WHERE m.user_id = $1 AND m.superseded_at IS NULL \
                   AND (m.project_id IS NULL OR ( \
                     p.id IS NOT NULL AND (p.owner_user_id = $1 OR EXISTS ( \
                       SELECT 1 FROM resource_grants g \
                       WHERE g.tenant_id = p.tenant_id \
                         AND g.resource_kind = 'project' AND g.resource_id = p.id \
                         AND ((g.principal_kind = 'user' AND g.principal_id = $1) \
                              OR (g.principal_kind = 'tenant' AND g.principal_id = g.tenant_id)))))) \
                   AND ($2::text IS NULL OR m.section = $2::text) \
                   AND ($3::text IS NULL OR m.title ILIKE $3 OR m.summary ILIKE $3 OR m.content ILIKE $3) \
                   AND ($4::uuid IS NULL OR (m.pinned, m.updated_at, m.id) < ( \
                     SELECT c.pinned, c.updated_at, c.id FROM memory_entries c \
                     WHERE c.id = $4::uuid AND c.user_id = $1 AND c.superseded_at IS NULL)) \
                 ORDER BY m.pinned DESC, m.updated_at DESC, m.id DESC LIMIT $5",
            )
            .bind(principal.user_id.as_uuid())
            .bind(section_str)
            .bind(search_q)
            .bind(cursor)
            .bind(limit)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?
        } else {
            sqlx::query_as::<_, MemoryRow>(
                "SELECT m.id, m.project_id, p.name AS project_name, m.section, m.slug, m.title, \
                        m.summary, m.source, m.content, m.pinned, m.is_sensitive, \
                        m.source_chat_id, m.created_at, m.updated_at \
                 FROM memory_entries m \
                 LEFT JOIN projects p ON p.tenant_id = m.tenant_id AND p.id = m.project_id \
                 WHERE m.user_id = $1 AND m.superseded_at IS NULL \
                   AND (($2::uuid IS NULL AND m.project_id IS NULL) OR m.project_id = $2::uuid) \
                   AND ($3::text IS NULL OR m.section = $3::text) \
                   AND ($4::text IS NULL OR m.title ILIKE $4 OR m.summary ILIKE $4 OR m.content ILIKE $4) \
                   AND ($5::uuid IS NULL OR (m.pinned, m.updated_at, m.id) < ( \
                     SELECT c.pinned, c.updated_at, c.id FROM memory_entries c \
                     WHERE c.id = $5::uuid AND c.user_id = $1 AND c.superseded_at IS NULL)) \
                 ORDER BY m.pinned DESC, m.updated_at DESC, m.id DESC LIMIT $6",
            )
            .bind(principal.user_id.as_uuid())
            .bind(query.project_id)
            .bind(section_str)
            .bind(search_q)
            .bind(cursor)
            .bind(limit)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?
        };

        let mut data = Vec::with_capacity(rows.len());
        let strict_ctx = (!include_all)
            .then(|| MemoryAccessContext::new(memory_scope(query.project_id), false));
        for row in rows {
            if let Some(ctx) = strict_ctx.as_ref() {
                let scope = memory_scope(row.project_id);
                if guard_memory_read(&scope, ctx).is_err() {
                    continue;
                }
            }
            data.push(row_to_dto(row));
        }
        tx.commit().await.map_err(|_| internal())?;
        // The cursor is the last card's id; the row-comparison predicate above resolves the full
        // `(pinned, updated_at, id)` key so tied timestamps cannot repeat or skip a card.
        Ok(Json(MemoryPage {
            next_cursor: next_cursor(&data, |row| row.id, limit),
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
        (status = 201, description = "Created or updated manual memory card", body = MemoryDto),
        (status = 400, description = "Empty, unsafe, sensitive-blocked, or mismatched scope/section"),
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
        let section = match (body.section, body.project_id) {
            (Some(MemorySection::Projects), None) => {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            (Some(sec), Some(_)) if sec != MemorySection::Projects => {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            (Some(sec), _) => sec,
            (None, Some(_)) => MemorySection::Projects,
            (None, None) => MemorySection::Topics,
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;

        let allow_sensitive = user_sensitive_topics_enabled(&mut tx, principal.user_id).await?;
        let validated = validate_memory_card(
            section,
            body.title.as_deref().unwrap_or(""),
            body.summary.as_deref().unwrap_or(""),
            &body.content,
            MemorySource::Manual,
            allow_sensitive,
        )
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;

        let project_name = match body.project_id {
            Some(project_id) => Some(
                verify_project_access(&mut tx, principal.user_id, project_id)
                    .await?
                    .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?,
            ),
            None => None,
        };

        let scope = memory_scope(body.project_id);
        let context = MemoryAccessContext::new(scope, false);
        guard_memory_write(&scope, &context).map_err(|_| internal())?;

        let pinned = body.pinned.unwrap_or(section == MemorySection::You);
        let id = Uuid::now_v7();
        let row = sqlx::query_as::<_, MemoryRow>(
            "INSERT INTO memory_entries \
               (id, tenant_id, user_id, project_id, section, slug, title, summary, source, \
                content, pinned, is_sensitive, valid_from, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'manual', $9, $10, $11, now(), now()) \
             ON CONFLICT (tenant_id, user_id, \
               COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid), section, slug) \
             WHERE superseded_at IS NULL AND slug <> '' \
             DO UPDATE SET \
               title = EXCLUDED.title, \
               summary = EXCLUDED.summary, \
               content = EXCLUDED.content, \
               source = 'manual', \
               pinned = EXCLUDED.pinned, \
               is_sensitive = EXCLUDED.is_sensitive, \
               updated_at = now() \
             RETURNING id, project_id, NULL::text AS project_name, section, slug, title, summary, \
                       source, content, pinned, is_sensitive, source_chat_id, created_at, updated_at",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .bind(validated.section.as_str())
        .bind(&validated.slug)
        .bind(&validated.title)
        .bind(&validated.summary)
        .bind(&validated.content)
        .bind(pinned)
        .bind(validated.is_sensitive)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;

        tx.commit().await.map_err(|_| internal())?;
        let mut dto = row_to_dto(row);
        dto.project_name = project_name;
        Ok((StatusCode::CREATED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch,
    path = "/v1/memories/{id}",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Memory UUID v7")),
    request_body = PatchMemoryRequest,
    responses(
        (status = 200, description = "Updated memory card", body = MemoryDto),
        (status = 400, description = "Unsafe content or invalid section transition"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Memory not found for this user")
    )
)]
async fn patch_memory(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PatchMemoryRequest>,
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

        let existing = sqlx::query_as::<_, MemoryRow>(
            "SELECT m.id, m.project_id, p.name AS project_name, m.section, m.slug, m.title, \
                    m.summary, m.source, m.content, m.pinned, m.is_sensitive, \
                    m.source_chat_id, m.created_at, m.updated_at \
             FROM memory_entries m \
             LEFT JOIN projects p ON p.tenant_id = m.tenant_id AND p.id = m.project_id \
             WHERE m.id = $1 AND m.user_id = $2 AND m.superseded_at IS NULL",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        if let Some(pid) = existing.project_id
            && verify_project_access(&mut tx, principal.user_id, pid)
                .await?
                .is_none()
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }

        let current_section =
            MemorySection::parse(&existing.section).unwrap_or(MemorySection::Topics);
        let next_section = body.section.unwrap_or(current_section);
        // Never allow moving between project silo and general sections in-place.
        if (existing.project_id.is_some() && next_section != MemorySection::Projects)
            || (existing.project_id.is_none() && next_section == MemorySection::Projects)
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let allow_sensitive = user_sensitive_topics_enabled(&mut tx, principal.user_id).await?;
        let next_title = body.title.as_deref().unwrap_or(&existing.title);
        let next_summary = body.summary.as_deref().unwrap_or(&existing.summary);
        let next_content = body.content.as_deref().unwrap_or(&existing.content);
        let validated = validate_memory_card(
            next_section,
            next_title,
            next_summary,
            next_content,
            MemorySource::Manual,
            allow_sensitive,
        )
        .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;

        let next_pinned = body.pinned.unwrap_or(existing.pinned);
        let updated = sqlx::query_as::<_, MemoryRow>(
            "UPDATE memory_entries \
             SET section = $3, slug = $4, title = $5, summary = $6, content = $7, \
                 source = 'manual', pinned = $8, is_sensitive = $9, updated_at = now() \
             WHERE id = $1 AND user_id = $2 AND superseded_at IS NULL \
             RETURNING id, project_id, NULL::text AS project_name, section, slug, title, summary, \
                       source, content, pinned, is_sensitive, source_chat_id, created_at, updated_at",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(validated.section.as_str())
        .bind(&validated.slug)
        .bind(&validated.title)
        .bind(&validated.summary)
        .bind(&validated.content)
        .bind(next_pinned)
        .bind(validated.is_sensitive)
        .fetch_optional(tx.conn())
        .await
        .map_err(|e| {
            // Slug collision with another active card in the same scope maps to 409 Conflict.
            if e.as_database_error()
                .and_then(|d| d.code())
                .as_deref()
                == Some("23505")
            {
                ApiError::new(ErrorCode::Conflict)
            } else {
                internal()
            }
        })?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        tx.commit().await.map_err(|_| internal())?;
        let mut dto = row_to_dto(updated);
        dto.project_name = existing.project_name;
        Ok(Json(dto).into_response())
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
        (status = 204, description = "Memory hard-purged"),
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
        // Hard-purge plaintext on explicit user Forget rather than retaining it in soft-deleted rows.
        let affected = sqlx::query("DELETE FROM memory_entries WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?
            .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/memories/command",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = MemoryCommandRequest,
    responses(
        (status = 200, description = "Applied natural-language memory edit command", body = MemoryCommandResponse),
        (status = 400, description = "Empty or unsafe memory command"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found")
    )
)]
async fn memory_command(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<MemoryCommandRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let response = run_memory_command(&state, &principal, body).await?;
        Ok(Json(response).into_response())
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
    bool,
    bool,
    DateTime<Utc>,
    String,
    String,
    Jsonb<Value>,
);

/// Cap on the serialized `preferencesJson` blob; it is merged on every PATCH, so an unbounded
/// blob would grow the row (and every personalization read) without limit.
const MAX_PREFERENCES_BYTES: usize = 4096;

/// `preferencesJson` must be a JSON object: the PATCH path merges it into the stored blob with
/// JSONB `||`, and a non-object (array, scalar) would replace the whole blob instead of merging.
fn valid_preferences(value: Option<&Value>) -> bool {
    value.is_none_or(|value| {
        value.is_object()
            && serde_json::to_string(value)
                .is_ok_and(|encoded| encoded.len() <= MAX_PREFERENCES_BYTES)
    })
}

const PERSONALIZATION_COLUMNS: &str = "display_role, style_preferences, memory_enabled, \
     memory_paused, reference_past_chats_enabled, sensitive_topics_enabled, updated_at, \
     nickname, work_type, preferences_json";

fn personalization_dto(row: Option<PersonalizationRow>) -> PersonalizationDto {
    match row {
        Some(row) => PersonalizationDto {
            display_role: row.0,
            style_preferences: row.1,
            memory_enabled: row.2,
            memory_paused: row.3,
            reference_past_chats_enabled: row.4,
            sensitive_topics_enabled: row.5,
            updated_at: Some(format_iso_utc(row.6)),
            nickname: row.7,
            work_type: row.8,
            preferences_json: row.9.0,
        },
        None => PersonalizationDto {
            display_role: String::new(),
            style_preferences: String::new(),
            memory_enabled: true,
            memory_paused: false,
            reference_past_chats_enabled: true,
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
        tx.commit().await.map_err(|_| internal())?;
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
            .is_some_and(|value| value.chars().count() > 120)
            || body
                .style_preferences
                .as_deref()
                .is_some_and(|value| value.chars().count() > 2000)
            || body
                .nickname
                .as_deref()
                .is_some_and(|value| value.chars().count() > 120)
            || body
                .work_type
                .as_deref()
                .is_some_and(|value| value.chars().count() > 120)
            || !valid_preferences(body.preferences_json.as_ref())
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
        // Consent history records *changes*, not state: capture the previous training opt-in so a
        // no-op save never fabricates a consent event.
        let previous_prefs: Option<Jsonb<Value>> = sqlx::query_scalar(
            "SELECT preferences_json FROM user_personalization WHERE user_id = $1",
        )
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let previous_training = previous_prefs
            .as_ref()
            .and_then(|value| value.0.get("improveModels"))
            .and_then(Value::as_bool);
        sqlx::query(
            // `preferencesJson` is merged in SQL, not replaced: two tabs (or a phone and a laptop)
            // editing different keys concurrently must both survive. `|| '{}'` keeps the stored
            // blob untouched when the request omits the field.
            // `displayRole` and the account `workType` are one user-facing value, so each write
            // fills the other when the request does not set it explicitly.
            "INSERT INTO user_personalization \
               (tenant_id, user_id, display_role, style_preferences, memory_enabled, \
                memory_paused, reference_past_chats_enabled, sensitive_topics_enabled, \
                nickname, work_type, preferences_json) \
             VALUES ($1, $2, COALESCE($3, ''), COALESCE($4, ''), COALESCE($5, true), \
                     COALESCE($6, false), COALESCE($7, true), COALESCE($8, false), \
                     COALESCE($9, ''), COALESCE($10, $3, ''), COALESCE($11, '{}'::jsonb)) \
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET \
               display_role = COALESCE($3, user_personalization.display_role), \
               style_preferences = COALESCE($4, user_personalization.style_preferences), \
               memory_enabled = COALESCE($5, user_personalization.memory_enabled), \
               memory_paused = COALESCE($6, user_personalization.memory_paused), \
               reference_past_chats_enabled = COALESCE($7, user_personalization.reference_past_chats_enabled), \
               sensitive_topics_enabled = COALESCE($8, user_personalization.sensitive_topics_enabled), \
               nickname = COALESCE($9, user_personalization.nickname), \
               work_type = COALESCE($10, $3, user_personalization.work_type), \
               preferences_json = COALESCE(user_personalization.preferences_json, '{}'::jsonb) \
                                  || COALESCE($11::jsonb, '{}'::jsonb), \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(body.display_role)
        .bind(body.style_preferences)
        .bind(body.memory_enabled)
        .bind(body.memory_paused)
        .bind(body.reference_past_chats_enabled)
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
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let current_training = row
            .as_ref()
            .and_then(|value| value.9.0.get("improveModels"))
            .and_then(Value::as_bool);
        if previous_training != current_training {
            sqlx::query(
                "INSERT INTO consent_events (id, tenant_id, user_id, consent_kind, granted) \
                 VALUES ($1, $2, $3, 'improve_models', $4)",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(current_training.unwrap_or(false))
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(personalization_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
