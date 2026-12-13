//! Wave 2 — verifiable evidence, document version timeline, KB diagnostics, reconcile & reindex.
//!
//! Two rules drive this file:
//!
//! 1. **A cached quote is not a permission.** `kb_evidence_items` stores the text a model cited.
//!    Reading it re-checks the KB grant AND the document ACL on every request, so revoking either
//!    one, or deleting the document that carries the ACL, makes the receipt unreadable instead of
//!    leaving a copy of the document outside the ACL.
//! 2. **A failed upstream delete is work, not an error to swallow.** Deletes that cannot reach
//!    `rantai-kb` land in `kb_deletion_outbox` and are drained by `POST /v1/kb/{id}/reconcile`.

use std::fmt::Write as _;

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::doc_access::document_acl;
use super::dto::{
    EvidenceDetailDto, KbDiagnosticsDto, KbDocumentDto, KbDocumentVersionDto,
    KbDocumentVersionsResponse, KbReconcileResponse,
};
use super::kb::{DOCUMENT_COLUMNS, DocumentRow, MAX_DOC_PAGES, require_kb, split_pages};
use super::kb_grants::require_kb_access;
use super::kb_remote::MAX_KB_RAW_FILE_BYTES;
use super::not_found;
use super::retrieval::caller_acl_principals;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, ChatCitationDto, internal};

/// A single reconcile pass is bounded so one tenant cannot pin a request for minutes.
const MAX_RECONCILE_BATCH: i64 = 200;

/// Lowercase hex SHA-256, the wire form stored in `kb_documents.content_sha256`.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        // `write!` into a pre-sized String cannot fail for hex digits.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Hashes the text that is actually stored in `content_text`, so a paste and an upload of the same
/// file agree on the duplicate key. Hashing raw bytes instead would make the two paths disagree.
pub(super) fn content_sha256(content: &str) -> String {
    sha256_hex(content.as_bytes())
}

/// Hashes the stored content and resolves the sibling document it duplicates, if any. Every write
/// path (paste, upload, connector sync) goes through this so two paths cannot disagree on the key.
pub(super) async fn hash_document_content(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    content: &str,
    principals: &[String],
) -> Result<(String, Option<Uuid>), ApiError> {
    let sha = content_sha256(content);
    let duplicate = find_duplicate_doc(tx, kb_id, &sha, principals).await?;
    Ok((sha, duplicate))
}

/// Builds the created-document DTO with its duplicate flag. Kept here so `kb_remote` (at its line
/// budget) can express the whole response in one call.
pub(super) fn created_document_dto(
    row: super::kb::DocumentRow,
    duplicate_of: Option<Uuid>,
) -> super::dto::KbDocumentDto {
    let mut dto = super::dto::KbDocumentDto::from(row);
    dto.duplicate_of_doc_id = duplicate_of;
    dto
}

/// Finds another document in the same KB with identical content. Scoped to `(tenant, kb)` so a
/// duplicate scan can never observe another tenant's or another KB's document ids, and to the
/// documents the caller may read: a hidden twin counts as none.
pub(super) async fn find_duplicate_doc(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    sha: &str,
    principals: &[String],
) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(&format!(
        "SELECT id FROM kb_documents
         WHERE tenant_id = $1 AND kb_id = $2 AND content_sha256 = $3 AND {}
         ORDER BY created_at ASC, id ASC LIMIT 1",
        document_acl("$4")
    ))
    .bind(tx.tenant_id().as_uuid())
    .bind(kb_id)
    .bind(sha)
    .bind(principals)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// True when a document with no ACL entries is tenant-visible, or when one of the caller's
/// principals is listed. Deny-by-default: an empty caller principal list only passes open docs.
fn acl_allows(acl_principals: &[String], caller_principals: &[String]) -> bool {
    acl_principals.is_empty()
        || acl_principals
            .iter()
            .any(|entry| caller_principals.contains(entry))
}

/// Inserts one evidence receipt for a citation and returns its id.
///
/// The `INSERT ... SELECT` joins `kb_documents`, so a citation naming a document outside the
/// caller's KB — or one that has since been deleted — produces no row and therefore no receipt.
async fn insert_evidence(
    tx: &mut TenantTx<'_>,
    user: UserId,
    cite: &ChatCitationDto,
    kind: &str,
) -> Result<Option<Uuid>, ApiError> {
    let quote: String = cite.snippet.chars().take(2000).collect();
    sqlx::query_scalar(
        "INSERT INTO kb_evidence_items \
           (id, tenant_id, kb_id, doc_id, doc_version, kind, title, filename, page_number, \
            section_id, quote, table_receipt, score, created_by) \
         SELECT $1, $2, $3, $4, d.doc_version, $5, $6, $7, $8, NULL, $9, NULL, $10, $11 \
         FROM kb_documents d \
         WHERE d.tenant_id = $2 AND d.kb_id = $3 AND d.id = $4 \
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(tx.tenant_id().as_uuid())
    .bind(cite.kb_id)
    .bind(cite.doc_id)
    .bind(kind)
    .bind(cite.title.chars().take(300).collect::<String>())
    .bind(cite.filename.chars().take(255).collect::<String>())
    .bind(cite.page.max(1))
    .bind(quote)
    .bind(cite.score)
    .bind(user.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// Persists receipts for a whole search result and stamps each hit with its `evidence_id`.
///
/// Best effort by design: a receipt that cannot be written leaves `evidence_id = None`, so the
/// citation is reported as unverifiable rather than citing an id that does not exist.
pub(super) async fn persist_citation_evidence(
    state: &AppState,
    principal: &Principal,
    hits: &mut [ChatCitationDto],
) {
    if hits.is_empty() {
        return;
    }
    let Ok(mut tx) = open_tx(state, principal).await else {
        return;
    };
    for hit in hits.iter_mut() {
        match insert_evidence(&mut tx, principal.user_id, hit, "chunk").await {
            Ok(id) => hit.evidence_id = id,
            Err(_) => hit.evidence_id = None,
        }
    }
    let _ = tx.commit().await;
}

/// Persists one receipt for a tool-produced citation (`kb_read` -> `section`, `kb_query_table`
/// -> `table_query`) and returns the new `evidence_id`, if any.
///
/// `pub(crate)` because the Workspace chat tool loop lives outside `routes_kb_mcp`.
pub(crate) async fn persist_tool_evidence(
    state: &AppState,
    principal: &Principal,
    cite: &ChatCitationDto,
    kind: &str,
) -> Option<Uuid> {
    let mut tx = open_tx(state, principal).await.ok()?;
    let id = insert_evidence(&mut tx, principal.user_id, cite, kind)
        .await
        .ok()?;
    tx.commit().await.ok()?;
    id
}

/// Opens a tenant-scoped transaction for evidence writes. Kept separate from `tenant_tx` so a
/// helper can open a short write transaction without borrowing the caller's transaction.
async fn open_tx<'a>(state: &'a AppState, principal: &Principal) -> Result<TenantTx<'a>, ApiError> {
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    pool.begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
        .map_err(|_| internal())
}

/// Queues a remote deletion that could not be performed now. The local delete proceeds; the
/// outbox is the durable promise that the upstream object will be removed.
pub(super) async fn enqueue_deletion(
    tx: &mut TenantTx<'_>,
    resource_kind: &str,
    local_id: Uuid,
    kb_id: Option<Uuid>,
    external_kb_id: &str,
    external_doc_id: Option<&str>,
    error: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO kb_deletion_outbox \
           (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id, \
            attempts, last_error) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(tx.tenant_id().as_uuid())
    .bind(resource_kind)
    .bind(local_id)
    .bind(kb_id)
    .bind(external_kb_id)
    .bind(external_doc_id)
    .bind(error.chars().take(500).collect::<String>())
    .execute(tx.conn())
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

#[derive(sqlx::FromRow)]
struct EvidenceRow {
    id: Uuid,
    kb_id: Uuid,
    doc_id: Uuid,
    doc_version: Option<String>,
    kind: String,
    title: String,
    filename: String,
    page_number: i32,
    section_id: Option<String>,
    quote: String,
    table_receipt: Option<serde_json::Value>,
    score: f64,
    created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct EvidenceDocRow {
    content_text: String,
    page_count: i32,
    status: String,
    effective_from: Option<DateTime<Utc>>,
    effective_to: Option<DateTime<Utc>>,
    doc_version: Option<String>,
}

#[utoipa::path(
    get, path = "/v1/evidence/{id}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EvidenceDetailDto), (status = 403), (status = 404))
)]
async fn get_evidence(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let row: EvidenceRow = sqlx::query_as(
            "SELECT id, kb_id, doc_id, doc_version, kind, title, filename, page_number, section_id, \
                    quote, table_receipt, score, created_at \
             FROM kb_evidence_items WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;

        // The KB grant is re-evaluated here, not trusted from the moment the receipt was written.
        require_kb_access(&mut tx, principal.user_id, row.kb_id, AccessLevel::View).await?;

        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        // The ACL lives on the document. Once that is gone nobody can be shown to have been allowed
        // to read it, so the cached quote is refused just like a document that hides this caller.
        let doc: EvidenceDocRow = sqlx::query_as(&format!(
            "SELECT content_text, page_count, status, effective_from, effective_to, doc_version \
             FROM kb_documents WHERE kb_id = $1 AND id = $2 AND {}",
            document_acl("$3")
        ))
        .bind(row.kb_id)
        .bind(row.doc_id)
        .bind(&principals)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;
        let index = usize::try_from(row.page_number.max(1) - 1).unwrap_or(0);
        let page_text = split_pages(&doc.content_text, doc.page_count)
            .get(index)
            .cloned();

        let detail = EvidenceDetailDto {
            id: row.id,
            kb_id: row.kb_id,
            doc_id: row.doc_id,
            kind: row.kind,
            title: row.title,
            filename: row.filename,
            page_number: row.page_number,
            section_id: row.section_id,
            quote: row.quote,
            table_receipt: row.table_receipt,
            score: row.score,
            doc_version: doc.doc_version.or(row.doc_version),
            effective_from: doc.effective_from.map(format_iso_utc),
            effective_to: doc.effective_to.map(format_iso_utc),
            document_status: doc.status,
            page_text,
            page_count: Some(doc.page_count),
            created_at: format_iso_utc(row.created_at),
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(detail).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[derive(sqlx::FromRow)]
struct VersionRow {
    id: Uuid,
    title: String,
    filename: String,
    doc_version: Option<String>,
    effective_from: Option<DateTime<Utc>>,
    effective_to: Option<DateTime<Utc>>,
    status: String,
    page_count: i32,
    created_at: DateTime<Utc>,
    acl_principals: Vec<String>,
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}/versions", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 200, body = KbDocumentVersionsResponse), (status = 404))
)]
async fn list_document_versions(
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

        let asked: Option<Option<String>> =
            sqlx::query_scalar("SELECT doc_key FROM kb_documents WHERE kb_id = $1 AND id = $2")
                .bind(id)
                .bind(doc_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        let doc_key = asked.ok_or_else(not_found)?;

        // `doc_key IS NULL` means "no version family": the timeline is the document itself.
        let rows: Vec<VersionRow> = match doc_key.as_deref() {
            Some(key) => sqlx::query_as(
                "SELECT id, title, filename, doc_version, effective_from, effective_to, status, \
                            page_count, created_at, acl_principals \
                     FROM kb_documents WHERE kb_id = $1 AND doc_key = $2 \
                     ORDER BY effective_from DESC NULLS LAST, created_at DESC",
            )
            .bind(id)
            .bind(key)
            .fetch_all(tx.conn())
            .await,
            None => sqlx::query_as(
                "SELECT id, title, filename, doc_version, effective_from, effective_to, status, \
                            page_count, created_at, acl_principals \
                     FROM kb_documents WHERE kb_id = $1 AND id = $2",
            )
            .bind(id)
            .bind(doc_id)
            .fetch_all(tx.conn())
            .await,
        }
        .map_err(|_| internal())?;

        let mut versions = Vec::with_capacity(rows.len());
        let mut requested_visible = false;
        for row in rows {
            if !acl_allows(&row.acl_principals, &principals) {
                continue;
            }
            if row.id == doc_id {
                requested_visible = true;
            }
            versions.push(KbDocumentVersionDto {
                doc_id: row.id,
                title: row.title,
                filename: row.filename,
                doc_version: row.doc_version,
                effective_from: row.effective_from.map(format_iso_utc),
                effective_to: row.effective_to.map(format_iso_utc),
                status: row.status,
                page_count: row.page_count,
                created_at: format_iso_utc(row.created_at),
            });
        }
        // Asking for a version you cannot read is a 404, never an empty (but revealing) timeline.
        if !requested_visible {
            return Err(not_found());
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbDocumentVersionsResponse { doc_key, versions }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/diagnostics", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = KbDiagnosticsDto), (status = 404))
)]
async fn kb_diagnostics(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let backend_kind: String =
            sqlx::query_scalar("SELECT backend_kind FROM knowledge_base_refs WHERE id = $1")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?
                .ok_or_else(not_found)?;
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        // A count that includes a document the caller cannot list says that it exists.
        let readable = document_acl("$2");

        type Counts = (i64, i64, i64, i64, i64, Option<DateTime<Utc>>);
        let (total, ready, indexing, failed, duplicates, last_ingest): Counts =
            sqlx::query_as(&format!(
                "SELECT count(*), \
                    count(*) FILTER (WHERE status = 'ready'), \
                    count(*) FILTER (WHERE status = 'indexing'), \
                    count(*) FILTER (WHERE status = 'failed'), \
                    count(*) FILTER (WHERE content_sha256 IS NOT NULL AND content_sha256 IN ( \
                      SELECT content_sha256 FROM kb_documents \
                      WHERE kb_id = $1 AND content_sha256 IS NOT NULL AND {readable} \
                      GROUP BY content_sha256 HAVING count(*) > 1)), \
                    max(created_at) \
             FROM kb_documents WHERE kb_id = $1 AND {readable}"
            ))
            .bind(id)
            .bind(&principals)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;

        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM kb_deletion_outbox WHERE kb_id = $1 AND completed_at IS NULL",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let connectors: i64 =
            sqlx::query_scalar("SELECT count(*) FROM kb_connectors WHERE kb_id = $1")
                .bind(id)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;

        let dto = KbDiagnosticsDto {
            kb_id: id,
            backend_kind,
            total_documents: total,
            ready_documents: ready,
            indexing_documents: indexing,
            failed_documents: failed,
            duplicate_documents: duplicates,
            pending_outbox_deletions: pending,
            connectors_count: connectors,
            max_file_bytes: MAX_KB_RAW_FILE_BYTES as u64,
            max_pages: MAX_DOC_PAGES,
            last_ingest_at: last_ingest.map(format_iso_utc),
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[derive(sqlx::FromRow)]
struct OutboxRow {
    id: Uuid,
    resource_kind: String,
    local_id: Uuid,
    external_kb_id: String,
    external_doc_id: Option<String>,
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/reconcile", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = KbReconcileResponse), (status = 403), (status = 404))
)]
async fn reconcile_deletions(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let pending: Vec<OutboxRow> = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let rows: Vec<OutboxRow> = sqlx::query_as(
                "SELECT id, resource_kind, local_id, external_kb_id, external_doc_id \
                 FROM kb_deletion_outbox \
                 WHERE kb_id = $1 AND completed_at IS NULL ORDER BY created_at LIMIT $2",
            )
            .bind(id)
            .bind(MAX_RECONCILE_BATCH)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            rows
        };

        let mut processed = 0i64;
        let mut succeeded = 0i64;
        for row in &pending {
            processed += 1;
            // Local-only deployment: there is no upstream object left to delete, so the entry is
            // reconciled instead of being retried forever against a backend that is not configured.
            let (done, error) = match state.rantai_kb.as_ref() {
                None => (true, None),
                Some(rkb) if row.resource_kind == "document" => {
                    let remote = row.external_doc_id.as_deref().unwrap_or_default();
                    match rkb.delete_document(remote).await {
                        Ok(()) => (true, None),
                        Err(err) => (false, Some(format!("delete_document: {err:?}"))),
                    }
                }
                Some(rkb) => {
                    // Deleting a live collection would take a working KB offline, so a row whose
                    // local KB still exists is a stale queue entry, not an orphan to clean up.
                    if kb_exists(&state, &principal, row.local_id).await? {
                        (false, Some("kb still exists locally".to_owned()))
                    } else {
                        match rkb.delete_kb(&row.external_kb_id).await {
                            Ok(()) => (true, None),
                            Err(err) => (false, Some(format!("delete_kb: {err:?}"))),
                        }
                    }
                }
            };
            let mut tx = tenant_tx(&state, &principal).await?;
            if done {
                sqlx::query(
                    "UPDATE kb_deletion_outbox SET completed_at = now(), last_error = NULL \
                     WHERE id = $1",
                )
                .bind(row.id)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
                succeeded += 1;
            } else {
                sqlx::query(
                    "UPDATE kb_deletion_outbox SET attempts = attempts + 1, last_error = $2 \
                     WHERE id = $1",
                )
                .bind(row.id)
                .bind(
                    error
                        .unwrap_or_default()
                        .chars()
                        .take(500)
                        .collect::<String>(),
                )
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            }
            tx.commit().await.map_err(|_| internal())?;
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM kb_deletion_outbox WHERE kb_id = $1 AND completed_at IS NULL",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbReconcileResponse {
            processed,
            succeeded,
            remaining,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[derive(sqlx::FromRow)]
struct ReindexRow {
    ingest_job_id: Option<String>,
    filename: String,
    title: String,
    content_text: String,
    acl_principals: Vec<String>,
    doc_key: Option<String>,
    doc_version: Option<String>,
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/documents/{docId}/reindex", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 200, body = KbDocumentDto), (status = 403), (status = 404))
)]
async fn reindex_document(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (backend_kind, external_kb_id, row) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let kb: (String, String) = sqlx::query_as(
                "SELECT backend_kind, external_kb_id FROM knowledge_base_refs WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(not_found)?;
            let principals =
                caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                    .await?;
            let row: Option<ReindexRow> = sqlx::query_as(
                "SELECT ingest_job_id, filename, title, content_text, \
                        acl_principals, doc_key, doc_version \
                 FROM kb_documents WHERE kb_id = $1 AND id = $2",
            )
            .bind(id)
            .bind(doc_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let row = row.ok_or_else(not_found)?;
            // An editor without the document ACL cannot re-index a document they cannot read.
            if !acl_allows(&row.acl_principals, &principals) {
                return Err(not_found());
            }
            tx.commit().await.map_err(|_| internal())?;
            (kb.0, kb.1, row)
        };

        // Re-index strictly OUTSIDE the tenant transaction: the upstream call can take seconds.
        let mut status = "ready".to_owned();
        let mut error_message: Option<String> = None;
        let mut new_job_id: Option<String> = None;
        if backend_kind == "rantai_kb"
            && let Some(rkb) = state.rantai_kb.as_ref()
        {
            status = "indexing".to_owned();
            match row.ingest_job_id.as_deref() {
                Some(job) => match rkb.retry_job(job).await {
                    Ok(next) => new_job_id = Some(next),
                    Err(err) => {
                        status = "failed".to_owned();
                        error_message = Some(format!("rantai-kb retry failed: {err:?}"));
                    }
                },
                None => {
                    let kb_ids = vec![external_kb_id];
                    let ext_ref = doc_id.to_string();
                    let upload_name = if row.filename.contains('.') {
                        row.filename.clone()
                    } else {
                        format!("{}.md", row.filename)
                    };
                    let ingest = rkb
                        .upload_document(&agents_kb::RemoteUploadOptions {
                            filename: &upload_name,
                            bytes: row.content_text.as_bytes(),
                            title: Some(&row.title),
                            knowledge_base_ids: &kb_ids,
                            external_ref: Some(&ext_ref),
                            doc_key: row.doc_key.as_deref(),
                            version: row.doc_version.as_deref(),
                            effective_from: None,
                            effective_to: None,
                            acl_principals: &[],
                            table_privacy: None,
                        })
                        .await;
                    match ingest {
                        Ok(ingest) => {
                            new_job_id = Some(ingest.job_id);
                            status =
                                super::kb_remote::normalize_job_status(&ingest.status).to_owned();
                        }
                        Err(err) => {
                            status = "failed".to_owned();
                            error_message = Some(format!("rantai-kb upload failed: {err:?}"));
                        }
                    }
                }
            }
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let updated: DocumentRow = sqlx::query_as(&format!(
            "UPDATE kb_documents \
             SET status = $3, error_message = $4, ingest_job_id = COALESCE($5, ingest_job_id) \
             WHERE kb_id = $1 AND id = $2 RETURNING {DOCUMENT_COLUMNS}",
        ))
        .bind(id)
        .bind(doc_id)
        .bind(&status)
        .bind(&error_message)
        .bind(&new_job_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;
        record_reindexed(&mut tx, principal.user_id, id, doc_id, &status).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbDocumentDto::from(updated)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

async fn record_reindexed(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    kb_id: Uuid,
    doc_id: Uuid,
    status: &str,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: "kb.document.reindexed".to_owned(),
            resource_kind: "kb".to_owned(),
            resource_id: Some(kb_id),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata: serde_json::json!({ "docId": doc_id, "status": status }),
        },
    )
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

/// True when the KB row still exists in this tenant. Used by reconcile to refuse deleting an
/// upstream collection that a live KB still points at.
async fn kb_exists(state: &AppState, principal: &Principal, kb_id: Uuid) -> Result<bool, ApiError> {
    let mut tx = open_tx(state, principal).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM knowledge_base_refs WHERE id = $1)")
            .bind(kb_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(exists)
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_evidence))
        .routes(routes!(list_document_versions))
        .routes(routes!(kb_diagnostics))
        .routes(routes!(reconcile_deletions))
        .routes(routes!(reindex_document))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vector() {
        // FIPS-180 test vector: makes a silently-broken hasher fail here, not in dedupe behaviour.
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha256_hex(b"").len(), 64);
    }

    #[test]
    fn content_hash_is_lowercase_hex() {
        let hash = content_sha256("Quarterly report");
        assert_eq!(hash.len(), 64);
        assert!(
            hash.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(hash, content_sha256("Quarterly reports"));
    }

    #[test]
    fn open_documents_and_listed_principals_are_visible_only() {
        assert!(acl_allows(&[], &[]));
        assert!(acl_allows(&["user:a".to_owned()], &["user:a".to_owned()]));
        assert!(!acl_allows(&["user:a".to_owned()], &["user:b".to_owned()]));
        // A caller with no principals must never satisfy a restricted document.
        assert!(!acl_allows(&["user:a".to_owned()], &[]));
    }
}
