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

use super::doc_access::document_acl;
use super::dto::{
    CreateKbDocumentRequest, CreateKbRequest, KbDocumentDetailDto, KbDocumentDto, KbDocumentsPage,
    KbDto, KbPage, KbSearchRequest, KbSearchResponse, UpdateKbRequest,
};
use super::hybrid_search::{HybridSearchOptions, hybrid_kb_search};
use super::kb_evidence::{content_sha256, enqueue_deletion, find_duplicate_doc};
use super::kb_grants::{KbAccess, evaluate_kb_access, kb_visibility_summary, require_kb_access};
use super::kb_remote::normalize_job_status;
use super::retrieval::{caller_acl_principals, resolve_authorized_kb_scope, visible_kbs};
use super::{grant_creator, invalid, not_found, valid_name, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, PageQuery, internal, next_cursor, page_limit};

/// P0 availability cap: a single document can never explode page rendering or FTS payloads.
pub(super) const MAX_DOC_PAGES: i32 = 2000;

fn full_access(owner_user_id: Option<Uuid>) -> KbAccess {
    KbAccess {
        owner_user_id,
        can_view: true,
        can_edit: true,
        can_manage_access: true,
    }
}

#[derive(sqlx::FromRow)]
struct KbListRow {
    id: Uuid,
    external_kb_id: String,
    name: String,
    description: String,
    backend_kind: String,
    document_count: i64,
    created_at: DateTime<Utc>,
    owner_user_id: Option<Uuid>,
}

fn kb_dto(row: KbListRow, access: KbAccess, owned_by_me: bool, visibility: String) -> KbDto {
    KbDto {
        id: row.id,
        external_kb_id: row.external_kb_id,
        name: row.name,
        description: row.description,
        document_count: row.document_count,
        backend_kind: row.backend_kind,
        created_at: format_iso_utc(row.created_at),
        owned_by_me,
        can_edit: access.can_edit,
        can_manage_access: access.can_manage_access,
        visibility: Some(visibility),
    }
}

pub(super) const DOCUMENT_COLUMNS: &str = "id, kb_id, title, source_type, filename, content_text,
    page_count, status, error_message, external_doc_id, ingest_job_id, doc_key, doc_version,
    effective_from, effective_to, content_sha256, created_at";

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
    pub content_sha256: Option<String>,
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
            content_sha256: row.content_sha256,
            // Callers that detected a duplicate set this explicitly; a plain read has no opinion.
            duplicate_of_doc_id: None,
            created_at: format_iso_utc(row.created_at),
        }
    }
}

/// Splits content on blank lines into at least one paragraph-aware page. Paragraphs are kept
/// intact and packed towards `page_count` roughly equal character budgets; short inputs yield one
/// page, and empty inputs still yield a single (empty) page.
///
/// `pub(super)` because `kb_evidence` re-derives `pageText` from the live document when someone
/// opens an evidence receipt; both paths must slice pages identically or a quote points elsewhere.
pub(super) fn split_pages(content: &str, page_count: i32) -> Vec<String> {
    let count = usize::try_from(page_count.clamp(1, MAX_DOC_PAGES)).unwrap_or(1);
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

/// Requires at least `level` on the KB through the single KB access evaluator.
pub(super) async fn require_kb(
    tx: &mut TenantTx<'_>,
    user: UserId,
    id: Uuid,
    level: AccessLevel,
) -> Result<(), ApiError> {
    require_kb_access(tx, user, id, level).await.map(|_| ())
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
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        let limit = page_limit(query.limit);
        let rows: Vec<KbListRow> = sqlx::query_as(
            "SELECT k.id, k.external_kb_id, k.name, k.description, k.backend_kind, \
                    (SELECT count(*) FROM kb_documents d \
                      WHERE d.tenant_id = k.tenant_id AND d.kb_id = k.id \
                        AND (cardinality(d.acl_principals) = 0 OR d.acl_principals && $4)) \
                      AS document_count, \
                    k.created_at, k.owner_user_id \
             FROM knowledge_base_refs k \
             WHERE k.id = ANY($1) AND ($2::uuid IS NULL OR k.id < $2) \
             ORDER BY k.id DESC LIMIT $3",
        )
        .bind(ids)
        .bind(query.cursor)
        .bind(limit)
        .bind(&principals)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.id, limit);
        let viewer = principal.user_id.as_uuid();
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(access) = evaluate_kb_access(&mut tx, principal.user_id, row.id).await? else {
                continue;
            };
            let visibility = kb_visibility_summary(&mut tx, row.id, row.owner_user_id).await?;
            let owned_by_me = row.owner_user_id == Some(viewer);
            data.push(kb_dto(row, access, owned_by_me, visibility));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbPage { data, next_cursor }).into_response())
    }
    .await;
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
        if !valid_name(&body.name) {
            return Err(invalid());
        }
        let id = Uuid::now_v7();
        let name = body.name.trim().to_owned();
        let description = body.description.unwrap_or_default();

        // The page gate is checked BEFORE any upstream provisioning: a member whose Knowledge page
        // is switched off must not be able to create a remote collection as a side effect.
        {
            let mut gate_tx = tenant_tx(&state, &principal).await?;
            require_member_feature(&mut gate_tx, principal.user_id, WorkspaceFeature::Knowledge)
                .await?;
            gate_tx.commit().await.map_err(|_| internal())?;
        }

        // The remote collection is server-owned: a client-supplied `externalKbId` can never point
        // two tenants at the same `rantai-kb` collection. Provision strictly OUTSIDE `TenantTx`.
        let (external_id, backend_kind) = if let Some(rkb) = state.rantai_kb.as_ref() {
            let remote = rkb
                .create_kb(&name, &description)
                .await
                .map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))?;
            (remote.id, "rantai_kb".to_owned())
        } else {
            match body.external_kb_id {
                Some(explicit) if !explicit.trim().is_empty() => (explicit, "local".to_owned()),
                _ => (format!("kb_{id}"), "local".to_owned()),
            }
        };

        let mut tx = tenant_tx(&state, &principal).await?;
        let row: KbListRow = sqlx::query_as(
            "INSERT INTO knowledge_base_refs \
               (id, tenant_id, external_kb_id, name, description, backend_kind, owner_user_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             RETURNING id, external_kb_id, name, description, backend_kind, 0::bigint AS document_count, \
                       created_at, owner_user_id",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(external_id)
        .bind(name)
        .bind(description)
        .bind(backend_kind)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        grant_creator(&mut tx, principal.user_id, "kb", id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((
            StatusCode::CREATED,
            Json(kb_dto(
                row,
                full_access(Some(principal.user_id.as_uuid())),
                true,
                "private".to_owned(),
            )),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/kb/{id}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateKbRequest,
    responses((status = 200, body = KbDto), (status = 400), (status = 403), (status = 404))
)]
async fn update_kb(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateKbRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.as_deref().map(str::trim).map(ToOwned::to_owned);
        if body.name.is_some() && name.as_deref().is_none_or(|n| !valid_name(n)) {
            return Err(invalid());
        }
        let description = body.description.map(|d| d.trim().to_owned());
        if description
            .as_deref()
            .is_some_and(|d| d.chars().count() > 2000)
        {
            return Err(invalid());
        }
        if name.is_none() && description.is_none() {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Knowledge).await?;
        let access = require_kb_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        let row: KbListRow = sqlx::query_as(
            "UPDATE knowledge_base_refs \
             SET name = COALESCE($2, name), description = COALESCE($3, description) \
             WHERE id = $1 \
             RETURNING id, external_kb_id, name, description, backend_kind, \
                       (SELECT count(*) FROM kb_documents d \
                         WHERE d.kb_id = knowledge_base_refs.id \
                           AND (cardinality(d.acl_principals) = 0 OR d.acl_principals && $4)) \
                         AS document_count, \
                       created_at, owner_user_id",
        )
        .bind(id)
        .bind(name)
        .bind(description)
        .bind(&principals)
        .fetch_optional(tx.conn())
        .await
        .map_err(write_error)?
        .ok_or_else(not_found)?;
        let visibility = kb_visibility_summary(&mut tx, id, row.owner_user_id).await?;
        let owned_by_me = row.owner_user_id == Some(principal.user_id.as_uuid());
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(kb_dto(row, access, owned_by_me, visibility)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/kb/{id}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403), (status = 404))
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
        let upstream = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Knowledge).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT external_kb_id, backend_kind FROM knowledge_base_refs WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            row.ok_or_else(not_found)?
        };
        // Remote first: committing the local delete while leaving the upstream collection alive
        // would make the KB unreachable from our side but still searchable by anyone holding the
        // remote id. A `404` is already-deleted and is treated as success by the KB client. Any
        // other failure is queued in the outbox instead of blocking the local delete forever.
        let remote_error = if upstream.1 == "rantai_kb" {
            match state.rantai_kb.as_ref() {
                Some(rkb) => rkb.delete_kb(&upstream.0).await.err(),
                None => None,
            }
        } else {
            None
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        if let Some(err) = remote_error {
            enqueue_deletion(
                &mut tx,
                "kb",
                id,
                // The KB row is about to disappear, so this id no longer resolves through a route.
                // It is kept for an operator sweep and to make the dead collection identifiable.
                Some(id),
                &upstream.0,
                None,
                &format!("delete_kb: {err:?}"),
            )
            .await?;
        }
        let deleted: Option<(Uuid,)> =
            sqlx::query_as("DELETE FROM knowledge_base_refs WHERE id = $1 RETURNING id")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        if deleted.is_none() {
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
        require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        let limit = page_limit(query.limit);
        let rows: Vec<DocumentRow> = sqlx::query_as(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM kb_documents
             WHERE kb_id = $1 AND ($2::uuid IS NULL OR id < $2)
               AND (cardinality(acl_principals) = 0 OR acl_principals && $4)
             ORDER BY id DESC LIMIT $3"
        ))
        .bind(id)
        .bind(query.cursor)
        .bind(limit)
        .bind(&principals)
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
        require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        let row: DocumentRow = sqlx::query_as::<_, DocumentRow>(&format!(
            "SELECT {DOCUMENT_COLUMNS} FROM kb_documents
             WHERE kb_id = $1 AND id = $2
               AND (cardinality(acl_principals) = 0 OR acl_principals && $3)"
        ))
        .bind(id)
        .bind(doc_id)
        .bind(&principals)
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
            || !(1..=MAX_DOC_PAGES).contains(&page_count)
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
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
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
        let filename = body.filename.unwrap_or_else(|| {
            if source_type == "markdown" {
                format!("{doc_id}.md")
            } else {
                format!("{doc_id}.txt")
            }
        });

        // Also index pasted documents into rantai-kb OUTSIDE TenantTx when the KB is remote.
        // The local row mirrors what actually happened upstream instead of claiming `ready`.
        let (external_doc_id, ingest_job_id, status, error_message) = if backend_kind == "rantai_kb"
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
                    doc_key: body
                        .doc_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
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
                Ok(ingest) => (
                    Some(ingest.id),
                    Some(ingest.job_id),
                    normalize_job_status(&ingest.status).to_owned(),
                    None,
                ),
                Err(_) => (
                    None,
                    None,
                    "failed".to_owned(),
                    Some("rantai-kb ingest failed".to_owned()),
                ),
            }
        } else {
            (None, None, "ready".to_owned(), None)
        };

        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        // Dedupe is checked before the insert: computing it afterwards would race a concurrent
        // paste and always report `None` on the first duplicate.
        let sha = content_sha256(&body.content_text);
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        let duplicate_of = find_duplicate_doc(&mut tx, id, &sha, &principals).await?;
        let row: DocumentRow = sqlx::query_as(&format!(
            "INSERT INTO kb_documents (id, tenant_id, kb_id, title, source_type, filename,
                                       content_text, page_count, status, error_message,
                                       external_doc_id, ingest_job_id, doc_key, doc_version,
                                       effective_from, effective_to, content_sha256)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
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
        .bind(status)
        .bind(error_message)
        .bind(external_doc_id)
        .bind(ingest_job_id)
        .bind(
            body.doc_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
        .bind(
            body.doc_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
        .bind(effective_from)
        .bind(effective_to)
        .bind(&sha)
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        tx.commit().await.map_err(|_| internal())?;
        let mut dto = KbDocumentDto::from(row);
        dto.duplicate_of_doc_id = duplicate_of;
        Ok((StatusCode::CREATED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/kb/{id}/documents/{docId}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 204), (status = 403), (status = 404))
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
        // Both ids come from one query: `external_kb_id` is only needed to build a resumable
        // outbox row if the upstream delete below fails.
        let (external_doc_id, external_kb_id): (Option<String>, String) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let principals =
                caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                    .await?;
            // An editor without the document ACL cannot delete a document they cannot read. Asked
            // here, before the upstream copy is touched.
            let row: Option<(Option<String>, String)> = sqlx::query_as(&format!(
                "SELECT d.external_doc_id, k.external_kb_id FROM kb_documents d \
                 JOIN knowledge_base_refs k ON k.id = d.kb_id \
                 WHERE d.kb_id = $1 AND d.id = $2 AND {}",
                document_acl("$3")
            ))
            .bind(id)
            .bind(doc_id)
            .bind(&principals)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            row.ok_or_else(not_found)?
        };
        // Upstream first: a `404` upstream is already-deleted. A genuine failure keeps the local
        // delete (the user asked for the document to disappear) but queues the remote one in
        // `kb_deletion_outbox`, so `POST /v1/kb/{id}/reconcile` can finish the job later.
        let remote_error = match (state.rantai_kb.as_ref(), external_doc_id.as_deref()) {
            (Some(rkb), Some(ext_id)) => rkb.delete_document(ext_id).await.err(),
            _ => None,
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        if let Some(err) = remote_error {
            enqueue_deletion(
                &mut tx,
                "document",
                doc_id,
                Some(id),
                &external_kb_id,
                external_doc_id.as_deref(),
                &format!("delete_document: {err:?}"),
            )
            .await?;
        }
        let deleted = sqlx::query("DELETE FROM kb_documents WHERE kb_id = $1 AND id = $2")
            .bind(id)
            .bind(doc_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?
            .rows_affected();
        if deleted == 0 {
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
            &principal.actor(),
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
        .routes(routes!(update_kb, delete_kb))
        .routes(routes!(list_documents, create_document))
        .routes(routes!(get_document, delete_document))
        .routes(routes!(search_kbs))
}
