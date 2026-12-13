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
use super::kb_deletion_queue::{RemoteIds, discard_remote, hold_kb};
use super::kb_evidence::hash_document_content;
use super::kb_remote::REMOTE_PREVIEW_CHARS;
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

    pub(super) fn engine<'a>(&self, state: &'a AppState) -> Engine<'a> {
        if self.backend_kind != "rantai_kb" {
            return Engine::Local;
        }
        state
            .rantai_kb
            .as_deref()
            .map_or(Engine::Away, Engine::Service)
    }
}

/// Who indexes the documents of a base.
#[derive(Clone, Copy)]
pub(super) enum Engine<'a> {
    /// Our own search, over the text stored here.
    Local,
    Service(&'a RantaiKbService),
    /// The base belongs to a service that this server is not configured for. Nothing can be indexed,
    /// and saying `ready` would promise a search that finds nothing.
    Away,
}

/// What a document says when its base's service is [`Engine::Away`].
const SERVICE_AWAY: &str =
    "The knowledge service is not available. The text was kept; reindex the document later.";

/// Everything that belongs to a document besides what its backend says about it.
#[derive(Debug, Clone)]
pub(super) struct NewDocument {
    pub id: Uuid,
    pub title: String,
    pub source_type: String,
    pub filename: String,
    /// The text kept here. For a file the service reads itself, at most a preview.
    pub content_text: String,
    /// Whether `content_text` is everything there is, so that it can be indexed again.
    pub is_text_complete: bool,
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
    /// The text is kept, and nothing has read it.
    pub(super) fn away() -> Self {
        Self::local("failed", Some(SERVICE_AWAY.to_owned()))
    }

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
    let service = match backend.engine(state) {
        Engine::Local => return Indexed::local("ready", None),
        Engine::Away => return Indexed::away(),
        Engine::Service(service) => service,
    };
    send_text(service, backend, document)
        .await
        .unwrap_or_else(|_| Indexed::local("failed", Some("rantai-kb ingest failed".to_owned())))
}

/// What storing a document does to one with the same text that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailedTwin {
    Keep,
    /// The new document is the next try of it.
    Replace,
}

/// Stores the row. Access is checked again, because indexing can take a minute.
pub(super) async fn store_document(
    state: &AppState,
    principal: &Principal,
    kb_id: Uuid,
    document: &NewDocument,
    indexed: Indexed,
    twin: FailedTwin,
) -> Result<KbDocumentDto, ApiError> {
    let stored = insert_document(state, principal, kb_id, document, &indexed, twin).await;
    if stored.is_err()
        && let Some(remote) = &indexed.external_doc_id
    {
        discard_remote(state, principal, kb_id, document.id, remote).await;
    }
    stored
}

/// Removes the failed documents with this text and this ACL. One with another ACL is another
/// document: in its place, the new one would open the text to more people, or to fewer. And so is a
/// longer file of which only the beginning is kept here.
async fn remove_failed_twins(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    sha: &str,
    acl: &[String],
) -> Result<(), ApiError> {
    #[derive(sqlx::FromRow)]
    struct Removed {
        id: Uuid,
        #[sqlx(flatten)]
        remote: RemoteIds,
    }
    let removed: Vec<Removed> = sqlx::query_as(
        "DELETE FROM kb_documents \
         WHERE tenant_id = $1 AND kb_id = $2 AND content_sha256 = $3 AND status = 'failed' \
           AND acl_principals = $4 \
           AND COALESCE(is_text_complete, char_length(content_text) <> $5) \
         RETURNING id, external_doc_id, replacement_doc_id, ingest_job_id",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(kb_id)
    .bind(sha)
    .bind(acl)
    .bind(i32::try_from(REMOTE_PREVIEW_CHARS).unwrap_or(i32::MAX))
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    for twin in removed {
        twin.remote.queue(tx, kb_id, twin.id).await?;
    }
    Ok(())
}

async fn insert_document(
    state: &AppState,
    principal: &Principal,
    kb_id: Uuid,
    document: &NewDocument,
    indexed: &Indexed,
    twin: FailedTwin,
) -> Result<KbDocumentDto, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    require_kb(&mut tx, principal.user_id, kb_id, AccessLevel::Edit).await?;
    hold_kb(&mut tx, kb_id).await?;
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
    if let (FailedTwin::Replace, Some(sha)) = (twin, &sha) {
        remove_failed_twins(&mut tx, kb_id, sha, &document.acl_principals).await?;
    }
    let row: DocumentRow = sqlx::query_as(&format!(
        "INSERT INTO kb_documents \
           (id, tenant_id, kb_id, title, source_type, filename, content_text, page_count, status, \
            error_message, external_doc_id, ingest_job_id, doc_key, doc_version, effective_from, \
            effective_to, acl_principals, table_privacy, content_sha256, is_text_complete) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 $19, $20) \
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
    .bind(document.is_text_complete)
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
