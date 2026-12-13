//! Indexing a document again.
//!
//! The service can either run the job of a document it holds once more, or be given the text again as
//! a new document with the ACL the document always had. The old copy is served until the new one is
//! ready: `agents_worker::kb_ingest::store_outcome` then puts one in the place of the other.
//!
//! What cannot be reindexed is refused and left exactly as it was, so a failed document never turns
//! `ready` with nothing to read.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kb::{IngestOutcome, KnowledgeError, RantaiKbService};
use agents_kernel::{ApiError, ErrorCode};
use agents_worker::kb_deletions::Pick;
use agents_worker::kb_ingest::{IngestRun, store_outcome};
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
use super::kb_deletion_queue::{RemoteIds, discard_remote, finish_now, hold_kb};
use super::kb_indexing::{Engine, Indexed, KbBackend, NewDocument, send_text, to_the_end};
use super::kb_remote::REMOTE_PREVIEW_CHARS;
use super::not_found;
use super::retrieval::caller_acl_principals;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};
use agents_db::rbac::AccessLevel;

/// A document as it is now. Its last fields also say which run of it this is, so that two
/// reindexes at once cannot both store their result.
#[derive(sqlx::FromRow)]
struct CurrentDocument {
    title: String,
    source_type: String,
    filename: String,
    content_text: String,
    is_text_complete: Option<bool>,
    page_count: i32,
    doc_key: Option<String>,
    doc_version: Option<String>,
    effective_from: Option<DateTime<Utc>>,
    effective_to: Option<DateTime<Utc>>,
    acl_principals: Vec<String>,
    table_privacy: Option<String>,
    external_doc_id: Option<String>,
    replacement_doc_id: Option<String>,
    ingest_job_id: Option<String>,
    ingest_started_at: DateTime<Utc>,
    /// The copy that the service names for `ingest_job_id` when the row has only that.
    #[sqlx(skip)]
    found_doc_id: Option<String>,
}

impl CurrentDocument {
    /// The copy that is served now.
    fn held_doc_id(&self) -> Option<&String> {
        self.external_doc_id.as_ref().or(self.found_doc_id.as_ref())
    }

    /// Asks the service for a copy that only a job names, which would otherwise be deleted before
    /// the new one is ready. No answer is a refusal. A job that is not known any more has none.
    async fn find_copy(&mut self, service: &RantaiKbService) -> Result<(), ApiError> {
        let (None, Some(job)) = (&self.external_doc_id, &self.ingest_job_id) else {
            return Ok(());
        };
        match service.get_job(job).await {
            Ok(job) => {
                self.found_doc_id = job.document_id.filter(|id| !id.trim().is_empty());
                Ok(())
            }
            Err(KnowledgeError::NotFound) => Ok(()),
            Err(error) => Err(upstream_failed(error)),
        }
    }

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
            "SELECT title, source_type, filename, content_text, is_text_complete, page_count, doc_key, \
                    doc_version, effective_from, effective_to, acl_principals, table_privacy, \
                    external_doc_id, replacement_doc_id, ingest_job_id, ingest_started_at \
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
        // A preview that was cut off is not the document. Rows from before that was noted may be cut
        // when they are exactly as long as a preview.
        let is_complete = self
            .is_text_complete
            .unwrap_or_else(|| self.content_text.chars().count() != REMOTE_PREVIEW_CHARS);
        if self.content_text.trim().is_empty() || !is_complete {
            return Err(no_text());
        }
        Ok(NewDocument {
            id,
            title: self.title.clone(),
            source_type: self.source_type.clone(),
            filename: self.filename.clone(),
            content_text: self.content_text.clone(),
            is_text_complete: true,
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

/// How the document is being indexed now.
enum Next {
    /// By our own search, at once.
    Local,
    /// The service runs this job on the copy it was already working on.
    Again(String),
    /// The service has a new copy.
    Copy(Indexed),
}

impl Next {
    /// The copy that exists only since this reindex. The service may also have given the text to the
    /// document it already had.
    fn new_copy<'a>(&'a self, current: &CurrentDocument) -> Option<&'a String> {
        let Self::Copy(indexed) = self else {
            return None;
        };
        let had = [current.held_doc_id(), current.replacement_doc_id.as_ref()];
        indexed
            .external_doc_id
            .as_ref()
            .filter(|new| !had.contains(&Some(*new)))
    }

    /// Where the copies and the job go: what is served stays, and a new copy waits next to it.
    fn remote_ids(&self, current: &CurrentDocument) -> RemoteIds {
        match self {
            Self::Local => RemoteIds {
                external_doc_id: None,
                replacement_doc_id: None,
                ingest_job_id: None,
            },
            Self::Again(job) => RemoteIds {
                external_doc_id: current.held_doc_id().cloned(),
                replacement_doc_id: current.replacement_doc_id.clone(),
                ingest_job_id: Some(job.clone()),
            },
            Self::Copy(indexed) => {
                let new = indexed.external_doc_id.clone();
                let served = current.held_doc_id().cloned().or_else(|| new.clone());
                RemoteIds {
                    replacement_doc_id: new.filter(|new| served.as_ref() != Some(new)),
                    external_doc_id: served,
                    ingest_job_id: indexed.ingest_job_id.clone(),
                }
            }
        }
    }

    /// What nothing names any more once `stored` is in the row: an earlier replacement that never
    /// got ready, or a copy whose job does not say which document it made.
    fn superseded(&self, current: &CurrentDocument, stored: &RemoteIds) -> RemoteIds {
        let is_copy = matches!(self, Self::Copy(_));
        RemoteIds {
            external_doc_id: None,
            replacement_doc_id: current.replacement_doc_id.clone().filter(|old| {
                stored.replacement_doc_id.as_ref() != Some(old)
                    && stored.external_doc_id.as_ref() != Some(old)
            }),
            ingest_job_id: current
                .ingest_job_id
                .clone()
                .filter(|_| is_copy && current.held_doc_id().is_none()),
        }
    }
}

/// Runs the job again for a document the service holds. `None` when it no longer can, and the text
/// has to be sent again.
async fn run_again(
    service: &RantaiKbService,
    current: &CurrentDocument,
) -> Result<Option<Next>, ApiError> {
    let (Some(_), Some(job)) = (current.held_doc_id(), &current.ingest_job_id) else {
        return Ok(None);
    };
    match service.retry_job(job).await {
        Ok(next) => Ok(Some(Next::Again(next))),
        Err(KnowledgeError::NotFound | KnowledgeError::Rejected) => Ok(None),
        Err(error) => Err(upstream_failed(error)),
    }
}

async fn index_again(
    state: &AppState,
    backend: &KbBackend,
    doc_id: Uuid,
    current: &mut CurrentDocument,
) -> Result<Next, ApiError> {
    let service = match backend.engine(state) {
        Engine::Service(service) => service,
        Engine::Away => return Err(ApiError::new(ErrorCode::Unavailable)),
        Engine::Local => {
            // The service holds this document and cannot be asked. Saying `ready` would be a guess.
            if current.external_doc_id.is_some() || current.ingest_job_id.is_some() {
                return Err(ApiError::new(ErrorCode::Unavailable));
            }
            if current.content_text.trim().is_empty() {
                return Err(no_text());
            }
            return Ok(Next::Local);
        }
    };
    current.find_copy(service).await?;
    if let Some(next) = run_again(service, current).await? {
        return Ok(next);
    }
    let document = current.to_send(doc_id)?;
    send_text(service, backend, &document)
        .await
        .map(Next::Copy)
        .map_err(upstream_failed)
}

/// Stores the new run, unless the document has changed since it was read. Returns the row and the
/// queued deletions of what it supersedes.
async fn store_again(
    state: &AppState,
    principal: &Principal,
    (kb_id, doc_id): (Uuid, Uuid),
    current: &CurrentDocument,
    next: &Next,
) -> Result<(DocumentRow, Vec<Uuid>), ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    require_kb(&mut tx, principal.user_id, kb_id, AccessLevel::Edit).await?;
    hold_kb(&mut tx, kb_id).await?;
    let principals =
        caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id).await?;
    let stored = next.remote_ids(current);
    let status = match next {
        Next::Local => "ready",
        Next::Again(_) | Next::Copy(_) => "indexing",
    };
    // On the right of an assignment a column still has its old value.
    let updated: Option<IngestRun> = sqlx::query_as(&format!(
        "UPDATE kb_documents \
         SET status = $4, error_message = NULL, external_doc_id = $5, replacement_doc_id = $6, \
             ingest_job_id = $7, replacement_failed_job_id = NULL, \
             replaces_ready = $6::text IS NOT NULL AND (status = 'ready' OR replaces_ready), \
             ingest_started_at = now(), ingest_poll_attempts = 0, ingest_next_poll_at = now(), \
             updated_at = now() \
         WHERE tenant_id = $1 AND kb_id = $2 AND id = $3 \
           AND external_doc_id IS NOT DISTINCT FROM $8 \
           AND replacement_doc_id IS NOT DISTINCT FROM $9 \
           AND ingest_job_id IS NOT DISTINCT FROM $10 \
           AND ingest_started_at = $11 AND acl_principals = $12 AND {} \
         RETURNING id, ingest_job_id, ingest_started_at",
        document_acl("$13")
    ))
    .bind(principal.tenant_id.as_uuid())
    .bind(kb_id)
    .bind(doc_id)
    .bind(status)
    .bind(&stored.external_doc_id)
    .bind(&stored.replacement_doc_id)
    .bind(&stored.ingest_job_id)
    .bind(&current.external_doc_id)
    .bind(&current.replacement_doc_id)
    .bind(&current.ingest_job_id)
    .bind(current.ingest_started_at)
    .bind(&current.acl_principals)
    .bind(&principals)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(run) = updated else {
        // Gone or hidden by now is a 404, as it would have been a moment later.
        CurrentDocument::readable(&mut tx, principal, kb_id, doc_id).await?;
        return Err(ApiError::new(ErrorCode::Conflict)
            .message("This document changed while it was being reindexed. Try again."));
    };
    let superseded = next.superseded(current, &stored);
    let queued = superseded.queue(&mut tx, kb_id, doc_id).await?;
    if let Next::Copy(indexed) = next {
        // Usually still indexing; a service that is done already has ended the run it just started.
        let outcome = IngestOutcome {
            status: indexed.status,
            error_message: indexed.error_message.clone(),
        };
        store_outcome(&mut tx, &run, &outcome)
            .await
            .map_err(|_| internal())?;
    }
    let row: DocumentRow = sqlx::query_as(&format!(
        "SELECT {DOCUMENT_COLUMNS} FROM kb_documents WHERE tenant_id = $1 AND id = $2"
    ))
    .bind(principal.tenant_id.as_uuid())
    .bind(doc_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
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
            metadata: serde_json::json!({ "docId": doc_id, "status": row.status }),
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
    let mut current = CurrentDocument::readable(&mut tx, &principal, kb_id, doc_id).await?;
    tx.commit().await.map_err(|_| internal())?;

    let next = index_again(&state, &backend, doc_id, &mut current).await?;
    match store_again(&state, &principal, (kb_id, doc_id), &current, &next).await {
        Ok((row, queued)) => {
            for entry in queued {
                finish_now(&state, &principal, Pick::Entry(entry)).await;
            }
            Ok(row.into())
        }
        Err(error) => {
            if let Some(new) = next.new_copy(&current) {
                discard_remote(&state, &principal, kb_id, doc_id, new).await;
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
