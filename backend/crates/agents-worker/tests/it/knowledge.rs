//! What is still open with `rantai-kb` is finished by the worker: deletions of things that are gone
//! here, and documents that are being indexed.
//!
//! The service is a loopback stub, so these tests exercise the real client. Every test works on its
//! own tenant and runs the per-tenant functions, so tests that share the database do not meet.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agents_db::DbPool;
use agents_kb::{IngestOutcome, RantaiKbService};
use agents_kernel::{TenantId, UserId};
use agents_worker::kb_deletions::{self, DeletionReport, Pick, drain_tenant};
use agents_worker::kb_ingest::{self, IngestReport, IngestRun, follow_tenant, store_outcome};
use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use sqlx::FromRow;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{BoxError, seed_tenant, test_urls};

type TestResult<T = ()> = Result<T, BoxError>;

#[derive(Default)]
struct Script {
    calls: Vec<String>,
    /// Status codes by path, when not 200.
    refuse: BTreeMap<String, u16>,
    /// `(status, error)` by job id; a job without an entry is running.
    jobs: BTreeMap<String, (String, Option<String>)>,
    /// The document each job works on.
    documents: BTreeMap<String, String>,
    /// The path whose answer waits for [`Service::go`].
    hold: Option<String>,
}

#[derive(Clone)]
struct Service {
    client: Arc<RantaiKbService>,
    script: Arc<Mutex<Script>>,
    asked: Arc<Semaphore>,
    go: Arc<Semaphore>,
}

impl Service {
    async fn start() -> TestResult<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let service = Self {
            client: Arc::new(RantaiKbService::with_pinned_origin(&origin, "key")?),
            script: Arc::default(),
            asked: Arc::new(Semaphore::new(0)),
            go: Arc::new(Semaphore::new(0)),
        };
        let app = Router::new()
            .fallback(Self::answer)
            .with_state(service.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(service)
    }

    /// A service nobody listens for.
    async fn away() -> TestResult<RantaiKbService> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        drop(listener);
        Ok(RantaiKbService::with_pinned_origin(&origin, "key")?)
    }

    async fn answer(State(service): State<Self>, method: Method, uri: Uri) -> Response {
        let path = uri.path().to_owned();
        let (answer, held) = {
            let mut script = service.lock();
            script.calls.push(format!("{method} {path}"));
            let refused = script.refuse.get(&path).copied();
            let job = path.strip_prefix("/v1/jobs/").map(|id| {
                let (status, error) = script
                    .jobs
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| ("running".to_owned(), None));
                let document = script.documents.get(id);
                json!({ "id": id, "status": status, "error": error, "documentId": document })
            });
            let held = script.hold.as_deref() == Some(path.as_str());
            ((refused, job), held)
        };
        // Long enough for a second worker to come by.
        tokio::time::sleep(Duration::from_millis(10)).await;
        if held {
            service.asked.add_permits(1);
            if let Ok(permit) = service.go.acquire().await {
                permit.forget();
            }
        }
        match answer {
            (Some(code), _) => StatusCode::from_u16(code)
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
                .into_response(),
            (None, job) => axum::Json(job.unwrap_or_else(|| json!({}))).into_response(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn refuse(&self, path: &str, code: u16) {
        self.lock().refuse.insert(path.to_owned(), code);
    }

    fn job(&self, id: &str, status: &str, error: Option<&str>) {
        let answer = (status.to_owned(), error.map(str::to_owned));
        self.lock().jobs.insert(id.to_owned(), answer);
    }

    /// The calls since the last time this was asked, in a fixed order.
    fn calls(&self) -> Vec<String> {
        let mut calls = std::mem::take(&mut self.lock().calls);
        calls.sort();
        calls
    }
}

struct Fx {
    app: DbPool,
    worker: DbPool,
    tenant: TenantId,
    user: UserId,
}

#[derive(Debug, FromRow)]
struct Entry {
    attempts: i32,
    last_error: Option<String>,
    done: bool,
    /// Minutes until the next try.
    wait: f64,
}

#[derive(Debug, FromRow, PartialEq)]
struct Document {
    status: String,
    error_message: Option<String>,
    ingest_job_id: Option<String>,
}

impl Fx {
    async fn new() -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url, worker_url)) = test_urls()? else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 1).await?;
        migrator.migrate().await?;
        let (tenant, user) = (TenantId::new(), UserId::new());
        let app = DbPool::connect(&app_url, 4).await?;
        seed_tenant(&app, tenant, user, "knowledge").await?;
        Ok(Some(Self {
            app,
            worker: DbPool::connect(&worker_url, 8).await?,
            tenant,
            user,
        }))
    }

    async fn run(&self, sql: &str, id: Uuid) -> TestResult {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let done = sqlx::query(sql)
            .bind(self.tenant.as_uuid())
            .bind(id)
            .execute(tx.conn())
            .await?;
        assert_eq!(done.rows_affected(), 1, "{sql}");
        tx.commit().await?;
        Ok(())
    }

    /// Queues the remote copy `remote` of a document that is gone, or a whole base when it is `None`.
    async fn queue(&self, kb: &str, remote: Option<&str>, kind: &str) -> TestResult<Uuid> {
        let id = Uuid::now_v7();
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO kb_deletion_outbox \
               (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id) \
             VALUES ($1, $2, $3, $1, $1, $4, $5)",
        )
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(kind)
        .bind(kb)
        .bind(remote)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn entry(&self, id: Uuid) -> TestResult<Entry> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let entry = sqlx::query_as(
            "SELECT attempts, last_error, completed_at IS NOT NULL AS done, \
                    (extract(epoch FROM next_attempt_at - now()) / 60)::float8 AS wait \
             FROM kb_deletion_outbox WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(entry)
    }

    async fn drain(&self, service: &Service, pick: Pick) -> TestResult<DeletionReport> {
        Ok(drain_tenant(&self.worker, &service.client, self.tenant, pick).await?)
    }

    /// A document that `job` is indexing.
    async fn indexing(&self, job: &str) -> TestResult<Uuid> {
        let (kb, id) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO knowledge_base_refs \
               (id, tenant_id, external_kb_id, name, description, backend_kind, owner_user_id) \
             VALUES ($1, $2, $3, 'Base', '', 'rantai_kb', $4)",
        )
        .bind(kb)
        .bind(self.tenant.as_uuid())
        .bind(format!("col_{kb}"))
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO kb_documents \
               (id, tenant_id, kb_id, title, filename, content_text, status, external_doc_id, \
                ingest_job_id) \
             VALUES ($1, $2, $3, 'Doc', 'doc.md', 'text', 'indexing', $4, $5)",
        )
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(kb)
        .bind(format!("doc_{id}"))
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn document(&self, id: Uuid) -> TestResult<Document> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let document = sqlx::query_as(
            "SELECT status, error_message, ingest_job_id FROM kb_documents WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(document)
    }

    /// Seconds until the service is asked about a document again.
    async fn next_poll(&self, id: Uuid) -> TestResult<f64> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let wait = sqlx::query_scalar(
            "SELECT extract(epoch FROM ingest_next_poll_at - now())::float8 \
             FROM kb_documents WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(wait)
    }

    async fn make_due(&self, id: Uuid) -> TestResult {
        self.run(
            "UPDATE kb_documents SET ingest_next_poll_at = now() WHERE tenant_id = $1 AND id = $2",
            id,
        )
        .await
    }

    async fn follow(&self, service: &Service) -> TestResult<IngestReport> {
        Ok(follow_tenant(&self.worker, Some(&service.client), self.tenant).await?)
    }
}

/// What a document has at the service.
#[derive(Debug, FromRow, PartialEq)]
struct Copies {
    status: String,
    external_doc_id: Option<String>,
    replacement_doc_id: Option<String>,
    ingest_job_id: Option<String>,
}

impl Fx {
    async fn copies(&self, id: Uuid) -> TestResult<Copies> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let copies = sqlx::query_as(
            "SELECT status, external_doc_id, replacement_doc_id, ingest_job_id \
             FROM kb_documents WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(copies)
    }

    /// A document that was ready, and that `job` is indexing again as `new_{job}`.
    async fn replacing(&self, job: &str) -> TestResult<Uuid> {
        let id = self.indexing(job).await?;
        self.run(
            &format!(
                "UPDATE kb_documents SET replacement_doc_id = 'new_{job}', replaces_ready = true \
                 WHERE tenant_id = $1 AND id = $2"
            ),
            id,
        )
        .await?;
        Ok(id)
    }

    /// The remote documents that wait to be deleted.
    async fn waiting(&self) -> TestResult<Vec<String>> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let waiting = sqlx::query_scalar(
            "SELECT external_doc_id FROM kb_deletion_outbox \
             WHERE completed_at IS NULL AND external_doc_id IS NOT NULL ORDER BY external_doc_id",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(waiting)
    }
}

fn indexing(job: &str) -> Document {
    Document {
        status: "indexing".to_owned(),
        error_message: None,
        ingest_job_id: Some(job.to_owned()),
    }
}

// ---------------------------------------------------------------------------
// Deletions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_deletion_is_finished_after_its_base_is_gone() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let collection = f.queue("col a/b", None, "kb").await?;
    let document = f.queue("col", Some("doc_1"), "document").await?;
    // Deleted by somebody else already.
    let missing = f.queue("col", Some("doc_2"), "document").await?;
    service.refuse("/v1/documents/doc_2", 404);

    assert!(
        kb_deletions::due_tenants(&f.worker)
            .await?
            .contains(&f.tenant)
    );
    let report = f.drain(&service, Pick::Due).await?;
    assert_eq!((report.deleted, report.failed), (3, 0));
    for id in [collection, document, missing] {
        let entry = f.entry(id).await?;
        assert!(entry.done && entry.last_error.is_none(), "{entry:?}");
    }
    assert_eq!(
        service.calls(),
        [
            "DELETE /v1/documents/doc_1",
            "DELETE /v1/documents/doc_2",
            "DELETE /v1/knowledge-bases/col%20a%2Fb",
        ]
    );
    assert!(
        !kb_deletions::due_tenants(&f.worker)
            .await?
            .contains(&f.tenant)
    );
    f.drain(&service, Pick::Due).await?;
    assert_eq!(service.calls(), Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_deletion_nobody_confirmed_stays_pending_and_waits_longer_each_time() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let id = f.queue("col", Some("doc_1"), "document").await?;
    service.refuse("/v1/documents/doc_1", 500);
    for (attempts, minutes) in [(1, 1.0), (2, 2.0), (3, 4.0)] {
        let report = f.drain(&service, Pick::Entry(id)).await?;
        assert_eq!((report.deleted, report.failed), (0, 1));
        let entry = f.entry(id).await?;
        assert!(!entry.done, "{entry:?}");
        assert_eq!(entry.attempts, attempts);
        assert_eq!(entry.last_error.as_deref(), Some("upstream_failed"));
        assert!((entry.wait - minutes).abs() < 0.2, "{entry:?}");
    }
    // The sweep waits for the backoff; a person who asks does not.
    service.calls();
    service.lock().refuse.clear();
    assert_eq!(
        f.drain(&service, Pick::Due).await?,
        DeletionReport::default()
    );
    assert_eq!(service.calls(), Vec::<String>::new());
    assert_eq!(f.drain(&service, Pick::KnowledgeBase(id)).await?.deleted, 1);
    assert!(f.entry(id).await?.done);
    Ok(())
}

#[tokio::test]
async fn an_unreachable_service_leaves_everything_pending() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let first = f.queue("col", Some("doc_1"), "document").await?;
    let second = f.queue("col", Some("doc_2"), "document").await?;
    let away = Service::away().await?;
    let report = drain_tenant(&f.worker, &away, f.tenant, Pick::Due).await?;
    assert!(report.unreachable);
    assert_eq!((report.deleted, report.failed), (0, 1));
    let (tried, untouched) = (f.entry(first).await?, f.entry(second).await?);
    assert_eq!(tried.last_error.as_deref(), Some("unreachable"));
    assert_eq!((tried.done, untouched.done), (false, false));
    assert_eq!((tried.attempts, untouched.attempts), (1, 0));
    Ok(())
}

#[tokio::test]
async fn two_workers_never_delete_the_same_thing_twice() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let mut expected = Vec::new();
    for number in 10..22 {
        let remote = format!("doc_{number}");
        f.queue("col", Some(&remote), "document").await?;
        expected.push(format!("DELETE /v1/documents/{remote}"));
    }
    let (a, b, c) = tokio::join!(
        f.drain(&service, Pick::Due),
        f.drain(&service, Pick::Due),
        f.drain(&service, Pick::Due)
    );
    let each = [a?.deleted, b?.deleted, c?.deleted];
    assert_eq!(service.calls(), expected);
    assert_eq!(each.iter().sum::<u64>(), 12);
    assert!(
        each.iter().filter(|count| **count > 0).count() > 1,
        "{each:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_tenant_on_legal_hold_keeps_its_remote_copies() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let id = f.queue("col", Some("doc_1"), "document").await?;
    let mut tx = f.app.begin_tenant(f.tenant, Some(f.user)).await?;
    sqlx::query(
        "INSERT INTO tenant_retention_policies (tenant_id, legal_hold) VALUES ($1, true) \
         ON CONFLICT (tenant_id) DO UPDATE SET legal_hold = true",
    )
    .bind(f.tenant.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    for pick in [Pick::Due, Pick::Entry(id)] {
        assert_eq!(f.drain(&service, pick).await?, DeletionReport::default());
    }
    assert_eq!(service.calls(), Vec::<String>::new());
    assert!(!f.entry(id).await?.done);

    let mut tx = f.app.begin_tenant(f.tenant, Some(f.user)).await?;
    sqlx::query("UPDATE tenant_retention_policies SET legal_hold = false WHERE tenant_id = $1")
        .bind(f.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(f.drain(&service, Pick::Due).await?.deleted, 1);
    Ok(())
}

#[tokio::test]
async fn what_a_live_row_still_names_is_not_deleted() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let live = f.indexing("job_1").await?;
    let mut tx = f.app.begin_tenant(f.tenant, Some(f.user)).await?;
    let (kb, collection): (Uuid, String) = sqlx::query_as(
        "SELECT k.id, k.external_kb_id FROM knowledge_base_refs k \
         JOIN kb_documents d ON d.kb_id = k.id WHERE d.id = $1",
    )
    .bind(live)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let entries = [
        f.queue(&collection, Some(&format!("doc_{live}")), "document")
            .await?,
        f.queue(&collection, None, "kb").await?,
        // Without an id the call would go to the list of all documents.
        f.queue(&collection, None, "document").await?,
    ];
    assert_eq!(f.drain(&service, Pick::Due).await?.failed, 3);
    assert_eq!(service.calls(), Vec::<String>::new());
    for (id, reason) in entries
        .into_iter()
        .zip(["still_in_use", "still_in_use", "no_remote_id"])
    {
        let entry = f.entry(id).await?;
        assert_eq!(entry.last_error.as_deref(), Some(reason));
        assert!(!entry.done);
    }

    f.run(
        "DELETE FROM knowledge_base_refs WHERE tenant_id = $1 AND id = $2",
        kb,
    )
    .await?;
    for id in entries.iter().take(2) {
        assert_eq!(f.drain(&service, Pick::Entry(*id)).await?.deleted, 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_known_only_by_its_job_is_looked_up_and_deleted() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let queue = async |job: &str| -> TestResult<Uuid> {
        let id = f.queue("col", None, "document").await?;
        f.run(
            &format!(
                "UPDATE kb_deletion_outbox SET external_job_id = '{job}' \
                 WHERE tenant_id = $1 AND id = $2"
            ),
            id,
        )
        .await?;
        Ok(id)
    };
    let live = f.indexing("job_other").await?;
    for (job, document, status, code, deleted, why) in [
        (
            "job_1",
            Some("doc_1".to_owned()),
            "succeeded",
            200,
            true,
            None,
        ),
        // Nothing to delete: the job never got to a document, or nobody knows it.
        ("job_2", None, "failed", 200, true, None),
        ("job_3", None, "running", 404, true, None),
        // Not yet, or not at all while a live row names it.
        (
            "job_4",
            None,
            "running",
            200,
            false,
            Some("job_has_no_document_yet"),
        ),
        (
            "job_5",
            None,
            "running",
            500,
            false,
            Some("upstream_failed"),
        ),
        (
            "job_6",
            Some(format!("doc_{live}")),
            "succeeded",
            200,
            false,
            Some("still_in_use"),
        ),
        // It made a document, and does not say which: somebody has to look.
        (
            "job_7",
            None,
            "succeeded",
            200,
            false,
            Some("job_succeeded_without_document"),
        ),
        (
            "job_8",
            Some(" ".to_owned()),
            "succeeded",
            200,
            false,
            Some("job_succeeded_without_document"),
        ),
    ] {
        service.job(job, status, None);
        if let Some(document) = &document {
            let mut script = service.lock();
            script.documents.insert(job.to_owned(), document.clone());
        }
        if code != 200 {
            service.refuse(&format!("/v1/jobs/{job}"), code);
        }
        let entry = queue(job).await?;
        f.drain(&service, Pick::Entry(entry)).await?;
        let entry = f.entry(entry).await?;
        assert_eq!(
            (entry.done, entry.last_error.as_deref()),
            (deleted, why),
            "{job}"
        );
        assert!(deleted || entry.wait > 0.5, "{job} is tried again later");
        let deletes: Vec<String> = service
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("DELETE"))
            .collect();
        let expected: &[&str] = if job == "job_1" {
            &["DELETE /v1/documents/doc_1"]
        } else {
            &[]
        };
        assert_eq!(deletes, expected, "{job}");
    }
    Ok(())
}

#[tokio::test]
async fn the_worker_sees_no_text_and_changes_one_tenant_at_a_time() -> TestResult {
    let (Some(f), Some(other)) = (Fx::new().await?, Fx::new().await?) else {
        return Ok(());
    };
    let service = Service::start().await?;
    let mine = f.queue("col", Some("doc_mine"), "document").await?;
    let theirs = other.queue("col", Some("doc_theirs"), "document").await?;
    let document = other.indexing("job_theirs").await?;
    f.drain(&service, Pick::Due).await?;
    f.drain(&service, Pick::Entry(theirs)).await?;
    f.follow(&service).await?;
    assert_eq!(service.calls(), ["DELETE /v1/documents/doc_mine"]);
    assert!(f.entry(mine).await?.done);
    assert!(!other.entry(theirs).await?.done);

    // The database holds the same line, whatever the worker's queries say.
    let mut tx = f.worker.begin_tenant(f.tenant, None).await?;
    for (sql, id) in [
        (
            "UPDATE kb_deletion_outbox SET attempts = 9 WHERE id = $1",
            theirs,
        ),
        (
            "UPDATE kb_documents SET status = 'failed' WHERE id = $1",
            document,
        ),
    ] {
        let done = sqlx::query(sql).bind(id).execute(tx.conn()).await?;
        assert_eq!(done.rows_affected(), 0, "{sql}");
    }
    drop(tx);
    for sql in [
        "SELECT title FROM kb_documents",
        "SELECT content_text FROM kb_documents",
        "SELECT name FROM knowledge_base_refs",
    ] {
        let mut tx = f.worker.begin_tenant(f.tenant, None).await?;
        let refused = sqlx::query(sql).execute(tx.conn()).await;
        let code = refused
            .err()
            .and_then(|error| Some(error.as_database_error()?.code()?.into_owned()));
        assert_eq!(code.as_deref(), Some("42501"), "{sql}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Indexing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn documents_settle_without_anybody_polling() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let (good, bad, slow) = (
        f.indexing("job_good").await?,
        f.indexing("job_bad").await?,
        f.indexing("job_slow").await?,
    );
    service.job("job_good", "succeeded", None);
    service.job("job_bad", "failed", Some("No text found."));
    assert!(kb_ingest::due_tenants(&f.worker).await?.contains(&f.tenant));
    let report = f.follow(&service).await?;
    assert_eq!((report.settled, report.waiting), (2, 1));
    assert_eq!(f.document(good).await?.status, "ready");
    let failed = f.document(bad).await?;
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.error_message.as_deref(), Some("No text found."));
    assert_eq!(f.document(slow).await?, indexing("job_slow"));

    // The slow one is left alone for a while, and longer each time.
    assert!((f.next_poll(slow).await? - 15.0).abs() < 5.0);
    service.calls();
    f.follow(&service).await?;
    assert_eq!(service.calls(), Vec::<String>::new());
    f.make_due(slow).await?;
    f.follow(&service).await?;
    assert!((f.next_poll(slow).await? - 30.0).abs() < 5.0);

    // A service that fails says nothing about the document.
    service.refuse("/v1/jobs/job_slow", 500);
    f.make_due(slow).await?;
    f.follow(&service).await?;
    assert_eq!(f.document(slow).await?, indexing("job_slow"));
    service.lock().refuse.clear();
    service.job("job_slow", "succeeded", None);
    f.make_due(slow).await?;
    assert_eq!(f.follow(&service).await?.settled, 1);
    assert_eq!(f.document(slow).await?.status, "ready");
    Ok(())
}

#[tokio::test]
async fn the_answer_about_an_old_run_never_overwrites_a_newer_one() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    // A reindex gets a new job, or runs the same one again.
    for (next_job, answer, hours) in [
        ("job_new", "failed", 0),
        ("job_old", "failed", 0),
        ("job_old", "running", 0),
        ("job_old", "running", 25),
    ] {
        let service = Service::start().await?;
        let id = f.indexing("job_old").await?;
        f.run(
            &format!(
                "UPDATE kb_documents SET ingest_started_at = now() - interval '{hours} hours' \
                 WHERE tenant_id = $1 AND id = $2"
            ),
            id,
        )
        .await?;
        service.job("job_old", answer, Some("Old news."));
        service.lock().hold = Some("/v1/jobs/job_old".to_owned());
        let reindex = async {
            service.asked.acquire().await?.forget();
            f.run(
                &format!(
                    "UPDATE kb_documents SET ingest_job_id = '{next_job}', \
                       ingest_started_at = clock_timestamp(), ingest_poll_attempts = 0, \
                       ingest_next_poll_at = now() + interval '1 hour' \
                     WHERE tenant_id = $1 AND id = $2"
                ),
                id,
            )
            .await?;
            service.go.add_permits(1);
            Ok::<_, BoxError>(())
        };
        let (report, reindexed) = tokio::join!(f.follow(&service), reindex);
        reindexed?;
        assert_eq!(report?.settled, 0);
        assert_eq!(f.document(id).await?, indexing(next_job));
        // Nor does it touch when the new run is asked about.
        assert!(f.next_poll(id).await? > 3_000.0);

        // The same answer counts once the run it is about is the current one.
        service.lock().hold = None;
        service.job(next_job, "failed", Some("New news."));
        f.make_due(id).await?;
        assert_eq!(f.follow(&service).await?.settled, 1);
        let settled = f.document(id).await?;
        assert_eq!(settled.error_message.as_deref(), Some("New news."));
    }
    Ok(())
}

#[tokio::test]
async fn a_document_that_never_finishes_fails_after_a_day() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let age = async |id: Uuid, hours: i32| {
        let sql = format!(
            "UPDATE kb_documents SET ingest_started_at = now() - interval '{hours} hours' \
             WHERE tenant_id = $1 AND id = $2"
        );
        f.run(&sql, id).await
    };
    // With the service there, gone, and not configured.
    let away = Service::away().await?;
    // The documents that are not late: each is asked about, one finds out, or none is asked about.
    for (client, asked) in [(Some(&*service.client), 2), (Some(&away), 1), (None, 0)] {
        let (old, young) = (f.indexing("job_old").await?, f.indexing("job_young").await?);
        let other = f.indexing("job_other").await?;
        age(old, 25).await?;
        age(young, 23).await?;
        f.make_due(old).await?;
        let report = follow_tenant(&f.worker, client, f.tenant).await?;
        assert_eq!((report.settled, report.waiting), (1, asked));
        let failed = f.document(old).await?;
        assert_eq!(failed.status, "failed");
        assert!(
            failed
                .error_message
                .is_some_and(|message| message.contains("24 hours"))
        );
        assert_eq!(f.document(young).await?, indexing("job_young"));
        for id in [young, other] {
            f.run(
                "DELETE FROM kb_documents WHERE tenant_id = $1 AND id = $2",
                id,
            )
            .await?;
        }
    }
    // Late is not too late: the service's own answer counts first.
    let late = f.indexing("job_late").await?;
    age(late, 25).await?;
    service.job("job_late", "succeeded", None);
    f.follow(&service).await?;
    assert_eq!(f.document(late).await?.status, "ready");
    Ok(())
}

#[tokio::test]
async fn two_workers_ask_about_each_document_once() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let mut expected = Vec::new();
    for number in 10..20 {
        f.indexing(&format!("job_{number}")).await?;
        expected.push(format!("GET /v1/jobs/job_{number}"));
    }
    let (a, b) = tokio::join!(f.follow(&service), f.follow(&service));
    assert_eq!(a?.waiting + b?.waiting, 10);
    assert_eq!(service.calls(), expected);
    Ok(())
}

// ---------------------------------------------------------------------------
// Replacements
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_worker_ends_a_replacement_for_better_or_worse() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let service = Service::start().await?;
    let (good, bad, late) = (
        f.replacing("job_good").await?,
        f.replacing("job_bad").await?,
        f.replacing("job_late").await?,
    );
    f.run(
        "UPDATE kb_documents SET ingest_started_at = now() - interval '25 hours' \
         WHERE tenant_id = $1 AND id = $2",
        late,
    )
    .await?;
    service.job("job_good", "succeeded", None);
    service.job("job_bad", "failed", Some("No text found."));
    // While it lasts, neither copy may be deleted.
    let early = f.queue("col", Some("new_job_good"), "document").await?;
    f.drain(&service, Pick::Entry(early)).await?;
    assert_eq!(
        f.entry(early).await?.last_error.as_deref(),
        Some("still_in_use")
    );
    f.run(
        "DELETE FROM kb_deletion_outbox WHERE tenant_id = $1 AND id = $2",
        early,
    )
    .await?;

    assert_eq!(f.follow(&service).await?.settled, 3);
    let copies = |external: String, job: Option<&str>| Copies {
        status: "ready".to_owned(),
        external_doc_id: Some(external),
        replacement_doc_id: None,
        ingest_job_id: job.map(str::to_owned),
    };
    let swapped = copies("new_job_good".to_owned(), Some("job_good"));
    assert_eq!(f.copies(good).await?, swapped);
    assert_eq!(f.copies(bad).await?, copies(format!("doc_{bad}"), None));
    assert_eq!(f.copies(late).await?, copies(format!("doc_{late}"), None));
    for (id, why) in [(bad, "No text found."), (late, "24 hours")] {
        let message = f.document(id).await?.error_message.unwrap_or_default();
        assert!(message.contains("Reindexing failed"), "{message}");
        assert!(message.contains(why), "{message}");
    }
    let mut unused = vec![
        format!("doc_{good}"),
        "new_job_bad".to_owned(),
        "new_job_late".to_owned(),
    ];
    unused.sort();
    assert_eq!(f.waiting().await?, unused);
    Ok(())
}

#[tokio::test]
async fn of_two_answers_about_one_run_the_first_end_stands() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let says = |status: &str| IngestOutcome::new(status, Some("Broke."));
    for (first, second, kept) in [
        ("succeeded", "running", "ready"),
        ("succeeded", "failed", "ready"),
        ("failed", "running", "failed"),
        // The one that may still turn out well.
        ("failed", "succeeded", "ready"),
    ] {
        let id = f.indexing("job").await?;
        let mut tx = f.app.begin_tenant(f.tenant, Some(f.user)).await?;
        let run: IngestRun = sqlx::query_as(
            "SELECT id, ingest_job_id, ingest_started_at FROM kb_documents WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
        assert!(store_outcome(&mut tx, &run, &says(first)).await?);
        let stored = store_outcome(&mut tx, &run, &says(second)).await?;
        tx.commit().await?;
        assert_eq!(stored, (first, second) == ("failed", "succeeded"));
        assert_eq!(f.document(id).await?.status, kept, "{first}, {second}");
    }
    Ok(())
}

#[tokio::test]
async fn two_workers_end_one_replacement_once() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let id = f.replacing("job").await?;
    let mut tx = f.app.begin_tenant(f.tenant, Some(f.user)).await?;
    let run: IngestRun = sqlx::query_as(
        "SELECT id, ingest_job_id, ingest_started_at FROM kb_documents WHERE id = $1",
    )
    .bind(id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let end = async || -> TestResult<bool> {
        let mut tx = f.worker.begin_tenant(f.tenant, None).await?;
        let failed = IngestOutcome::new("failed", Some("Broke."));
        let stored = store_outcome(&mut tx, &run, &failed).await?;
        // Until the other one waits for this transaction.
        tokio::time::sleep(Duration::from_millis(300)).await;
        tx.commit().await?;
        Ok(stored)
    };
    let (a, b) = tokio::join!(end(), end());
    assert_eq!(u8::from(a?) + u8::from(b?), 1);
    assert_eq!(f.copies(id).await?.status, "ready");
    assert_eq!(f.waiting().await?, ["new_job"]);
    Ok(())
}
