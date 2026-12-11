//! The SSE emitter for the agentic tool loop: durable `{run_id}:{seq}` cursors with every
//! frame forwarded immediately (and retained in `frames` for hybrid-search-free callers such
//! as eval trials, which read tool results back out of them).

use std::convert::Infallible;

use agents_kernel::RunId;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use tokio::sync::mpsc;

use super::common::{envelope_for, frame};

/// Assigns durable `{run_id}:{seq}` cursors while forwarding every SSE frame immediately.
pub(crate) struct SseEmitter {
    seq: u64,
    pub frames: Vec<StreamEventEnvelope>,
    tx: mpsc::Sender<Result<String, Infallible>>,
    run_id: RunId,
    open: bool,
}

impl SseEmitter {
    pub(crate) fn new(run_id: RunId, tx: mpsc::Sender<Result<String, Infallible>>) -> Self {
        Self {
            seq: 0,
            frames: Vec::new(),
            tx,
            run_id,
            open: true,
        }
    }

    pub(crate) async fn emit(&mut self, kind: StreamEventKind) {
        let envelope = envelope_for(self.run_id, self.seq, kind);
        self.seq = self.seq.saturating_add(1);
        let text = frame(&envelope);
        if self.open && self.tx.send(Ok(text)).await.is_err() {
            // A disconnected client must not abort persistence or replay publication.
            self.open = false;
        }
        self.frames.push(envelope);
    }
}
