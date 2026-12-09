//! What one agentic turn produced, including the guard verdict persist must honour.

use super::answer_outcome::RunAnswer;
use super::common::ChatCitationDto;

#[derive(Debug)]
pub(crate) struct AgenticTurnResult {
    pub reply: String,
    pub citations: Vec<ChatCitationDto>,
    pub tools_called: Vec<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub failed: bool,
    /// Guard verdict on this run's answer. `Delivered` until the L2 guard (P1) says otherwise.
    pub answer: RunAnswer,
}
