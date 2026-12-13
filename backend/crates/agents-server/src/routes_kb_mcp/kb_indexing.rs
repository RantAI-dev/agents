//! The one way a document gets into a knowledge base: hand it to the base's backend, then store the
//! row with what the backend said. Paste, upload, connector sync and reindex all go through here.
//!
//! The service is called with no transaction open. Between the call and the row, the service holds a
//! document that nothing here names, so a row that cannot be stored takes the remote copy with it.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kb::{IngestOutcome, KnowledgeError, RantaiKbService, RemoteUploadOptions};
use agents_kernel::{ApiError, format_iso_utc};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::dto::KbDocumentDto;
use super::kb::{DOCUMENT_COLUMNS, DocumentRow, require_kb};
use super::kb_deletion_queue::discard_remote;
use super::kb_evidence::hash_document_content;
use super::retrieval::caller_acl_principals;
use super::{not_found, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::internal;

/// Where a knowledge base keeps its documents.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct KbBackend {
    pub external_kb_id: String,
    backend_kind: String,
}

impl KbBackend {
    /// Reads it for a caller who may edit the base.
    pub(super) async fn editable(
        tx: &mut TenantTx<'_>,
        principal: &Principal,
        kb_id: Uuid,
    ) -> Result<Self, ApiError> {
        require_kb(tx, principal.user_id, kb_id, AccessLevel::Edit).await?;
        sqlx::query_as(
            "SELECT external_kb_id, backend_kind FROM knowledge_base_refs \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(kb_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)
    }

    /// The service to index in, or `None` when the base is searched here.
    pub(super) fn service<'a>(&self, state: &'a AppState) -> Option<&'a RantaiKbService> {
        state
            .rantai_kb
            .as_deref()
            .filter(|_| self.backend_kind == "rantai_kb")
    }
}

/// Everything that belongs to a document besides what its backend says about it.
#[derive(Debug, Clone)]
pub(super) struct NewDocument {
    pub id: Uuid,
    pub title: String,
    pub source_type: String,
    pub filename: String,
    /// The text kept here. For a file the service reads itself, at most a preview.
    pub content_text: String,
    pub page_count: i32,
    pub doc_key: Option<String>,
    pub doc_version: Option<String>,
    pub effective_from: Option<DateTime<Utc>>,
    pub effective_to: Option<DateTime<Utc>>,
    pub acl_principals: Vec<String>,
    pub table_privacy: Option<String>,
}

/// What the backend said.
#[derive(Debug, Clone)]
pub(super) struct Indexed {
    pub external_doc_id: Option<String>,
    pub ingest_job_id: Option<String>,
    pub status: &'static str,
    pub error_message: Option<String>,
}

impl Indexed {
    pub(super) const fn local(status: &'static str, error_message: Option<String>) -> Self {
        Self {
            external_doc_id: None,
            ingest_job_id: None,
            status,
            error_message,
        }
    }
}

/// Uploads `bytes` as `document`, with the ACL and version data that belong to it: the service
/// enforces both by itself, so leaving one out would open the document or misdate it.
pub(super) async fn send(
    service: &RantaiKbService,
    backend: &KbBackend,
    document: &NewDocument,
    filename: &str,
    bytes: &[u8],
) -> Result<Indexed, KnowledgeError> {
    let accepted = service
        .upload_document(&RemoteUploadOptions {
            filename,
            bytes,
            title: Some(&document.title),
            knowledge_base_ids: std::slice::from_ref(&backend.external_kb_id),
            external_ref: Some(&document.id.to_string()),
            doc_key: document.doc_key.as_deref(),
            version: document.doc_version.as_deref(),
            effective_from: document.effective_from.map(format_iso_utc).as_deref(),
            effective_to: document.effective_to.map(format_iso_utc).as_deref(),
            acl_principals: &document.acl_principals,
            table_privacy: document.table_privacy.as_deref(),
        })
        .await?;
    let outcome = IngestOutcome::new(&accepted.status, None);
    Ok(Indexed {
        external_doc_id: Some(accepted.id),
        ingest_job_id: Some(accepted.job_id),
        status: outcome.status,
        error_message: outcome.error_message,
    })
}

/// [`send`] for a document that is nothing but its text. The service picks its reader by the file
/// extension, so a name without one gets `.md`.
pub(super) async fn send_text(
    service: &RantaiKbService,
    backend: &KbBackend,
    document: &NewDocument,
) -> Result<Indexed, KnowledgeError> {
    let filename = if document.filename.contains('.') {
        document.filename.clone()
    } else {
        format!("{}.md", document.filename)
    };
    let bytes = document.content_text.as_bytes();
    send(service, backend, document, &filename, bytes).await
}

/// Indexes a text in the base's own backend. A service that refuses leaves a failed document, so the
/// text is kept and can be reindexed.
pub(super) async fn index_text(
    state: &AppState,
    backend: &KbBackend,
    document: &NewDocument,
) -> Indexed {
    let Some(service) = backend.service(state) else {
        return Indexed::local("ready", None);
    };
    send_text(service, backend, document)
        .await
        .unwrap_or_else(|_| Indexed::local("failed", Some("rantai-kb ingest failed".to_owned())))
}

/// Stores the row. Access is checked again, because indexing can take a minute.
pub(super) async fn store_document(
    state: &AppState,
    principal: &Principal,
    kb_id: Uuid,
    backend: &KbBackend,
    document: &NewDocument,
    indexed: Indexed,
) -> Result<KbDocumentDto, ApiError> {
    let stored = insert_document(state, principal, kb_id, document, &indexed).await;
    if stored.is_err()
        && let Some(remote) = &indexed.external_doc_id
    {
        let collection = &backend.external_kb_id;
        discard_remote(state, principal, kb_id, document.id, collection, remote).await;
    }
    stored
}

async fn insert_document(
    state: &AppState,
    principal: &Principal,
    kb_id: Uuid,
    document: &NewDocument,
    indexed: &Indexed,
) -> Result<KbDocumentDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    require_kb(&mut tx, principal.user_id, kb_id, AccessLevel::Edit).await?;
    // Two files without text are not copies of each other.
    let (sha, duplicate_of) = if document.content_text.is_empty() {
        (None, None)
    } else {
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
        // Asked before the insert, or the document would find itself.
        let (sha, twin) =
            hash_document_content(&mut tx, kb_id, &document.content_text, &principals).await?;
        (Some(sha), twin)
    };
    let row: DocumentRow = sqlx::query_as(&format!(
        "INSERT INTO kb_documents \
           (id, tenant_id, kb_id, title, source_type, filename, content_text, page_count, status, \
            error_message, external_doc_id, ingest_job_id, doc_key, doc_version, effective_from, \
            effective_to, acl_principals, table_privacy, content_sha256) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 $19) \
         RETURNING {DOCUMENT_COLUMNS}"
    ))
    .bind(document.id)
    .bind(principal.tenant_id.as_uuid())
    .bind(kb_id)
    .bind(&document.title)
    .bind(&document.source_type)
    .bind(&document.filename)
    .bind(&document.content_text)
    .bind(document.page_count)
    .bind(indexed.status)
    .bind(&indexed.error_message)
    .bind(&indexed.external_doc_id)
    .bind(&indexed.ingest_job_id)
    .bind(&document.doc_key)
    .bind(&document.doc_version)
    .bind(document.effective_from)
    .bind(document.effective_to)
    .bind(&document.acl_principals)
    .bind(&document.table_privacy)
    .bind(&sha)
    .fetch_one(tx.conn())
    .await
    .map_err(write_error)?;
    tx.commit().await.map_err(|_| internal())?;
    let mut dto = KbDocumentDto::from(row);
    dto.duplicate_of_doc_id = duplicate_of;
    Ok(dto)
}

/// Runs `work` to its end also when the caller hangs up, which would otherwise stop it between the
/// service and the row.
pub(super) async fn to_the_end<T, F>(work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    tokio::spawn(request_id::keep(work))
        .await
        .map_err(|_| internal())?
}
