//! Vertical routes for Projects, Chats, SSE Streaming, Memory, and Personalization (Slice P2-B).
//!
//! Every handler authenticates through the shared transport guard and runs all SQL inside a
//! short `TenantTx` pinned to both the tenant and the user (0006 user-level `FORCE ROW LEVEL
//! SECURITY`). No tenant query is made on the raw pool.

mod agent_test;
mod chat_context;
mod chat_grounding;
mod chat_replay;
mod chat_replies;
mod chats;
pub(crate) mod common;
pub(crate) mod file_extract;
pub mod files;
mod kb_tools;
mod memory;
mod projects;
mod stream_store;

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(projects::router())
        .merge(chats::router())
        .merge(agent_test::router())
        .merge(files::router())
        .merge(memory::router())
}
