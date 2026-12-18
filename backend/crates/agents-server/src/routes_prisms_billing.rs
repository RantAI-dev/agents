//! Vertical routes for Prisms, Agents/MCP Approvals, Billing/Midtrans, and GDPR Erasure (Slice P2-C).
//!
//! Tenant reads and writes run inside `&mut TenantTx` on `rantai_app`. Tables that the least-
//! privileged app role deliberately cannot touch (`prism_public_links`, `payment_orders`,
//! `payment_events`) are reached through the narrow `rantai_maintenance` pool instead.

pub(crate) mod agent_analytics;
pub(crate) mod agent_eval_grading;
pub(crate) mod agent_eval_judge;
pub mod agent_eval_runner;
pub(crate) mod agent_eval_trial;
pub(crate) mod agent_evals;
pub(crate) mod agent_evals_dto;
pub(crate) mod eval_finish;

pub use agent_eval_runner::{run_consumer, run_next_eval_job, run_next_eval_job_in_tenant};
pub(crate) mod agent_mcp_profiles;
mod agent_row;
mod agent_versions;
mod agents_mcp;
pub(crate) mod avatars;
mod billing;
pub(crate) mod default_agents;
pub mod dto;
mod erasure;
pub(crate) mod idempotency;
mod motion_admission;
pub(crate) mod motion_body;
mod motion_direct;
mod motion_export_access;
mod motion_export_dto;
mod motion_export_identity;
mod motion_export_list;
mod motion_exports;
pub(crate) mod motion_gate;
mod motion_proposal_dto;
mod motion_proposal_generate;
mod motion_proposal_input;
mod motion_proposal_store;
mod motion_proposals;
mod motion_storyboard;
mod motion_storyboard_dto;
mod motion_storyboard_generate;
pub(crate) mod motion_storyboard_turn;
mod motion_storyboard_validate;
pub(crate) mod motion_version_identity;
mod prism_chat;
pub mod prism_checks;
mod prism_comment_motion;
mod prism_comment_placement;
mod prism_comment_store;
mod prism_comment_support;
pub(crate) mod prism_comments;
mod prism_edit;
pub mod prism_grants;
mod prism_invite_comments;
pub(crate) mod prism_invite_motion;
mod prism_links;
pub(crate) mod prism_motion_media;
pub(crate) mod prism_motion_post;
pub(crate) mod prism_motion_proof;
pub(crate) mod prism_occurrence;
pub mod prism_repair;
mod prism_repair_finish;
mod prism_row;
pub(crate) mod prism_runtime;
pub(crate) mod prism_save;
mod prism_save_create;
mod prism_save_helpers;
mod prism_sync;
pub mod prism_validate;
mod prisms;
pub(crate) mod shared;

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(prisms::router())
        .merge(prism_comments::router())
        .merge(prism_comment_placement::router())
        .merge(prism_motion_media::router())
        .merge(motion_proposals::router())
        .merge(motion_exports::router())
        .merge(motion_export_list::router())
        .merge(motion_storyboard::router())
        .merge(agents_mcp::router())
        .merge(avatars::router())
        .merge(agent_versions::router())
        .merge(agent_evals::router())
        .merge(agent_analytics::router())
        .merge(agent_mcp_profiles::router())
        .merge(billing::router())
        .merge(erasure::router())
}
