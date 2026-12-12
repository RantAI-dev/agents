//! The one finish protocol both job-run consumers share (`routing-tests.md` F6): in a single
//! tenant transaction, lock the claimed job and check its lease fence, update the run while it
//! is still active, complete the job, and commit — or write nothing at all. A holder that paused
//! past its lease, lost its attempt to a newer claim, or races a cancellation matches no active
//! run and abandons the transaction uncommitted.

use std::future::Future;
use std::pin::Pin;

use agents_auth::sessions::ActorRef;
use agents_worker::queue::{QueuedJob, complete_locked_job, lock_job_for_finish};

use super::shared::tenant_tx_for_actor;
use crate::AppState;

/// Runs `finish` (a run update on the transaction's connection, returning affected rows) under
/// the job's lease fence and commits run and job together. Returns false — writing nothing —
/// when the fence fails for any reason: expired lease, changed `attempts`, a job no longer
/// running, or no active run matched.
pub(crate) async fn finish_job_run<F>(
    state: &AppState,
    actor: &ActorRef,
    job: &QueuedJob,
    finish: F,
) -> bool
where
    F: for<'c> FnOnce(
        &'c mut sqlx::PgConnection,
    ) -> Pin<Box<dyn Future<Output = Result<u64, sqlx::Error>> + Send + 'c>>,
{
    let Ok(mut tx) = tenant_tx_for_actor(state, actor).await else {
        return false;
    };
    if !lock_job_for_finish(&mut tx, job).await.unwrap_or(false) {
        return false;
    }
    let mut update = finish(tx.conn());
    let rows = match update.as_mut().await {
        Ok(rows) => rows,
        Err(_) => return false,
    };
    drop(update);
    if rows == 0 {
        return false;
    }
    if !complete_locked_job(&mut tx, job).await.unwrap_or(false) {
        return false;
    }
    tx.commit().await.is_ok()
}
