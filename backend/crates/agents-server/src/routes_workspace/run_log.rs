//! The frames of a run while it runs and for a short while after, for a client that reconnects.
//!
//! With Redis the log is a stream every server process can read. Without it the log lives in this
//! process and is dropped [`KEEP_FOR`] after the run ends. Either way a reader asks one question,
//! "what comes after this frame?", for stored and for live frames alike, so there is no switch
//! between the two at which a frame could be lost or sent twice.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agents_kernel::RunId;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::common::{envelope_for, frame};
use super::run_store::RunKey;
use super::stream_store::{StoreError, StreamPublisher, StreamReader};
use crate::AppState;

/// How long a finished run can still be replayed.
pub(crate) const KEEP_FOR: Duration = Duration::from_secs(180);
/// How long the end of a run waits for the shared log to take its last frames.
const FLUSH_WITHIN: Duration = Duration::from_secs(5);

pub(crate) type LiveSender = mpsc::UnboundedSender<Result<String, Infallible>>;
pub(crate) type LiveReceiver = mpsc::UnboundedReceiver<Result<String, Infallible>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The logs of the runs this process holds itself, when there is no Redis.
#[derive(Default)]
pub struct RunLogs {
    runs: Mutex<HashMap<RunKey, Arc<LocalLog>>>,
}

struct LocalLog {
    frames: Mutex<Vec<StreamEventEnvelope>>,
    appended: watch::Sender<usize>,
}

impl RunLogs {
    fn open(&self, key: RunKey) -> Arc<LocalLog> {
        let log = Arc::new(LocalLog {
            frames: Mutex::new(Vec::new()),
            appended: watch::Sender::new(0),
        });
        lock(&self.runs).insert(key, Arc::clone(&log));
        log
    }

    fn get(&self, key: RunKey) -> Option<Arc<LocalLog>> {
        lock(&self.runs).get(&key).cloned()
    }

    /// How many runs are held in memory.
    #[must_use]
    pub fn held(&self) -> usize {
        lock(&self.runs).len()
    }
}

enum Sink {
    /// Nobody can reconnect to this stream (an agent preview, an eval).
    None,
    Local {
        logs: Arc<RunLogs>,
        log: Arc<LocalLog>,
        key: RunKey,
    },
    Shared(Mutex<Option<(mpsc::UnboundedSender<StreamEventEnvelope>, JoinHandle<()>)>>),
}

struct Progress {
    next_seq: u64,
    ended: bool,
}

/// Everything one run sends: numbers each frame once, keeps it for a reconnect, then sends it to the
/// client that is there now. A client that left changes nothing about the run.
pub(crate) struct RunOutput {
    run_id: RunId,
    /// Unbounded: a client that stopped reading must not hold back the run or a Stop. It holds at
    /// most one answer.
    live: LiveSender,
    sink: Sink,
    progress: Mutex<Progress>,
}

impl RunOutput {
    fn new(run_id: RunId, live: LiveSender, sink: Sink) -> Self {
        Self {
            run_id,
            live,
            sink,
            progress: Mutex::new(Progress {
                next_seq: 0,
                ended: false,
            }),
        }
    }

    pub(crate) fn unlogged(run_id: RunId, live: LiveSender) -> Self {
        Self::new(run_id, live, Sink::None)
    }

    pub(crate) fn logged(state: &AppState, key: RunKey, live: LiveSender) -> Self {
        let sink = match state.redis_url.clone() {
            Some(url) => {
                let (tx, rx) = mpsc::unbounded_channel();
                let publisher = tokio::spawn(StreamPublisher::new(url, key).run(rx));
                Sink::Shared(Mutex::new(Some((tx, publisher))))
            }
            None => Sink::Local {
                log: state.run_logs.open(key),
                logs: Arc::clone(&state.run_logs),
                key,
            },
        };
        Self::new(key.run_id, live, sink)
    }

    /// Sends one frame. Nothing follows a terminal frame, so a run ends once for every reader.
    pub(crate) fn send(&self, kind: StreamEventKind) -> Option<StreamEventEnvelope> {
        let mut progress = lock(&self.progress);
        if progress.ended {
            return None;
        }
        progress.ended = kind.is_terminal();
        let envelope = envelope_for(self.run_id, progress.next_seq, kind);
        progress.next_seq = progress.next_seq.saturating_add(1);
        match &self.sink {
            Sink::None => {}
            Sink::Local { log, .. } => {
                let mut frames = lock(&log.frames);
                frames.push(envelope.clone());
                log.appended.send_replace(frames.len());
            }
            Sink::Shared(publisher) => {
                if let Some((tx, _)) = lock(publisher).as_ref() {
                    let _ = tx.send(envelope.clone());
                }
            }
        }
        let _ = self.live.send(Ok(frame(&envelope)));
        Some(envelope)
    }

    /// Whether nothing has been sent yet.
    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.progress).next_seq == 0
    }

    /// Whether the terminal frame has been sent.
    pub(crate) fn ended(&self) -> bool {
        lock(&self.progress).ended
    }

    /// Hands the last frames to the log, and lets go of them after [`KEEP_FOR`].
    pub(crate) async fn close(&self) {
        self.close_keeping(KEEP_FOR).await;
    }

    async fn close_keeping(&self, keep: Duration) {
        match &self.sink {
            Sink::None => {}
            Sink::Local { logs, log, key } => {
                let (logs, log, key) = (Arc::downgrade(logs), Arc::downgrade(log), *key);
                tokio::spawn(async move {
                    tokio::time::sleep(keep).await;
                    if let (Some(logs), Some(log)) = (logs.upgrade(), log.upgrade()) {
                        let mut runs = lock(&logs.runs);
                        if runs.get(&key).is_some_and(|held| Arc::ptr_eq(held, &log)) {
                            runs.remove(&key);
                        }
                    }
                });
            }
            Sink::Shared(publisher) => {
                let Some((tx, mut task)) = lock(publisher).take() else {
                    return;
                };
                drop(tx);
                if timeout(FLUSH_WITHIN, &mut task).await.is_err() {
                    tracing::warn!("the shared log did not take the last frames of a chat run");
                    task.abort();
                }
            }
        }
    }
}

/// What a log says once it has nothing newer to give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogTail {
    /// Never written, or dropped since.
    Missing,
    /// The last frame is not a terminal one.
    Open,
    Ended,
}

/// Reads one run's log from a cursor on.
pub(crate) enum RunLogReader {
    Local(Arc<RunLogs>, RunKey),
    Shared(Box<StreamReader>),
}

impl RunLogReader {
    pub(crate) async fn open(state: &AppState, key: RunKey) -> Result<Self, StoreError> {
        Ok(match state.redis_url.as_deref() {
            Some(url) => Self::Shared(Box::new(StreamReader::open(url, key).await?)),
            None => Self::Local(Arc::clone(&state.run_logs), key),
        })
    }

    /// The frames after `seq`, waiting up to `wait` for the first of them.
    pub(crate) async fn after(
        &mut self,
        seq: u64,
        wait: Duration,
    ) -> Result<Vec<StreamEventEnvelope>, StoreError> {
        match self {
            Self::Shared(reader) => reader.after(seq, wait).await,
            Self::Local(logs, key) => {
                let Some(log) = logs.get(*key) else {
                    // Nothing to wait on, but the caller must not spin either.
                    tokio::time::sleep(wait).await;
                    return Ok(Vec::new());
                };
                let from = usize::try_from(seq).map_or(usize::MAX, |seq| seq.saturating_add(1));
                let mut appended = log.appended.subscribe();
                let _ = timeout(wait, appended.wait_for(|len| *len > from)).await;
                let frames = lock(&log.frames);
                Ok(frames.get(from..).unwrap_or_default().to_vec())
            }
        }
    }

    /// Whether this process can tell that `seq` was never sent. Frame 0 is where every replay
    /// starts, also before the run has sent anything.
    pub(crate) fn never_issued(&self, seq: u64) -> bool {
        match self {
            Self::Shared(_) => false,
            Self::Local(logs, key) => logs.get(*key).is_some_and(|log| {
                let sent = u64::try_from(lock(&log.frames).len()).unwrap_or(u64::MAX);
                seq != 0 && seq >= sent
            }),
        }
    }

    pub(crate) async fn tail(&mut self) -> Result<LogTail, StoreError> {
        match self {
            Self::Shared(reader) => reader.tail().await,
            Self::Local(logs, key) => {
                Ok(logs
                    .get(*key)
                    .map_or(LogTail::Missing, |log| match lock(&log.frames).last() {
                        Some(last) if last.kind.is_terminal() => LogTail::Ended,
                        _ => LogTail::Open,
                    }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn run() -> (AppState, RunKey, RunOutput, LiveReceiver) {
        let state = AppState::default();
        let key = RunKey {
            session_id: Uuid::now_v7(),
            run_id: RunId::new(),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let output = RunOutput::logged(&state, key, tx);
        (state, key, output, rx)
    }

    fn delta(text: &str) -> StreamEventKind {
        StreamEventKind::MessageDelta {
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_finished_run_is_dropped_from_memory_after_a_while() -> Result<(), StoreError> {
        let (state, key, output, _live) = run();
        output.send(delta("hello"));
        output.send(StreamEventKind::completed_without_messages());
        output.close_keeping(Duration::from_millis(200)).await;

        let mut reader = RunLogReader::open(&state, key).await?;
        assert_eq!(reader.after(0, Duration::ZERO).await?.len(), 1);
        assert_eq!(reader.tail().await?, LogTail::Ended);

        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(state.run_logs.held(), 0);
        assert_eq!(reader.tail().await?, LogTail::Missing);
        Ok(())
    }

    #[tokio::test]
    async fn a_run_has_one_terminal_frame_and_nothing_after_it() -> Result<(), StoreError> {
        let (state, key, output, _live) = run();
        output.send(StreamEventKind::RunStarted { prompt_revs: None });
        assert!(!output.ended());
        output.send(StreamEventKind::completed_without_messages());
        assert!(output.ended());
        assert!(
            output
                .send(StreamEventKind::RunFailed {
                    reason: "late".to_owned()
                })
                .is_none()
        );
        let mut reader = RunLogReader::open(&state, key).await?;
        assert_eq!(reader.after(0, Duration::ZERO).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_reader_waits_for_the_next_frame() -> Result<(), StoreError> {
        let (state, key, output, _live) = run();
        output.send(StreamEventKind::RunStarted { prompt_revs: None });
        let mut reader = RunLogReader::open(&state, key).await?;
        let (frames, ()) = tokio::join!(reader.after(0, Duration::from_secs(5)), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            output.send(delta("later"));
        });
        assert_eq!(frames?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_cursor_past_the_last_frame_was_never_issued() -> Result<(), StoreError> {
        let (state, key, output, _live) = run();
        let reader = RunLogReader::open(&state, key).await?;
        assert!(!reader.never_issued(0), "a replay may start before the run");
        output.send(delta("a"));
        output.send(delta("b"));
        assert!(!reader.never_issued(1));
        assert!(reader.never_issued(2));
        Ok(())
    }
}
