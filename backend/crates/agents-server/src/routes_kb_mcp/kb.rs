//! Knowledge base and document lifecycle, plus hybrid retrieval.

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kb::KbScope;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use agents_worker::kb_deletions::Pick;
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
use super::kb_deletion_queue::{discard_remote, finish_now, queue_document, queue_kb};
use super::kb_grants::{KbAccess, evaluate_kb_access, kb_visibility_summary, require_kb_access};
use super::kb_indexing::{KbBackend, NewDocument, index_text, store_document, to_the_end};
use super::kb_local_reader::split_pages;
use super::kb_reindex::document_of_job;
use super::kb_remote::{filled, parse_optional_rfc3339};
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
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Knowledge).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        let queued = queue_kb(&mut tx, id).await?;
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
        // Only the collection: a base can hold thousands of documents, and the caller is waiting.
        if let Some(entry) = queued {
            finish_now(&state, &principal, Pick::Entry(entry)).await;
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
        let effective_from = parse_optional_rfc3339(body.effective_from.as_deref())?;
        let effective_to = parse_optional_rfc3339(body.effective_to.as_deref())?;

        let mut tx = tenant_tx(&state, &principal).await?;
        let backend = KbBackend::editable(&mut tx, &principal, id).await?;
        tx.commit().await.map_err(|_| internal())?;

        let doc_id = Uuid::now_v7();
        let title = body.title.trim().to_owned();
        let filename = body.filename.unwrap_or_else(|| {
            if source_type == "markdown" {
                format!("{doc_id}.md")
            } else {
                format!("{doc_id}.txt")
            }
        });

        let document = NewDocument {
            id: doc_id,
            title,
            source_type: source_type.to_owned(),
            filename,
            content_text: body.content_text,
            page_count,
            doc_key: filled(body.doc_key),
            doc_version: filled(body.doc_version),
            effective_from,
            effective_to,
            acl_principals: Vec::new(),
            table_privacy: None,
        };
        let dto = to_the_end(async move {
            let indexed = index_text(&state, &backend, &document).await;
            store_document(&state, &principal, id, &backend, &document, indexed).await
        })
        .await?;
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
        let mut tx = tenant_tx(&state, &principal).await?;
        let backend = KbBackend::editable(&mut tx, &principal, id).await?;
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        // An editor without the document ACL cannot delete a document they cannot read.
        let deleted: Option<(Option<String>, Option<String>)> = sqlx::query_as(&format!(
            "DELETE FROM kb_documents WHERE tenant_id = $1 AND kb_id = $2 AND id = $3 AND {} \
             RETURNING external_doc_id, ingest_job_id",
            document_acl("$4")
        ))
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(doc_id)
        .bind(&principals)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let (external_doc_id, job_id) = deleted.ok_or_else(not_found)?;
        let queued = match &external_doc_id {
            Some(remote) => {
                Some(queue_document(&mut tx, id, doc_id, &backend.external_kb_id, remote).await?)
            }
            None => None,
        };
        tx.commit().await.map_err(|_| internal())?;
        if let Some(entry) = queued {
            finish_now(&state, &principal, Pick::Entry(entry)).await;
        } else if let Some(remote) = document_of_job(&state, job_id.as_deref()).await {
            discard_remote(
                &state,
                &principal,
                id,
                doc_id,
                &backend.external_kb_id,
                &remote,
            )
            .await;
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
