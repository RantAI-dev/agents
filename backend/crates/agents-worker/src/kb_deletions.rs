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
        let Some((entry, in_use)) = claim(pool, tenant, pick, &tried).await? else {
            break;
        };
        tried.push(entry.id);
        let failure = if in_use {
            Some("still_in_use")
        } else {
            match delete_one(service, &entry).await {
                Ok(()) => None,
                Err(DeleteError::NoRemoteId) => Some("no_remote_id"),
                Err(DeleteError::Service(error)) => {
                    report.unreachable = matches!(error, KnowledgeError::Transport);
                    Some(error.code())
                }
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
    attempts: i32,
}

/// Leases one entry, and says whether a live row still names what it would delete.
async fn claim(
    pool: &DbPool,
    tenant: TenantId,
    pick: Pick,
    tried: &[Uuid],
) -> Result<Option<(Entry, bool)>, WorkerError> {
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
         RETURNING id, resource_kind, external_kb_id, external_doc_id, attempts",
    )
    .bind(tenant.as_uuid())
    .bind(LEASE_SECS)
    .bind(only_due)
    .bind(entry)
    .bind(kb)
    .bind(tried)
    .fetch_optional(tx.conn())
    .await?;
    let Some(entry) = claimed else {
        return Ok(None);
    };
    let in_use = is_in_use(&mut tx, &entry).await?;
    tx.commit().await?;
    Ok(Some((entry, in_use)))
}

async fn is_in_use(tx: &mut TenantTx<'_>, entry: &Entry) -> Result<bool, WorkerError> {
    let tenant = tx.tenant_id().as_uuid();
    let sql = if entry.resource_kind == "document" {
        "SELECT EXISTS(SELECT 1 FROM kb_documents WHERE tenant_id = $1 AND external_doc_id = $2)"
    } else {
        "SELECT EXISTS(SELECT 1 FROM knowledge_base_refs \
                       WHERE tenant_id = $1 AND external_kb_id = $2)"
    };
    let remote_id = if entry.resource_kind == "document" {
        entry.external_doc_id.as_deref()
    } else {
        Some(entry.external_kb_id.as_str())
    };
    Ok(sqlx::query_scalar(sql)
        .bind(tenant)
        .bind(remote_id)
        .fetch_one(tx.conn())
        .await?)
}

enum DeleteError {
    NoRemoteId,
    Service(KnowledgeError),
}

/// The client reports a `404` as success: what does not exist is deleted.
async fn delete_one(service: &RantaiKbService, entry: &Entry) -> Result<(), DeleteError> {
    let is_document = entry.resource_kind == "document";
    let remote_id = if is_document {
        entry.external_doc_id.as_deref().unwrap_or_default()
    } else {
        &entry.external_kb_id
    };
    // An empty id would name the whole collection of documents or bases.
    if remote_id.trim().is_empty() {
        return Err(DeleteError::NoRemoteId);
    }
    let deleted = if is_document {
        service.delete_document(remote_id).await
    } else {
        service.delete_kb(remote_id).await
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
