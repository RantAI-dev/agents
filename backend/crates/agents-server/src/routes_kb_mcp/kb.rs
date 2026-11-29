//! Knowledge base and document lifecycle, plus hybrid retrieval.

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kb::{KbScope, RemoteUploadOptions};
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
use super::kb_remote::{HybridSearchOptions, hybrid_kb_search};
use super::retrieval::{resolve_authorized_kb_scope, visible_kbs};
use super::{grant_creator, invalid, not_found, valid_name, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

type KbRow = (Uuid, String, String, String, String, i64, DateTime<Utc>);

fn kb_dto(
    (id, external_kb_id, name, description, backend_kind, document_count, created_at): KbRow,
) -> KbDto {
    KbDto {
        id,
        external_kb_id,
        name,
        description,
        document_count,
        backend_kind,
        created_at: format_iso_utc(created_at),
    }
}

pub(super) const DOCUMENT_COLUMNS: &str = "id, kb_id, title, source_type, filename, content_text,
    page_count, status, error_message, external_doc_id, ingest_job_id, doc_key, doc_version,
    effective_from, effective_to, created_at";

#[derive(sqlx::FromRow)]
pub(super) struct DocumentRow {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub title: String,
    pub source_type: String,
    pub filename: String,
    pub content_text: String,
    pub page_count: i32,
    pub status: String,
    pub error_message: Option<String>,
    pub external_doc_id: Option<String>,
    pub ingest_job_id: Option<String>,
    pub doc_key: Option<String>,
    pub doc_version: Option<String>,
    pub effective_from: Option<DateTime<Utc>>,
    pub effective_to: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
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
            external_doc_id: row.external_doc_id,
            ingest_job_id: row.ingest_job_id,
            doc_key: row.doc_key,
            doc_version: row.doc_version,
            effective_from: row.effective_from.map(format_iso_utc),
            effective_to: row.effective_to.map(format_iso_utc),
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

pub(super) async fn require_kb(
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
            "SELECT k.id, k.external_kb_id, k.name, k.description, k.backend_kind,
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
        let id = Uuid::now_v7();
        let name = body.name.trim().to_owned();
        let description = body.description.unwrap_or_default();

        // Provision upstream rantai-kb collection strictly OUTSIDE TenantTx when configured.
        let (external_id, backend_kind) = match (body.external_kb_id, state.rantai_kb.as_ref()) {
            (Some(explicit), Some(_)) => (explicit, "rantai_kb".to_owned()),
            (Some(explicit), None) => (explicit, "local".to_owned()),
            (None, Some(rkb)) => {
                let remote = rkb
                    .create_kb(&name, &description)
                    .await
                    .map_err(|_| internal())?;
                (remote.id, "rantai_kb".to_owned())
            }
            (None, None) => (format!("kb_{id}"), "local".to_owned()),
        };

        let mut tx = tenant_tx(&state, &principal).await?;
        let row: KbRow = sqlx::query_as(
            "INSERT INTO knowledge_base_refs (id, tenant_id, external_kb_id, name, description, backend_kind)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, external_kb_id, name, description, backend_kind, 0::bigint, created_at",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(external_id)
        .bind(name)
        .bind(description)
        .bind(backend_kind)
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
        let (external_kb_id, backend_kind): (String, String) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, "delete", AccessLevel::Admin).await?;
            let deleted: Option<(String, String)> = sqlx::query_as(
                "DELETE FROM knowledge_base_refs WHERE id = $1 RETURNING external_kb_id, backend_kind",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some(pair) = deleted else {
                return Err(not_found());
            };
            sqlx::query(
                "DELETE FROM resource_grants WHERE resource_kind = 'kb' AND resource_id = $1",
            )
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            pair
        };
        if backend_kind == "rantai_kb"
            && let Some(rkb) = state.rantai_kb.as_ref()
        {
            let _ = rkb.delete_kb(&external_kb_id).await;
        }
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
            external_doc_id: row.external_doc_id,
            ingest_job_id: row.ingest_job_id,
            doc_key: row.doc_key,
            doc_version: row.doc_version,
            effective_from: row.effective_from.map(format_iso_utc),
            effective_to: row.effective_to.map(format_iso_utc),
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
        let effective_from = match body
            .effective_from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => Some(
                DateTime::parse_from_rfc3339(s)
                    .map(|dt| dt.with_timezone(&Utc))
                    .map_err(|_| invalid())?,
            ),
            None => None,
        };
        let effective_to = match body
            .effective_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => Some(
                DateTime::parse_from_rfc3339(s)
                    .map(|dt| dt.with_timezone(&Utc))
                    .map_err(|_| invalid())?,
            ),
            None => None,
        };

        let (external_kb_id, backend_kind): (String, String) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
            let row = sqlx::query_as(
                "SELECT external_kb_id, backend_kind FROM knowledge_base_refs WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(not_found)?;
            tx.commit().await.map_err(|_| internal())?;
            row
        };

        let doc_id = Uuid::now_v7();
        let title = body.title.trim().to_owned();
        let filename = body
            .filename
            .unwrap_or_else(|| {
                if source_type == "markdown" {
                    format!("{doc_id}.md")
                } else {
                    format!("{doc_id}.txt")
                }
            });

        // Also index pasted documents into rantai-kb OUTSIDE TenantTx when the KB is remote.
        let (external_doc_id, ingest_job_id) = if backend_kind == "rantai_kb"
            && let Some(rkb) = state.rantai_kb.as_ref()
        {
            let kb_ids = vec![external_kb_id];
            let ext_ref = doc_id.to_string();
            let eff_from_str = effective_from.map(format_iso_utc);
            let eff_to_str = effective_to.map(format_iso_utc);
            let upload_name = if filename.contains('.') {
                filename.clone()
            } else {
                format!("{filename}.md")
            };
            match rkb
                .upload_document(&RemoteUploadOptions {
                    filename: &upload_name,
                    bytes: body.content_text.as_bytes(),
                    title: Some(&title),
                    knowledge_base_ids: &kb_ids,
                    external_ref: Some(&ext_ref),
                    doc_key: body.doc_key.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    version: body
                        .doc_version
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    effective_from: eff_from_str.as_deref(),
                    effective_to: eff_to_str.as_deref(),
                    acl_principals: &[],
                    table_privacy: None,
                })
                .await
            {
                Ok(ingest) => (Some(ingest.id), Some(ingest.job_id)),
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
        let row: DocumentRow = sqlx::query_as(&format!(
            "INSERT INTO kb_documents (id, tenant_id, kb_id, title, source_type, filename,
                                       content_text, page_count, status, external_doc_id,
                                       ingest_job_id, doc_key, doc_version, effective_from, effective_to)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'ready', $9, $10, $11, $12, $13, $14)
             RETURNING {DOCUMENT_COLUMNS}",
        ))
        .bind(doc_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(&title)
        .bind(source_type)
        .bind(filename)
        .bind(body.content_text)
        .bind(page_count)
        .bind(external_doc_id)
        .bind(ingest_job_id)
        .bind(body.doc_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(
            body.doc_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
        .bind(effective_from)
        .bind(effective_to)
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
        let external_doc_id: Option<String> = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, "edit", AccessLevel::Edit).await?;
            let deleted: Option<(Option<String>,)> = sqlx::query_as(
                "DELETE FROM kb_documents WHERE kb_id = $1 AND id = $2 RETURNING external_doc_id",
            )
            .bind(id)
            .bind(doc_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some((ext,)) = deleted else {
                return Err(not_found());
            };
            tx.commit().await.map_err(|_| internal())?;
            ext
        };
        if let (Some(rkb), Some(ext_id)) = (state.rantai_kb.as_ref(), external_doc_id.as_deref()) {
            let _ = rkb.delete_document(ext_id).await;
        }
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
        let kb_scope = match body.kb_ids {
            Some(ids) => KbScope::Only(ids),
            None => KbScope::AllVisible,
        };
        let authorized = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let scope = resolve_authorized_kb_scope(&mut tx, principal.user_id, &kb_scope).await?;
            tx.commit().await.map_err(|_| internal())?;
            scope
        };
        let res = hybrid_kb_search(
            &state,
            &principal,
            &authorized,
            &HybridSearchOptions {
                query: body.query.trim().to_owned(),
                limit: body.limit.unwrap_or(10).clamp(1, 50),
                max_per_document: body.max_per_document,
                as_of: body.as_of,
                include_history: body.include_history,
                ..HybridSearchOptions::default()
            },
        )
        .await?;
        Ok(Json(KbSearchResponse {
            hits: res.hits,
            confidence: res.confidence,
            degrades: res.degrades,
            multi_version_warning: res.multi_version_warning,
            tables: res.tables,
            backend: res.backend,
        })
        .into_response())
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
