//! Stateless async worker boundary: fair job dequeue, tenant erasure, dead-lease sweeping, the
//! deletion of files that are gone, what is still open with `rantai-kb`, and Motion artifact,
//! placement and proposal recovery.
//!
//! The `jobs` table is deliberately global (no RLS); a claimed job is re-authorized with a fresh
//! tenant transaction by the handler that executes it.

pub mod assets;
pub mod erasure;
pub mod files;
pub mod image_generation;
pub mod kb_deletions;
pub mod kb_ingest;
pub mod motion;
pub mod queue;
pub mod sweeper;
pub mod usage;

use std::sync::Arc;
use std::time::Duration;

use agents_kb::RantaiKbService;
use agents_storage::ObjectStore;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("database error")]
    Db(#[from] agents_db::DbError),
    #[error("sql error")]
    Sqlx(#[from] sqlx::Error),
    #[error("lease duration must be positive")]
    InvalidLeaseDuration,
    #[error("retry backoff must be positive")]
    InvalidBackoffDuration,
    #[error("object storage is not configured: {0}")]
    StoreNotConfigured(String),
    #[error("object storage could not be read: {0}")]
    StoreUnreadable(&'static str),
    #[error("no API server has registered its object storage yet")]
    StoreNotRegistered,
    #[error("this object storage is not the one the API server uses")]
    WrongStore,
}

/// File rows expire by the hour and their deletion is durable, so this can be much slower than the
/// lease sweep.
const FILE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Somebody may be waiting to see a document become ready.
const KNOWLEDGE_SWEEP_INTERVAL: Duration = Duration::from_secs(15);

/// Motion posters and comment placements recover quickly after a crash or failed render.
const MOTION_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
/// Claimable Motion exports are polled promptly; one long render holds only this loop.
const MOTION_EXPORT_INTERVAL: Duration = Duration::from_secs(2);
/// Uploaded images wait for one normalization pass before they become placeable.
const ASSET_NORMALIZE_INTERVAL: Duration = Duration::from_secs(2);

/// Runs the maintenance half of the worker until Ctrl-C: the dead-lease sweep, the file sweep,
/// the knowledge sweep and the Motion recovery sweep.
///
/// Job handlers are attached by the composition root and call `queue::dequeue_next_fair`
/// themselves; the worker loop deliberately never executes a claimed job's side effects.
///
/// # Errors
/// Returns `WorkerError::Db` if the worker cannot connect to PostgreSQL.
pub async fn run() -> Result<(), WorkerError> {
    let Some(database_url) = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
    else {
        tracing::warn!("DATABASE_URL is unset; agents-worker has no queue to poll");
        return Ok(());
    };

    let pool = agents_db::DbPool::connect(&database_url, 4).await?;
    let tick_secs = std::env::var("WORKER_TICK_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(5);

    // Separate loops: a store that times out must not hold up the lease sweep. All are safe to drop
    // half-way, because a transaction rolls back and claimed work returns by its lease.
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = sweep_leases(&pool, Duration::from_secs(tick_secs)) => {}
        () = sweep_files(&pool) => {}
        () = sweep_knowledge(&pool) => {}
        () = sweep_motion(&pool) => {}
        () = motion_exports(&pool) => {}
        () = normalize_assets(&pool) => {}
        () = image_generations(&pool) => {}
    }
    Ok(())
}

/// Claims and executes due image normalization jobs until shutdown.
async fn normalize_assets(pool: &agents_db::DbPool) {
    let store = ObjectStore::from_env_explicit().map_err(WorkerError::StoreNotConfigured);
    let mut ticker = ticker(ASSET_NORMALIZE_INTERVAL);
    loop {
        ticker.tick().await;
        let store = match &store {
            Ok(store) => store,
            Err(error) => {
                tracing::error!(error = %error, "asset normalization waits for object storage");
                continue;
            }
        };
        loop {
            match assets::run_next_asset_normalization_job(pool, store, None).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => {
                    tracing::error!(error = %error, "asset normalization job failed");
                    break;
                }
            }
        }
    }
}

fn ticker(period: Duration) -> tokio::time::Interval {
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker
}

async fn sweep_leases(pool: &agents_db::DbPool, period: Duration) {
    let mut ticker = ticker(period);
    loop {
        ticker.tick().await;
        match sweeper::reap_expired_leases(pool).await {
            Ok(report) => {
                if report.jobs_failed > 0 || report.chat_runs_failed > 0 {
                    tracing::warn!(
                        jobs = report.jobs_failed,
                        chat_runs = report.chat_runs_failed,
                        "reaped expired leases"
                    );
                }
            }
            Err(error) => tracing::error!(error = %error, "lease sweep failed"),
        }
    }
}

/// A missing or wrong store is an error on every sweep rather than an exit: the process also reaps
/// leases, and the keys wait in `object_deletions` until the configuration is right.
async fn sweep_files(pool: &agents_db::DbPool) {
    let store = ObjectStore::from_env_explicit().map_err(WorkerError::StoreNotConfigured);
    let mut ticker = ticker(FILE_SWEEP_INTERVAL);
    loop {
        ticker.tick().await;
        match files::purge_rows(pool).await {
            Ok(0) => {}
            Ok(rows) => tracing::info!(rows, "deleted file rows"),
            Err(error) => tracing::error!(error = %error, "file row sweep failed"),
        }
        let deleted = match &store {
            Ok(store) => files::delete_objects(pool, store).await,
            Err(error) => {
                tracing::error!(error = %error, "stored files are not being deleted");
                continue;
            }
        };
        match deleted {
            Ok(report) if report.deleted + report.kept + report.failed == 0 => {}
            Ok(report) => tracing::info!(
                deleted = report.deleted,
                kept = report.kept,
                failed = report.failed,
                "swept stored files"
            ),
            Err(error) => tracing::error!(error = %error, "stored files are not being deleted"),
        }
    }
}

/// Motion artifacts, placements and edit proposals are claimed per row, so a missing store only
/// pauses artifact recovery and leaves the API fast path, proposal recovery and other sweeps
/// running.
async fn sweep_motion(pool: &agents_db::DbPool) {
    let store = ObjectStore::from_env_explicit().map_err(WorkerError::StoreNotConfigured);
    let llm = motion::LlmEnv::from_env().config();
    let mut ticker = ticker(MOTION_SWEEP_INTERVAL);
    loop {
        ticker.tick().await;
        // Placement mapping does not depend on object storage and must recover even when storage
        // is missing.
        match motion::sweep_motion_mapping(pool, motion::DEFAULT_BATCH_LIMIT).await {
            Ok(report) if report.mapped == 0 => {}
            Ok(report) => tracing::info!(mapped = report.mapped, "swept motion mapping work"),
            Err(error) => tracing::error!(error = %error, "motion mapping sweep failed"),
        }
        match &store {
            Ok(store) => {
                match motion::sweep_motion(pool, store, motion::DEFAULT_BATCH_LIMIT).await {
                    Ok(report)
                        if report.rendered
                            + report.skipped
                            + report.failed
                            + report.mapped
                            + report.proposal_rendered
                            + report.proposal_failed
                            + report.proposal_ready
                            == 0 => {}
                    Ok(report) => tracing::info!(
                        rendered = report.rendered,
                        skipped = report.skipped,
                        failed = report.failed,
                        mapped = report.mapped,
                        proposal_rendered = report.proposal_rendered,
                        proposal_failed = report.proposal_failed,
                        proposal_ready = report.proposal_ready,
                        "swept motion recovery work"
                    ),
                    Err(error) => {
                        tracing::error!(error = %error, "motion recovery sweep failed");
                    }
                }
                match motion::sweep_motion_storyboards_with_store(
                    pool,
                    store,
                    &llm,
                    motion::DEFAULT_BATCH_LIMIT,
                )
                .await
                {
                    Ok(report) if report.recovered + report.failed + report.skipped == 0 => {}
                    Ok(report) => tracing::info!(
                        recovered = report.recovered,
                        failed = report.failed,
                        skipped = report.skipped,
                        "swept motion storyboard recovery work"
                    ),
                    Err(error) => {
                        tracing::error!(error = %error, "motion storyboard sweep failed");
                    }
                }
            }
            Err(error) => {
                tracing::error!(
                    error = %error,
                    "motion artifacts and storyboard drafts wait for object storage"
                );
            }
        }
        match motion::sweep_motion_proposals(pool, &llm, motion::DEFAULT_BATCH_LIMIT).await {
            Ok(report)
                if report.recovered + report.failed + report.skipped + report.expired == 0 => {}
            Ok(report) => tracing::info!(
                recovered = report.recovered,
                failed = report.failed,
                skipped = report.skipped,
                expired = report.expired,
                "swept motion proposal recovery work"
            ),
            Err(error) => tracing::error!(error = %error, "motion proposal sweep failed"),
        }
    }
}

/// Claims and renders due Motion export jobs, including recovery after a stale lease.
async fn motion_exports(pool: &agents_db::DbPool) {
    let store = ObjectStore::from_env_explicit().map_err(WorkerError::StoreNotConfigured);
    let mut ticker = ticker(MOTION_EXPORT_INTERVAL);
    loop {
        ticker.tick().await;
        let store = match &store {
            Ok(store) => store,
            Err(error) => {
                tracing::error!(error = %error, "motion exports cannot run without storage");
                continue;
            }
        };
        match motion::sweep_motion_exports(pool, store, 1).await {
            Ok(report) if report.total() == 0 => {}
            Ok(report) => tracing::info!(
                succeeded = report.succeeded,
                failed = report.failed,
                retried = report.retried,
                cancelled = report.cancelled,
                superseded = report.superseded,
                "processed motion export work"
            ),
            Err(error) => tracing::error!(error = %error, "motion export sweep failed"),
        }
    }
}

/// The service is looked up again for every sweep, so one that moved or was away at startup is found
/// without a restart. While there is none, deletions wait and are never counted as done.
async fn sweep_knowledge(pool: &agents_db::DbPool) {
    let mut ticker = ticker(KNOWLEDGE_SWEEP_INTERVAL);
    loop {
        ticker.tick().await;
        let service = match RantaiKbService::from_env().await {
            Ok(service) => service,
            Err(error) => {
                tracing::error!(error = error.code(), "rantai-kb cannot be used");
                None
            }
        };
        if let Err(error) = delete_knowledge(pool, service.as_ref()).await {
            tracing::error!(error = %error, "remote knowledge is not being deleted");
        }
        if let Err(error) = follow_indexing(pool, service.as_ref()).await {
            tracing::error!(error = %error, "indexing status is not being followed");
        }
    }
}

async fn delete_knowledge(
    pool: &agents_db::DbPool,
    service: Option<&RantaiKbService>,
) -> Result<(), WorkerError> {
    let tenants = kb_deletions::due_tenants(pool).await?;
    let Some(service) = service else {
        if !tenants.is_empty() {
            tracing::error!(
                tenants = tenants.len(),
                "remote knowledge waits to be deleted and rantai-kb is not configured"
            );
        }
        return Ok(());
    };
    for tenant in tenants {
        match kb_deletions::drain_tenant(pool, service, tenant, kb_deletions::Pick::Due).await {
            Ok(report) => {
                if report.deleted > 0 {
                    tracing::info!(tenant_id = %tenant, deleted = report.deleted, "deleted remote knowledge");
                }
                if report.unreachable {
                    break;
                }
            }
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "remote knowledge sweep failed for a tenant");
            }
        }
    }
    Ok(())
}

async fn follow_indexing(
    pool: &agents_db::DbPool,
    mut service: Option<&RantaiKbService>,
) -> Result<(), WorkerError> {
    for tenant in kb_ingest::due_tenants(pool).await? {
        match kb_ingest::follow_tenant(pool, service, tenant).await {
            // Documents past their age are still settled without it.
            Ok(report) if report.unreachable => service = None,
            Ok(_) => {}
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "indexing sweep failed for a tenant");
            }
        }
    }
    Ok(())
}

/// Claims and advances due image-generation jobs with the configured provider adapters.
async fn image_generations(pool: &agents_db::DbPool) {
    let store = ObjectStore::from_env_explicit().map_err(WorkerError::StoreNotConfigured);
    let provider: Arc<dyn agents_runtime::image_generation::ImageProviderPort> = Arc::new(
        agents_runtime::image_generation::HttpImageProvider::from_env(Arc::new(
            agents_runtime::image_generation::ReqwestImageTransport::default(),
        )),
    );
    let mut ticker = ticker(Duration::from_secs(2));
    loop {
        ticker.tick().await;
        let store = match &store {
            Ok(store) => store,
            Err(error) => {
                tracing::error!(error = %error, "image generation waits for object storage");
                continue;
            }
        };
        match image_generation::sweep_image_generations(pool, store, Arc::clone(&provider), 4).await
        {
            Ok(0) => {}
            Ok(processed) => tracing::info!(processed, "processed image generation work"),
            Err(error) => tracing::error!(error = %error, "image generation sweep failed"),
        }
    }
}
