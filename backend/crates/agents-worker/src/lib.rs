//! Stateless async worker boundary: fair job dequeue, tenant erasure, dead-lease sweeping, and the
//! deletion of files that are gone.
//!
//! The `jobs` table is deliberately global (no RLS); a claimed job is re-authorized with a fresh
//! tenant transaction by the handler that executes it.

pub mod erasure;
pub mod files;
pub mod queue;
pub mod sweeper;

use std::time::Duration;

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

/// Runs the maintenance half of the worker until Ctrl-C: the dead-lease sweep and the file sweep.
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

    // Separate loops: a store that times out must not hold up the lease sweep. Both are safe to
    // drop half-way, because a transaction rolls back and a claimed deletion returns by its lease.
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = sweep_leases(&pool, Duration::from_secs(tick_secs)) => {}
        () = sweep_files(&pool) => {}
    }
    Ok(())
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
            Ok(report) if report == files::ObjectReport::default() => {}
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
