//! Keeps one running turn in step with its `chat_runs` row: renews the lease and turns a Stop, from
//! whichever server process took it, into a cancellation the turn can wait on.

use std::time::Duration;

use agents_auth::sessions::Principal;
use agents_llm::client::{Cancel, CancelHandle};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval};

use super::run_store::{RunKey, RunStatus, renew, state_of};
use crate::AppState;

/// A Stop has to take effect within about a second.
const POLL_EVERY: Duration = Duration::from_millis(500);
/// A third of the lease, so two renewals may fail before the run counts as dead.
const RENEW_EVERY: Duration = Duration::from_secs(10);

pub(super) struct RunControl {
    /// The person's Stop.
    pub stop: Cancel,
    /// The model stream's own cancellation, which the answer check shares with the Stop.
    pub stream: Cancel,
    pub stream_handle: CancelHandle,
    keeper: JoinHandle<()>,
}

impl RunControl {
    /// `status` is what the claim returned: a run can start already stopped.
    pub(super) fn start(
        state: AppState,
        principal: Principal,
        key: RunKey,
        status: RunStatus,
    ) -> Self {
        let (stop_handle, stop) = Cancel::channel();
        let (stream_handle, stream) = Cancel::channel();
        if status != RunStatus::Running {
            stop_handle.cancel();
            stream_handle.cancel();
        }
        let stream_stop = stream_handle.clone();
        let keeper = tokio::spawn(async move {
            let mut ticks = interval(POLL_EVERY);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut renewed = Instant::now();
            loop {
                ticks.tick().await;
                // A run whose chat was deleted or has expired is over too. A database that does not
                // answer is not a Stop; the next tick asks again.
                if let Ok(run) = state_of(&state, &principal, key).await
                    && run.is_none_or(|run| run.status != RunStatus::Running)
                {
                    stop_handle.cancel();
                    stream_stop.cancel();
                }
                if renewed.elapsed() >= RENEW_EVERY && renew(&state, &principal, key).await.is_ok()
                {
                    renewed = Instant::now();
                }
            }
        });
        Self {
            stop,
            stream,
            stream_handle,
            keeper,
        }
    }
}

impl Drop for RunControl {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}
