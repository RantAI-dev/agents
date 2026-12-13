//! Follows the jobs that index documents in `rantai-kb` until each document is `ready` or `failed`,
//! whether or not somebody has the page open.
//!
//! A document can be reindexed while the answer about its old job is on the way. Every result is
//! therefore stored against the run it belongs to: the job id and the moment that run started.

use agents_db::{DbPool, TenantTx};
use agents_kb::{IngestOutcome, KnowledgeError, RantaiKbService};
use agents_kernel::TenantId;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::WorkerError;
use crate::kb_deletions::{RemoteCopy, queue_copy};

/// How long a document may be indexing before it counts as failed.
const MAX_AGE_HOURS: i32 = 24;
const EXPIRED: &str = "Indexing did not finish within 24 hours. Reindex the document to try again.";

/// Longer than the service client's 30-second timeout, so a live worker never loses its lease.
const LEASE_SECS: i64 = 120;

/// Documents per tenant and pass, so one large import cannot hold up the other tenants.
const PASS_LIMIT: u64 = 200;

/// One run of one document through the service.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IngestRun {
    #[sqlx(rename = "id")]
    pub document_id: Uuid,
    #[sqlx(rename = "ingest_job_id")]
    pub job_id: Option<String>,
    #[sqlx(rename = "ingest_started_at")]
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IngestReport {
    /// Documents that became `ready` or `failed`.
    pub settled: u64,
    /// Documents to ask about again.
    pub waiting: u64,
    /// The service could not be reached, so only documents past their age were settled.
    pub unreachable: bool,
}

/// The copies of a document at the moment its run ends.
#[derive(sqlx::FromRow)]
struct Copies {
    kb_id: Uuid,
    status: String,
    external_doc_id: Option<String>,
    replacement_doc_id: Option<String>,
    replaces_ready: bool,
}

/// What becomes of the document, and the copy that is of no use any more.
struct End {
    status: &'static str,
    error_message: Option<String>,
    external_doc_id: Option<String>,
    job_id: Option<String>,
    failed_job_id: Option<String>,
    unused: Option<String>,
}

/// A replacement takes over only once it is ready. One that failed leaves the document as it was
/// before, except that it says so.
fn end_of(run: &IngestRun, copies: Copies, outcome: &IngestOutcome) -> End {
    let is_ready = outcome.status == "ready";
    match copies.replacement_doc_id {
        None => End {
            status: outcome.status,
            error_message: outcome.error_message.clone(),
            external_doc_id: copies.external_doc_id,
            job_id: run.job_id.clone(),
            failed_job_id: None,
            unused: None,
        },
        Some(new) if is_ready => End {
            status: "ready",
            error_message: None,
            external_doc_id: Some(new),
            job_id: run.job_id.clone(),
            failed_job_id: None,
            unused: copies.external_doc_id,
        },
        Some(new) => {
            let (status, what) = if copies.replaces_ready {
                (
                    "ready",
                    "Reindexing failed, and the earlier version is still in use.",
                )
            } else {
                ("failed", "Reindexing failed.")
            };
            let why = outcome.error_message.as_deref().unwrap_or_default();
            End {
                status,
                error_message: Some(format!("{what} {why}")),
                external_doc_id: copies.external_doc_id,
                // The job belongs to the copy that goes, so nothing may run it again.
                job_id: None,
                failed_job_id: run.job_id.clone(),
                unused: Some(new),
            }
        }
    }
}

/// Ends `run` with what the service said, unless the document has started another one since or is
/// ready already. An answer that says the job still runs ends nothing. Returns whether something was
/// stored. The polling route and the worker both write through this.
///
/// The document takes over its replacement, or drops it, in the same transaction that queues the
/// other copy for deletion.
///
/// # Errors
/// Returns a database error on failure.
pub async fn store_outcome(
    tx: &mut TenantTx<'_>,
    run: &IngestRun,
    outcome: &IngestOutcome,
) -> Result<bool, WorkerError> {
    if outcome.status == "indexing" {
        return Ok(false);
    }
    let tenant = tx.tenant_id().as_uuid();
    let copies: Option<Copies> = sqlx::query_as(
        "SELECT kb_id, status, external_doc_id, replacement_doc_id, replaces_ready \
         FROM kb_documents \
         WHERE tenant_id = $1 AND id = $2 AND ingest_job_id IS NOT DISTINCT FROM $3 \
           AND ingest_started_at = $4 FOR UPDATE",
    )
    .bind(tenant)
    .bind(run.document_id)
    .bind(&run.job_id)
    .bind(run.started_at)
    .fetch_optional(tx.conn())
    .await?;
    // A failure may still turn out well: the worker stops waiting after a day, the service does not.
    let Some(copies) = copies.filter(|now| {
        now.status == "indexing" || (now.status == "failed" && outcome.status == "ready")
    }) else {
        return Ok(false);
    };
    let kb_id = copies.kb_id;
    let end = end_of(run, copies, outcome);
    sqlx::query(
        "UPDATE kb_documents \
         SET status = $3, error_message = $4, external_doc_id = $5, ingest_job_id = $6, \
             replacement_failed_job_id = $7, replacement_doc_id = NULL, replaces_ready = false, \
             updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(run.document_id)
    .bind(end.status)
    .bind(&end.error_message)
    .bind(&end.external_doc_id)
    .bind(&end.job_id)
    .bind(&end.failed_job_id)
    .execute(tx.conn())
    .await?;
    if let Some(unused) = &end.unused {
        let copy = RemoteCopy::Document(unused);
        queue_copy(tx, kb_id, run.document_id, copy).await?;
    }
    Ok(true)
}

/// The tenants with documents to ask about.
///
/// # Errors
/// Returns a database error on failure.
pub async fn due_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM kb_documents \
         WHERE status = 'indexing' AND ingest_next_poll_at <= now()",
    )
    .fetch_all(pool.raw_pool())
    .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Asks about the documents of one tenant that are due. Safe to run from several workers at once.
/// Without a service nothing can be asked, and only documents past their age are settled.
///
/// # Errors
/// Returns a database error on failure. An error of the service only means asking again later.
pub async fn follow_tenant(
    pool: &DbPool,
    mut service: Option<&RantaiKbService>,
    tenant: TenantId,
) -> Result<IngestReport, WorkerError> {
    let mut report = IngestReport::default();
    while report.settled + report.waiting < PASS_LIMIT {
        let Some(claimed) = claim(pool, tenant, service.is_none()).await? else {
            break;
        };
        let mut outcome = None;
        if let (Some(service), Some(job)) = (service, claimed.run.job_id.as_deref()) {
            match service.get_job(job).await {
                Ok(view) => outcome = Some(view.outcome()).filter(|o| o.status != "indexing"),
                Err(error) => {
                    tracing::warn!(
                        tenant_id = %tenant,
                        document_id = %claimed.run.document_id,
                        attempts = claimed.ingest_poll_attempts,
                        error = error.code(),
                        "indexing status could not be read; it will be asked again"
                    );
                    // Each further call would wait for the same timeout.
                    if matches!(error, KnowledgeError::Transport) {
                        report.unreachable = true;
                    }
                }
            }
        }
        if report.unreachable {
            service = None;
        }
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let settled = match outcome {
            Some(outcome) => store_outcome(&mut tx, &claimed.run, &outcome).await?,
            None if claimed.is_expired => {
                let expired = IngestOutcome {
                    status: "failed",
                    error_message: Some(EXPIRED.to_owned()),
                };
                store_outcome(&mut tx, &claimed.run, &expired).await?
            }
            None => {
                ask_later(&mut tx, &claimed).await?;
                false
            }
        };
        tx.commit().await?;
        if settled {
            report.settled += 1;
        } else {
            report.waiting += 1;
        }
    }
    Ok(report)
}

#[derive(sqlx::FromRow)]
struct Claimed {
    #[sqlx(flatten)]
    run: IngestRun,
    ingest_poll_attempts: i32,
    is_expired: bool,
}

async fn claim(
    pool: &DbPool,
    tenant: TenantId,
    only_expired: bool,
) -> Result<Option<Claimed>, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let claimed = sqlx::query_as(
        "UPDATE kb_documents \
         SET ingest_poll_attempts = ingest_poll_attempts + 1, \
             ingest_next_poll_at = now() + make_interval(secs => $2) \
         WHERE tenant_id = $1 AND id = ( \
           SELECT id FROM kb_documents \
           WHERE tenant_id = $1 AND status = 'indexing' AND ingest_next_poll_at <= now() \
             AND (NOT $3 OR ingest_started_at <= now() - make_interval(hours => $4)) \
           ORDER BY ingest_next_poll_at, id LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING id, ingest_job_id, ingest_started_at, ingest_poll_attempts, \
                   ingest_started_at <= now() - make_interval(hours => $4) AS is_expired",
    )
    .bind(tenant.as_uuid())
    .bind(LEASE_SECS)
    .bind(only_expired)
    .bind(MAX_AGE_HOURS)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(claimed)
}

/// Asks again after 15, 30, 60… seconds, and every 10 minutes at most.
async fn ask_later(tx: &mut TenantTx<'_>, claimed: &Claimed) -> Result<(), WorkerError> {
    let tenant = tx.tenant_id().as_uuid();
    // Fenced on the attempts as well: a worker that overran its lease must not end the next one's.
    sqlx::query(
        "UPDATE kb_documents \
         SET ingest_next_poll_at = now() + LEAST( \
               interval '15 seconds' * 2 ^ LEAST(ingest_poll_attempts - 1, 20), \
               interval '10 minutes') \
         WHERE tenant_id = $1 AND id = $2 AND ingest_started_at = $3 \
           AND ingest_poll_attempts = $4",
    )
    .bind(tenant)
    .bind(claimed.run.document_id)
    .bind(claimed.run.started_at)
    .bind(claimed.ingest_poll_attempts)
    .execute(tx.conn())
    .await?;
    Ok(())
}
