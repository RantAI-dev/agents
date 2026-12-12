//! What the agentic tool loop writes to: every event becomes a frame of one run's [`RunOutput`].
//! Callers without a log (eval trials) read tool results back out of `frames`.

use std::sync::Arc;

use agents_kernel::RunId;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};

use super::run_log::{LiveSender, RunOutput};

pub(crate) struct SseEmitter {
    pub frames: Vec<StreamEventEnvelope>,
    output: Arc<RunOutput>,
    /// A logged run keeps its frames in the log already.
    keep: bool,
}

impl SseEmitter {
    pub(crate) fn new(run_id: RunId, tx: LiveSender) -> Self {
        Self {
            frames: Vec::new(),
            output: Arc::new(RunOutput::unlogged(run_id, tx)),
            keep: true,
        }
    }

    pub(crate) fn over(output: Arc<RunOutput>) -> Self {
        Self {
            frames: Vec::new(),
            output,
            keep: false,
        }
    }

    pub(crate) async fn emit(&mut self, kind: StreamEventKind) {
        if let Some(envelope) = self.output.send(kind)
            && self.keep
        {
            self.frames.push(envelope);
        }
    }
}
