//! Vertical routes for Projects, Chats, SSE Streaming, Memory, and Personalization (Slice P2-B).
//!
//! Every handler authenticates through the shared transport guard and runs all SQL inside a
//! short `TenantTx` pinned to both the tenant and the user (0006 user-level `FORCE ROW LEVEL
//! SECURITY`). No tenant query is made on the raw pool.

mod agent_test;
pub(crate) mod answer_outcome;
mod answer_scores;
mod audio;
mod chat_cancel;
pub(crate) mod chat_context;
pub(crate) mod chat_grounding;
pub(crate) mod chat_guard;
mod chat_replay;
pub(crate) mod chat_replies;
mod chats;
pub(crate) mod citation_access;
pub(crate) mod common;
mod decision;
pub mod decision_engine;
mod decision_pool;
pub mod file_extract;
pub mod files;
pub(crate) mod grant_principals;
pub(crate) mod kb_citations;
pub(crate) mod kb_tool_output;
mod kb_tool_schemas;
pub(crate) mod kb_tools;
pub(crate) mod kb_turn_result;
pub(crate) mod mcp_dispatch;
pub(crate) mod mcp_execute;
mod memory;
pub(crate) mod memory_engine;
mod memory_stage;
pub(crate) mod memory_tools;
mod off_agents;
pub(crate) mod output_guard;
pub(crate) mod prism_history;
pub(crate) mod prism_turn;
pub(crate) mod project_access;
pub mod project_dto;
mod project_grants;
pub(crate) mod project_grounding;
mod project_knowledge;
mod projects;
pub(crate) mod retention;
pub(crate) mod routing_eval;
pub(crate) mod routing_examples;
pub(crate) mod routing_examples_dto;
pub(crate) mod routing_preview_dto;
pub(crate) mod routing_preview_read;
pub(crate) mod routing_preview_runner;
pub(crate) mod routing_previews;
pub mod routing_test_runner;
mod routing_tests;
pub(crate) mod routing_tests_dto;
mod routing_tests_read;
pub(crate) mod run_control;
pub mod run_log;
pub(crate) mod run_store;
pub mod safety_guard;
pub(crate) mod sse_emitter;
mod storyboard_completion;
mod stream_store;
pub(crate) mod tool_call_masking;
mod tool_calls;
mod tool_detached;
mod tool_search;
pub(crate) mod usage;

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(projects::router())
        .merge(chats::router())
        .merge(agent_test::router())
        .merge(files::router())
        .merge(off_agents::router())
        .merge(answer_scores::router())
        .merge(memory::router())
        .merge(retention::router())
        .merge(routing_tests::router())
        .merge(routing_examples::router())
        .merge(routing_previews::router())
}
