//! Stateless async worker boundary: fair job dequeue, tenant erasure, and dead-lease sweeping.
//!
//! The `jobs` table is deliberately global (no RLS); a claimed job is re-authorized with a fresh
//! tenant transaction by the handler that executes it.

pub mod erasure;
pub mod queue;
pub mod sweeper;

use std::time::Duration;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("database error")]
    Db(#[from] agents_db::DbError),
    #[error("sql error")]
    Sqlx(#[from] sqlx::Error),
    #[error("lease duration must be positive")]
    InvalidLeaseDuration,
}

/// Runs the maintenance half of the worker: periodic dead-lease sweeping until Ctrl-C.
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
    let mut ticker = tokio::time::interval(Duration::from_secs(tick_secs));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = ticker.tick() => {
                match sweeper::reap_expired_leases(&pool).await {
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
    }
    Ok(())
}
