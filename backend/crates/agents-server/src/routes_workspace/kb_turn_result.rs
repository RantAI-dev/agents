//! What one agentic turn produced, including the guard verdict persist must honour.

use super::answer_outcome::RunAnswer;
use super::chat_guard::PiiTally;
use super::common::ChatCitationDto;
use super::memory_stage::StagedMemory;

#[derive(Debug)]
pub(crate) struct AgenticTurnResult {
    pub reply: String,
    pub citations: Vec<ChatCitationDto>,
    pub tools_called: Vec<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub failed: bool,
    pub storyboard_completion: bool,
    /// The model stopped at its output limit: `reply` is a kept partial, not a finished answer
    /// and not a failure.
    pub truncated: bool,
    /// Artifact ordinals the loop closed synthetically between steps: drafts, never deliverables.
    pub prism_draft_ordinals: Vec<i32>,
    /// Guard verdict on this run's answer. `Delivered` until a finding says otherwise.
    pub answer: RunAnswer,
    /// L0 output findings by entity and action, for the turn's tracing event.
    pub pii_output: PiiTally,
    /// What the memory tools want kept. Stored only with a completed turn.
    pub memory: StagedMemory,
}
