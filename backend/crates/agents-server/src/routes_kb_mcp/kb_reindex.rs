//! Indexing a document again.
//!
//! The service can either run the job of a document it holds once more, or be given the text again as
//! a new document. The second replaces the first: the new id and job are stored together, with the
//! ACL the document always had, and the old copy goes to the deletion queue.
//!
//! What cannot be reindexed is refused and left exactly as it was, so a failed document never turns
//! `ready` with nothing to read.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kb::{KnowledgeError, RantaiKbService};
use agents_kernel::{ApiError, ErrorCode};
use agents_worker::kb_deletions::Pick;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::doc_access::document_acl;
use super::dto::KbDocumentDto;
use super::kb::{DOCUMENT_COLUMNS, DocumentRow, require_kb};
use super::kb_deletion_queue::{discard_remote, finish_now, queue_document};
use super::kb_indexing::{Indexed, KbBackend, NewDocument, send_text, to_the_end};
use super::kb_remote::REMOTE_PREVIEW_CHARS;
use super::not_found;
use super::retrieval::caller_acl_principals;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};
use agents_db::rbac::AccessLevel;

/// A document as it is now. Its last four fields also say which run of it this is, so that two
/// reindexes at once cannot both store their result.
#[derive(sqlx::FromRow)]
struct CurrentDocument {
    title: String,
    source_type: String,
    filename: String,
    content_text: String,
    page_count: i32,
    doc_key: Option<String>,
    doc_version: Option<String>,
    effective_from: Option<DateTime<Utc>>,
    effective_to: Option<DateTime<Utc>>,
    acl_principals: Vec<String>,
    table_privacy: Option<String>,
    external_doc_id: Option<String>,
    ingest_job_id: Option<String>,
    ingest_started_at: DateTime<Utc>,
}

impl CurrentDocument {
    /// For a caller who may read the document. An editor of the base who may not gets a 404.
    async fn readable(
        tx: &mut TenantTx<'_>,
        principal: &Principal,
        kb_id: Uuid,
        doc_id: Uuid,
    ) -> Result<Self, ApiError> {
        let principals =
            caller_acl_principals(tx, principal.tenant_id.as_uuid(), principal.user_id).await?;
        sqlx::query_as(&format!(
            "SELECT title, source_type, filename, content_text, page_count, doc_key, doc_version, \
                    effective_from, effective_to, acl_principals, table_privacy, external_doc_id, \
                    ingest_job_id, ingest_started_at \
             FROM kb_documents WHERE tenant_id = $1 AND kb_id = $2 AND id = $3 AND {}",
            document_acl("$4")
        ))
        .bind(principal.tenant_id.as_uuid())
        .bind(kb_id)
        .bind(doc_id)
        .bind(&principals)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)
    }

    /// The document to send again, or a refusal when its whole text is not here.
    fn to_send(&self, id: Uuid) -> Result<NewDocument, ApiError> {
        // A preview that was cut off is not the document.
        let is_cut = self.content_text.chars().count() == REMOTE_PREVIEW_CHARS;
        if self.content_text.trim().is_empty() || is_cut {
            return Err(no_text());
        }
        Ok(NewDocument {
            id,
            title: self.title.clone(),
            source_type: self.source_type.clone(),
            filename: self.filename.clone(),
            content_text: self.content_text.clone(),
            page_count: self.page_count,
            doc_key: self.doc_key.clone(),
            doc_version: self.doc_version.clone(),
            effective_from: self.effective_from,
            effective_to: self.effective_to,
            acl_principals: self.acl_principals.clone(),
            table_privacy: self.table_privacy.clone(),
        })
    }
}

fn no_text() -> ApiError {
    ApiError::new(ErrorCode::Conflict)
        .message("The full text of this document is not stored here. Upload the file again.")
}

fn upstream_failed<E>(_: E) -> ApiError {
    ApiError::new(ErrorCode::UpstreamFailed)
}

/// The remote document behind a job. Documents reindexed by an older version have only the job.
pub(super) async fn document_of_job(state: &AppState, job_id: Option<&str>) -> Option<String> {
    let job = state.rantai_kb.as_ref()?.get_job(job_id?).await.ok()?;
    job.document_id.filter(|id| !id.trim().is_empty())
}

/// Runs the job again for a document the service holds. `None` when it no longer can, and the text
/// has to be sent again.
async fn run_again(
    service: &RantaiKbService,
    current: &CurrentDocument,
) -> Result<Option<Indexed>, ApiError> {
    let (Some(remote), Some(job)) = (&current.external_doc_id, &current.ingest_job_id) else {
        return Ok(None);
    };
    match service.retry_job(job).await {
        Ok(next) => Ok(Some(Indexed {
            external_doc_id: Some(remote.clone()),
            ingest_job_id: Some(next),
            status: "indexing",
            error_message: None,
        })),
        Err(KnowledgeError::NotFound | KnowledgeError::Rejected) => Ok(None),
        Err(error) => Err(upstream_failed(error)),
    }
}

/// What the backend says about the document now, and the remote copy that this replaces.
async fn index_again(
    state: &AppState,
    backend: &KbBackend,
    doc_id: Uuid,
    current: &CurrentDocument,
) -> Result<(Indexed, Option<String>), ApiError> {
    let Some(service) = backend.service(state) else {
        // The service holds this document and cannot be asked. Saying `ready` would be a guess.
        if current.external_doc_id.is_some() || current.ingest_job_id.is_some() {
            return Err(ApiError::new(ErrorCode::Unavailable));
        }
        if current.content_text.trim().is_empty() {
            return Err(no_text());
        }
        return Ok((Indexed::local("ready", None), None));
    };
    if let Some(indexed) = run_again(service, current).await? {
        return Ok((indexed, None));
    }
    let document = current.to_send(doc_id)?;
    // Asked first: afterwards nothing here would name the old copy.
    let old = match &current.external_doc_id {
        Some(remote) => Some(remote.clone()),
        None => document_of_job(state, current.ingest_job_id.as_deref()).await,
    };
    let indexed = send_text(service, backend, &document)
        .await
        .map_err(upstream_failed)?;
    let replaced = old.filter(|old| Some(old) != indexed.external_doc_id.as_ref());
    Ok((indexed, replaced))
}

/// Stores the new run, unless the document has changed since it was read. Returns the row and the
/// queued deletion of the copy it replaces.
async fn store_again(
    state: &AppState,
    principal: &Principal,
    (kb_id, doc_id): (Uuid, Uuid),
    backend: &KbBackend,
    current: &CurrentDocument,
    indexed: &Indexed,
    replaced: Option<&str>,
) -> Result<(DocumentRow, Option<Uuid>), ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    require_kb(&mut tx, principal.user_id, kb_id, AccessLevel::Edit).await?;
    let updated: Option<DocumentRow> = sqlx::query_as(&format!(
        "UPDATE kb_documents \
         SET status = $4, error_message = $5, external_doc_id = $6, ingest_job_id = $7, \
             ingest_started_at = now(), ingest_poll_attempts = 0, ingest_next_poll_at = now(), \
             updated_at = now() \
         WHERE tenant_id = $1 AND kb_id = $2 AND id = $3 \
           AND external_doc_id IS NOT DISTINCT FROM $8 \
           AND ingest_job_id IS NOT DISTINCT FROM $9 \
           AND ingest_started_at = $10 AND acl_principals = $11 \
         RETURNING {DOCUMENT_COLUMNS}"
    ))
    .bind(principal.tenant_id.as_uuid())
    .bind(kb_id)
    .bind(doc_id)
    .bind(indexed.status)
    .bind(&indexed.error_message)
    .bind(&indexed.external_doc_id)
    .bind(&indexed.ingest_job_id)
    .bind(&current.external_doc_id)
    .bind(&current.ingest_job_id)
    .bind(current.ingest_started_at)
    .bind(&current.acl_principals)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(row) = updated else {
        // Gone or hidden by now is a 404, as it would have been a moment later.
        CurrentDocument::readable(&mut tx, principal, kb_id, doc_id).await?;
        return Err(ApiError::new(ErrorCode::Conflict)
            .message("This document changed while it was being reindexed. Try again."));
    };
    let queued = match replaced {
        Some(old) => {
            Some(queue_document(&mut tx, kb_id, doc_id, &backend.external_kb_id, old).await?)
        }
        None => None,
    };
    AuditStore::record(
        &mut tx,
        &AuditRecordInput {
            actor_user_id: Some(principal.user_id),
            action: "kb.document.reindexed".to_owned(),
            resource_kind: "kb".to_owned(),
            resource_id: Some(kb_id),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata: serde_json::json!({ "docId": doc_id, "status": indexed.status }),
        },
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok((row, queued))
}

async fn reindex(
    state: AppState,
    principal: Principal,
    kb_id: Uuid,
    doc_id: Uuid,
) -> Result<KbDocumentDto, ApiError> {
    let mut tx = tenant_tx(&state, &principal).await?;
    let backend = KbBackend::editable(&mut tx, &principal, kb_id).await?;
    let current = CurrentDocument::readable(&mut tx, &principal, kb_id, doc_id).await?;
    tx.commit().await.map_err(|_| internal())?;

    let (indexed, replaced) = index_again(&state, &backend, doc_id, &current).await?;
    let ids = (kb_id, doc_id);
    let stored = store_again(
        &state,
        &principal,
        ids,
        &backend,
        &current,
        &indexed,
        replaced.as_deref(),
    )
    .await;
    match stored {
        Ok((row, queued)) => {
            if let Some(entry) = queued {
                finish_now(&state, &principal, Pick::Entry(entry)).await;
            }
            Ok(row.into())
        }
        Err(error) => {
            // Only a copy made just now: the one the document had is still the document's.
            if let Some(new) = &indexed.external_doc_id
                && indexed.external_doc_id != current.external_doc_id
            {
                let collection = &backend.external_kb_id;
                discard_remote(&state, &principal, kb_id, doc_id, collection, new).await;
            }
            Err(error)
        }
    }
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/documents/{docId}/reindex", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses(
        (status = 200, body = KbDocumentDto),
        (status = 403), (status = 404), (status = 409), (status = 502), (status = 503)
    )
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
        let dto = to_the_end(reindex(state, principal, id, doc_id)).await?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(reindex_document))
}
