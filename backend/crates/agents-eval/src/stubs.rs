//! Deterministic, $0-cost fixtures: scripted model, controllable tools and a
//! billing recorder. Shared by the PR replay suite and its unit tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agents_kernel::{RunId, TenantId};
use agents_runtime::harness::{
    BoxedFuture, ModelAction, ModelError, ModelPort, ModelRequest, Tool, ToolError, ToolKind,
};
use agents_runtime::{BillingError, BillingPort};
use tokio::sync::{Barrier, watch};

#[derive(Default)]
struct ModelState {
    responses: Vec<ModelAction>,
    calls: AtomicUsize,
    synthesis_text: Option<String>,
}

#[derive(Clone, Default)]
pub struct ScriptedModel {
    state: Arc<ModelState>,
}

impl ScriptedModel {
    #[must_use]
    pub fn new(responses: Vec<ModelAction>) -> Self {
        Self {
            state: Arc::new(ModelState {
                responses,
                ..ModelState::default()
            }),
        }
    }

    #[must_use]
    pub fn with_synthesis(self, text: &str) -> Self {
        let responses = self.state.responses.clone();
        Self {
            state: Arc::new(ModelState {
                responses,
                calls: AtomicUsize::new(0),
                synthesis_text: Some(text.to_owned()),
            }),
        }
    }

    #[must_use]
    pub fn call_count(&self) -> usize {
        self.state.calls.load(Ordering::SeqCst)
    }
}

impl ModelPort for ScriptedModel {
    fn generate(
        &self,
        request: ModelRequest,
        _cancel: watch::Receiver<bool>,
    ) -> BoxedFuture<'_, Result<ModelAction, ModelError>> {
        Box::pin(async move {
            if request.tool_choice_none
                && let Some(text) = self.state.synthesis_text.as_ref()
            {
                return Ok(ModelAction::Final(text.clone()));
            }
            let index = self.state.calls.fetch_add(1, Ordering::SeqCst);
            match self.state.responses.get(index) {
                Some(action) => Ok(action.clone()),
                None => Ok(ModelAction::Final("done".to_owned())),
            }
        })
    }
}

#[derive(Clone)]
pub enum StubBehavior {
    Echo,
    Fail(&'static str),
    Slow(Duration),
    Barrier(Arc<Barrier>),
    Count(Arc<AtomicUsize>),
}

#[derive(Clone)]
pub struct StubTool {
    name: String,
    kind: ToolKind,
    behavior: StubBehavior,
}

impl StubTool {
    #[must_use]
    pub fn new(name: &str, kind: ToolKind, behavior: StubBehavior) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            behavior,
        }
    }
}

impl Tool for StubTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ToolKind {
        self.kind
    }

    fn execute(
        &self,
        arguments: serde_json::Value,
        mut cancel: watch::Receiver<bool>,
    ) -> BoxedFuture<'_, Result<Vec<u8>, ToolError>> {
        Box::pin(async move {
            match &self.behavior {
                StubBehavior::Echo => Ok(arguments.to_string().into_bytes()),
                StubBehavior::Fail(message) => Err(ToolError((*message).to_owned())),
                StubBehavior::Slow(delay) => {
                    tokio::select! {
                        _ = cancel.changed() => Err(ToolError("tool cancelled".to_owned())),
                        _ = tokio::time::sleep(*delay) => Ok(b"slow done".to_vec()),
                    }
                }
                StubBehavior::Barrier(barrier) => {
                    tokio::select! {
                        _ = cancel.changed() => Err(ToolError("tool cancelled".to_owned())),
                        _ = barrier.wait() => Ok(b"barrier passed".to_vec()),
                    }
                }
                StubBehavior::Count(counter) => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(b"counted".to_vec())
                }
            }
        })
    }
}

#[derive(Default)]
struct BillingState {
    reservations: AtomicUsize,
    fail_with: Option<BillingError>,
}

#[derive(Clone, Default)]
pub struct RecordingBilling {
    state: Arc<BillingState>,
}

impl RecordingBilling {
    #[must_use]
    pub fn allowing() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn failing(error: BillingError) -> Self {
        Self {
            state: Arc::new(BillingState {
                fail_with: Some(error),
                ..BillingState::default()
            }),
        }
    }

    #[must_use]
    pub fn reservations(&self) -> usize {
        self.state.reservations.load(Ordering::SeqCst)
    }
}

impl BillingPort for RecordingBilling {
    fn reserve_attempt(&self, _tenant_id: TenantId, _run_id: RunId) -> Result<(), BillingError> {
        self.state.reservations.fetch_add(1, Ordering::SeqCst);
        match self.state.fail_with.as_ref() {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
}

pub fn tool_call(
    name: &str,
    arguments: serde_json::Value,
) -> agents_runtime::harness::ModelToolCall {
    agents_runtime::harness::ModelToolCall {
        name: name.to_owned(),
        arguments,
    }
}
