//! Acceptance suites for `agents-server`, all linked into one test binary.
//!
//! Each module below is one suite that used to be its own `tests/it_*.rs` binary. Keeping them in a
//! single binary means the server is linked once instead of ~35 times, which is the dominant cost of
//! `scripts/check.sh --part rust`; nextest still runs every test in its own process. Generic HTTP and
//! database scaffolding lives in [`common`]; suite-specific fixtures stay next to the tests that use
//! them.

mod common;

mod it_agent_evals_v2;
mod it_agent_hardening;
mod it_agents_phase_bc;
mod it_ai_policy;
mod it_answer_retraction;
mod it_auth_admin;
mod it_avatars;
mod it_chat_attachments;
mod it_chat_pii_guard;
mod it_chat_run_lifecycle;
mod it_data_exposure;
mod it_decision_model;
mod it_decision_routing;
mod it_default_behaviour;
mod it_kb_sota;
mod it_kb_wave2_3;
mod it_knowledge_access;
mod it_mcp_easy_connect;
mod it_mcp_hardening;
mod it_mcp_skills_and_gates;
mod it_mcp_sota;
mod it_memory_sota;
mod it_motion_pilot;
mod it_motion_pilot_legacy;
mod it_motion_pilot_legacy_positive;
mod it_org_instructions;
mod it_phase4_kb_mcp;
mod it_phase5_chat_me;
mod it_phase5_parity;
mod it_pipelines_hardening;
mod it_pipelines_wave3;
mod it_pod_kill_sse;
mod it_prism_invite_scope;
mod it_prism_motion_access;
mod it_prism_motion_anchors;
mod it_prism_motion_artifacts;
mod it_prism_motion_audit;
mod it_prism_motion_comments;
mod it_prism_motion_controls;
mod it_prism_motion_dispatch_files;
mod it_prism_motion_export_reaudit;
mod it_prism_motion_export_regeneration;
mod it_prism_motion_exports;
mod it_prism_motion_identity;
mod it_prism_motion_lineage;
mod it_prism_motion_lineage_edges;
mod it_prism_motion_proposal_recovery;
mod it_prism_motion_proposals;
mod it_prism_motion_races;
mod it_prism_motion_reaudit;
mod it_prism_motion_repin;
mod it_prism_motion_replay;
mod it_prism_motion_storyboard;
mod it_prism_sandbox;
mod it_prism_server_save;
mod it_prism_sota;
mod it_prism_turn_intent;
mod it_prisms_billing;
mod it_projects_sota;
mod it_prompt_registry;
mod it_rantai_kb_wiring;
mod it_retracted_retention;
mod it_routing_examples;
mod it_routing_previews;
mod it_routing_tests;
mod it_safety_model;
mod it_safety_output;
mod it_settings_sota;
mod it_settings_wave2_3;
mod it_side_usage;
mod it_sso_oauth;
mod it_upload_safety;
mod it_workspace;
mod motion_controls_support;
mod motion_export_fixture;
mod motion_proof_support;
mod motion_proposal_support;
mod server_tenancy;
