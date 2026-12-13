//! Deletion of what `rantai-kb` holds for documents and knowledge bases that are gone here.
//!
//! Whoever removes such a row queues its remote id in `kb_deletion_outbox` in the same transaction,
//! so it is never lost. [`drain_tenant`] works through that queue: claim, call the service with no
//! transaction open, and mark the entry done only once the service confirmed the deletion or said
//! that the thing does not exist. It asks for no access to the deleted resource, because nobody has
//! any left.
//!
//! A tenant under legal hold keeps its remote copies until the hold ends.

use agents_db::{DbPool, TenantTx};
use agents_kb::{KnowledgeError, RantaiKbService};
use agents_kernel::TenantId;
use uuid::Uuid;

use crate::WorkerError;
use crate::files::on_legal_hold;

/// Longer than the service client's 30-second timeout, so a live worker never loses its lease.
const LEASE_SECS: i64 = 120;

/// Entries per tenant and pass, so one tenant's emptied knowledge base cannot hold up the others.
const PASS_LIMIT: usize = 200;

/// What the service holds for one document, by the name we have for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCopy<'a> {
    Document(&'a str),
    /// Documents reindexed by an older version have only their job. The service says which document
    /// it worked on, when it can be asked.
    Job(&'a str),
}

/// Queues the deletion of one copy of a document, in the transaction that removes its last name.
/// Returns the entry.
///
/// # Errors
/// Returns a database error on failure.
pub async fn queue_copy(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    document_id: Uuid,
    copy: RemoteCopy<'_>,
) -> Result<Uuid, WorkerError> {
    let id = Uuid::now_v7();
    let tenant = tx.tenant_id().as_uuid();
    let (document, job) = match copy {
        RemoteCopy::Document(id) => (Some(id), None),
        RemoteCopy::Job(id) => (None, Some(id)),
    };
    // The base can be gone, and the copy has to go all the same.
    sqlx::query(
        "INSERT INTO kb_deletion_outbox \
           (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id, \
            external_job_id) \
         SELECT $1, $2, 'document', $3, $4, \
                COALESCE((SELECT external_kb_id FROM knowledge_base_refs \
                          WHERE tenant_id = $2 AND id = $4), ''), \
                $5, $6",
    )
    .bind(id)
    .bind(tenant)
    .bind(document_id)
    .bind(kb_id)
    .bind(document)
    .bind(job)
    .execute(tx.conn())
    .await?;
    Ok(id)
}

/// Which entries of a tenant to work on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Those whose backoff is over.
    Due,
    /// One entry, at once: the person who deleted something is waiting.
    Entry(Uuid),
    /// Everything of one knowledge base, at once: a person asked for it.
    KnowledgeBase(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeletionReport {
    pub deleted: u64,
    pub failed: u64,
    /// The service could not be reached, so the pass stopped early.
    pub unreachable: bool,
}

/// The tenants with entries that are due.
///
/// # Errors
/// Returns a database error on failure.
pub async fn due_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM kb_deletion_outbox \
         WHERE completed_at IS NULL AND next_attempt_at <= now()",
    )
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Works through the picked entries of one tenant. Safe to run from several places at once.
///
/// # Errors
/// Returns a database error on failure. An error of the service is recorded on its entry, which
/// stays pending.
pub async fn drain_tenant(
    pool: &DbPool,
    service: &RantaiKbService,
    tenant: TenantId,
    pick: Pick,
) -> Result<DeletionReport, WorkerError> {
    let mut report = DeletionReport::default();
    // An entry that failed is not tried twice in one pass, also when the pick ignores its backoff.
    let mut tried: Vec<Uuid> = Vec::new();
    while tried.len() < PASS_LIMIT {
        let Some(entry) = claim(pool, tenant, pick, &tried).await? else {
            break;
        };
        tried.push(entry.id);
        let failure = match finish(pool, service, tenant, &entry).await {
            Ok(()) => None,
            Err(DeleteError::Worker(error)) => return Err(error),
            Err(DeleteError::Refused(code)) => Some(code),
            Err(DeleteError::Service(error)) => {
                report.unreachable = matches!(error, KnowledgeError::Transport);
                Some(error.code())
            }
        };
        match failure {
            None => {
                settle_deleted(pool, tenant, &entry).await?;
                report.deleted += 1;
            }
            Some(code) => {
                tracing::warn!(
                    tenant_id = %tenant,
                    deletion_id = %entry.id,
                    attempts = entry.attempts,
                    error = code,
                    "remote knowledge was not deleted; it will be retried"
                );
                settle_failed(pool, tenant, &entry, code).await?;
                report.failed += 1;
            }
        }
        // Each further call would wait for the same timeout.
        if report.unreachable {
            break;
        }
    }
    Ok(report)
}

#[derive(sqlx::FromRow)]
struct Entry {
    id: Uuid,
    resource_kind: String,
    external_kb_id: String,
    external_doc_id: Option<String>,
    external_job_id: Option<String>,
    attempts: i32,
}

/// Leases one entry.
async fn claim(
    pool: &DbPool,
    tenant: TenantId,
    pick: Pick,
    tried: &[Uuid],
) -> Result<Option<Entry>, WorkerError> {
    let (only_due, entry, kb) = match pick {
        Pick::Due => (true, None, None),
        Pick::Entry(id) => (false, Some(id), None),
        Pick::KnowledgeBase(id) => (false, None, Some(id)),
    };
    let mut tx = pool.begin_tenant(tenant, None).await?;
    if on_legal_hold(&mut tx).await? {
        return Ok(None);
    }
    let claimed: Option<Entry> = sqlx::query_as(
        "UPDATE kb_deletion_outbox \
         SET attempts = attempts + 1, updated_at = now(), \
             lease_until = now() + make_interval(secs => $2) \
         WHERE tenant_id = $1 AND id = ( \
           SELECT id FROM kb_deletion_outbox \
           WHERE tenant_id = $1 AND completed_at IS NULL \
             AND (lease_until IS NULL OR lease_until <= now()) \
             AND (NOT $3 OR next_attempt_at <= now()) \
             AND ($4::uuid IS NULL OR id = $4) \
             AND ($5::uuid IS NULL OR kb_id = $5) \
             AND id <> ALL($6) \
           ORDER BY next_attempt_at, id LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING id, resource_kind, external_kb_id, external_doc_id, external_job_id, attempts",
    )
    .bind(tenant.as_uuid())
    .bind(LEASE_SECS)
    .bind(only_due)
    .bind(entry)
    .bind(kb)
    .bind(tried)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(claimed)
}

/// Whether a live row still names what an entry would delete.
async fn is_in_use(
    pool: &DbPool,
    tenant: TenantId,
    is_document: bool,
    remote_id: &str,
) -> Result<bool, WorkerError> {
    let sql = if is_document {
        "SELECT EXISTS(SELECT 1 FROM kb_documents WHERE tenant_id = $1 \
                       AND (external_doc_id = $2 OR replacement_doc_id = $2))"
    } else {
        "SELECT EXISTS(SELECT 1 FROM knowledge_base_refs \
                       WHERE tenant_id = $1 AND external_kb_id = $2)"
    };
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let in_use = sqlx::query_scalar(sql)
        .bind(tenant.as_uuid())
        .bind(remote_id)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(in_use)
}

enum DeleteError {
    Worker(WorkerError),
    Service(KnowledgeError),
    /// Nothing was asked of the service; the code says why.
    Refused(&'static str),
}

impl From<WorkerError> for DeleteError {
    fn from(error: WorkerError) -> Self {
        Self::Worker(error)
    }
}

/// The document a job worked on, or `None` when there is none left to delete.
async fn document_of_job(
    service: &RantaiKbService,
    entry: &Entry,
    job: &str,
) -> Result<Option<String>, DeleteError> {
    let job = match service.get_job(job).await {
        Ok(job) => job,
        Err(KnowledgeError::NotFound) => {
            tracing::warn!(deletion_id = %entry.id, "the job of a deleted document is not known any more");
            return Ok(None);
        }
        Err(error) => return Err(DeleteError::Service(error)),
    };
    let status = job.outcome().status;
    if let Some(id) = job.document_id.filter(|id| !id.trim().is_empty()) {
        return Ok(Some(id));
    }
    match status {
        "failed" => Ok(None),
        // It made a document that nothing names. Kept, so that somebody sees it.
        "ready" => Err(DeleteError::Refused("job_succeeded_without_document")),
        _ => Err(DeleteError::Refused("job_has_no_document_yet")),
    }
}

/// The client reports a `404` as success: what does not exist is deleted.
async fn finish(
    pool: &DbPool,
    service: &RantaiKbService,
    tenant: TenantId,
    entry: &Entry,
) -> Result<(), DeleteError> {
    let is_document = entry.resource_kind == "document";
    let remote_id = match (&entry.external_doc_id, &entry.external_job_id) {
        _ if !is_document => entry.external_kb_id.clone(),
        (None, Some(job)) if !job.trim().is_empty() => {
            match document_of_job(service, entry, job).await? {
                Some(id) => id,
                None => return Ok(()),
            }
        }
        (id, _) => id.clone().unwrap_or_default(),
    };
    // An empty id would name the whole collection of documents or bases.
    if remote_id.trim().is_empty() {
        return Err(DeleteError::Refused("no_remote_id"));
    }
    if is_in_use(pool, tenant, is_document, &remote_id).await? {
        return Err(DeleteError::Refused("still_in_use"));
    }
    let deleted = if is_document {
        service.delete_document(&remote_id).await
    } else {
        service.delete_kb(&remote_id).await
    };
    deleted.map_err(DeleteError::Service)
}

async fn settle_deleted(pool: &DbPool, tenant: TenantId, entry: &Entry) -> Result<(), WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    // Not fenced: whoever holds the lease now, the thing is gone.
    sqlx::query(
        "UPDATE kb_deletion_outbox \
         SET completed_at = now(), updated_at = now(), lease_until = NULL, last_error = NULL \
         WHERE tenant_id = $1 AND id = $2 AND completed_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .bind(entry.id)
    .execute(tx.conn())
    .await?;
    Ok(tx.commit().await?)
}

/// Retries after 1, 2, 4… minutes, and every 6 hours at most: there is no attempt after which the
/// remote copy may stay.
async fn settle_failed(
    pool: &DbPool,
    tenant: TenantId,
    entry: &Entry,
    code: &str,
) -> Result<(), WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    // Fenced on `attempts`: a worker that overran its lease must not end the next one's.
    sqlx::query(
        "UPDATE kb_deletion_outbox \
         SET last_error = $4, updated_at = now(), lease_until = NULL, \
             next_attempt_at = now() + \
               LEAST(interval '1 minute' * 2 ^ LEAST(attempts - 1, 20), interval '6 hours') \
         WHERE tenant_id = $1 AND id = $2 AND attempts = $3 AND completed_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .bind(entry.id)
    .bind(entry.attempts)
    .bind(code)
    .execute(tx.conn())
    .await?;
    Ok(tx.commit().await?)
}
