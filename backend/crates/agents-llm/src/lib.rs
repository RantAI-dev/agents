//! LLM provider transport, bounded SSE framing, and usage accounting.
//!
//! All outbound provider HTTP calls route through `agents-egress` with 4-part deadlines.

pub mod anthropic;
pub mod bounded_body;
mod cancel;
pub mod circuit_breaker;
pub mod client;
pub mod deadlines;
pub mod decision_model;
pub mod json_call;
pub mod json_repair;
pub mod provider;
pub mod sse;
mod wire;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    Provider,
    Estimated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub source: UsageSource,
}
