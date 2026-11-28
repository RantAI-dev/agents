//! Knowledge base and document lifecycle, plus hybrid retrieval.

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreateKbDocumentRequest, CreateKbRequest, KbDocumentDetailDto, KbDocumentDto, KbDocumentsPage,
    KbDto, KbPage, KbSearchRequest, KbSearchResponse,
};
use super::retrieval::{search_documents, visible_kbs};
use super::{grant_creator, invalid, not_found, valid_name, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

type KbRow = (Uuid, String, String, String, i64, DateTime<Utc>);

fn kb_dto((id, external_kb_id, name, description, document_count, created_at): KbRow) -> KbDto {
    KbDto {
        id,
        external_kb_id,
        name,
        description,
        document_count,
        created_at: format_iso_utc(created_at),
    }
}

const DOCUMENT_COLUMNS: &str = "id, kb_id, title, source_type, filename, content_text,
    page_count, status, error_message, created_at";

#[derive(sqlx::FromRow)]
struct DocumentRow {
    id: Uuid,
    kb_id: Uuid,
    title: String,
    source_type: String,
    filename: String,
    content_text: String,
    page_count: i32,
    status: String,
    error_message: Option<String>,
    created_at: DateTime<Utc>,
}

impl From<DocumentRow> for KbDocumentDto {
    fn from(row: DocumentRow) -> Self {
        Self {
            id: row.id,
            kb_id: row.kb_id,
            title: row.title,
            source_type: row.source_type,
            filename: row.filename,
            content_text: row.content_text,
            page_count: row.page_count,
            status: row.status,
            error_message: row.error_message,
            created_at: format_iso_utc(row.created_at),
        }
    }
}

/// Splits content on blank lines into at least one paragraph-aware page. Paragraphs are kept
/// intact and packed towards `page_count` roughly equal character budgets; short inputs yield one
/// page, and empty inputs still yield a single (empty) page.
fn split_pages(content: &str, page_count: i32) -> Vec<String> {
    let count = usize::try_from(page_count.max(1)).unwrap_or(1);
    let paragraphs: Vec<&str> = content
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty())
        .collect();
    if paragraphs.is_empty() {
        return vec![content.to_owned()];
    }
    let total: usize = paragraphs.iter().map(|p| p.chars().count()).sum();
    let budget = total.div_ceil(count);
    let mut pages: Vec<String> = Vec::with_capacity(count);
    let mut current = String::new();
    let mut current_len = 0usize;
    for paragraph in paragraphs {
        let len = paragraph.chars().count();
        if !current.is_empty() && current_len + len > budget && pages.len() + 1 < count {
            pages.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
            current_len += 2;
        }
        current.push_str(paragraph);
        current_len += len;
    }
    if !current.is_empty() {
        pages.push(current);
    }
    while pages.len() < count {
        pages.push(String::new());
    }
    pages.truncate(count);
    pages
}

async fn require_kb(
    tx: &mut TenantTx<'_>,
    user: UserId,
    id: Uuid,
    action: &str,
    level: AccessLevel,
) -> Result<(), ApiError> {
    let req = resource_request(user, "kb", "kb", id, action, level);
    authorize(tx, &req, ErrorCode::NotFound).await?;
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM knowledge_base_refs WHERE id = $1)")
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
    if !found {
        return Err(not_found());
    }
    Ok(())
}

#[utoipa::path(
    get, path = "/v1/kb", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = KbPage))
)]
async fn list_kbs(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let ids = visible_kbs(&mut tx, principal.user_id, &[]).await?;
        let limit = page_limit(query.limit);
        let rows: Vec<KbRow> = sqlx::query_as(
            "SELECT k.id, k.external_kb_id, k.name, k.description,
                    (SELECT count(*) FROM kb_documents d WHERE d.tenant_id = k.tenant_id AND d.kb_id = k.id),
                    k.created_at
             FROM knowledge_base_refs k
             WHERE k.id = ANY($1) AND ($2::uuid IS NULL OR k.id < $2)
             ORDER BY k.id DESC LIMIT $3",
        )
        .bind(ids).bind(query.cursor).bind(limit).fetch_all(tx.conn()).await.map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.0, limit);
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbPage { data: rows.into_iter().map(kb_dto).collect(), next_cursor }).into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateKbRequest,
    responses((status = 201, body = KbDto), (status = 400), (status = 409))
)]
async fn create_kb(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateKbRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if !valid_name(&body.name)
            || body
                .external_kb_id
                .as_deref()
                .is_some_and(|id| id.trim().is_empty())
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let id = Uuid::now_v7();
        let external_id = body.external_kb_id.unwrap_or_else(|| format!("kb_{id}"));
        let row: KbRow = sqlx::query_as(
            "INSERT INTO knowledge_base_refs (id, tenant_id, external_kb_id, name, description)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id, external_kb_id, name, description, 0::bigint, created_at",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(external_id)
        .bind(body.name.trim())
        .bind(body.description.unwrap_or_default())
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        grant_creator(&mut tx, principal.user_id, "kb", id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(kb_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/kb/{id}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404))
)]
async fn delete_kb(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, "delete", AccessLevel::Admin).await?;
        let deleted = sqlx::query("DELETE FROM knowledge_base_refs WHERE id = $1")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(not_found());
        }
        sqlx::query("DELETE FROM resource_grants WHERE resource_kind = 'kb' AND resource_id = $1")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = KbDocumentsPage), (status = 404))
)]
async fn list_documents(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, "view", AccessLevel::View).await?;
        let limit = page_limit(query.limit);
        let rows: Vec<DocumentRow> = sqlx::query_as(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM kb_documents
             WHERE kb_id = $1 AND ($2::uuid IS NULL OR id < $2) ORDER BY id DESC LIMIT $3"
        ))
        .bind(id)
        .bind(query.cursor)
        .bind(limit)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.id, limit);
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbDocumentsPage {
            data: rows.into_iter().map(Into::into).collect(),
            next_cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 200, body = KbDocumentDetailDto), (status = 404))
)]
async fn get_document(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, "view", AccessLevel::View).await?;
        let row: DocumentRow = sqlx::query_as::<_, DocumentRow>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM kb_documents WHERE kb_id = $1 AND id = $2"
        ))
        .bind(id)
        .bind(doc_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;
        let pages = split_pages(&row.content_text, row.page_count);
        let detail = KbDocumentDetailDto {
            id: row.id,
            kb_id: row.kb_id,
            title: row.title,
            source_type: row.source_type,
            filename: row.filename,
            content_text: row.content_text,
            page_count: row.page_count,
            pages,
            status: row.status,
            error_message: row.error_message,
            created_at: format_iso_utc(row.created_at),
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(detail).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/documents", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = CreateKbDocumentRequest,
    responses((status = 201, body = KbDocumentDto), (status = 400), (status = 404))
)]
async fn create_document(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateKbDocumentRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let source_type = body.source_type.as_deref().unwrap_or("document");
        let page_count = body.page_count.unwrap_or(1);
        if !valid_name(&body.title)
            || body.content_text.trim().is_empty()
            || body.content_text.chars().count() > 500_000
            || page_count < 1
            || !matches!(source_type, "document" | "markdown" | "web" | "note")
            || body.content_text.contains('\0')
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
        let row: DocumentRow = sqlx::query_as(&format!(
            "INSERT INTO kb_documents (id, tenant_id, kb_id, title, source_type, filename,
                                       content_text, page_count, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'ready') RETURNING {DOCUMENT_COLUMNS}",
        ))
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(body.title.trim())
        .bind(source_type)
        .bind(body.filename.unwrap_or_default())
        .bind(body.content_text)
        .bind(page_count)
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(KbDocumentDto::from(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/kb/{id}/documents/{docId}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 204), (status = 404))
)]
async fn delete_document(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
        let deleted = sqlx::query("DELETE FROM kb_documents WHERE kb_id = $1 AND id = $2")
            .bind(id)
            .bind(doc_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(not_found());
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb/search", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = KbSearchRequest,
    responses((status = 200, body = KbSearchResponse), (status = 400))
)]
async fn search_kbs(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<KbSearchRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.query.trim().is_empty()
            || body.query.contains('\0')
            || body.query.chars().count() > 1000
        {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let hits = search_documents(
            &mut tx,
            principal.user_id,
            body.query.trim(),
            body.kb_ids.as_deref().unwrap_or_default(),
            body.limit.unwrap_or(10).clamp(1, 50),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbSearchResponse { hits }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_kbs, create_kb))
        .routes(routes!(delete_kb))
        .routes(routes!(list_documents, create_document))
        .routes(routes!(get_document, delete_document))
        .routes(routes!(search_kbs))
}
