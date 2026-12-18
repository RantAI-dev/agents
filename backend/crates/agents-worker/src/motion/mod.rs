//! Motion version side effects shared by the API fast path and the worker recovery sweep:
//! placement mapping, isolated poster/still production and edit proposal generation (§5, §6, §7.5,
//! §7.6, §8).

mod admission;
mod artifacts;
mod asset_source;
mod child_transfer;
mod due;
mod export;
mod export_access;
mod export_audio;
mod export_claim;
mod export_cleanup;
mod export_commit;
mod export_identity;
mod export_inputs;
mod export_verify;
mod files;
mod identity;
mod mapping;
mod model_call;
mod pilot;
mod proposal_assets;
mod proposal_dispatch;
mod proposal_generate;
mod proposal_impact;
mod proposal_reply;
mod proposal_scope;
mod proposal_sweep;
mod proposal_validate;
mod proposal_verify;
mod rearm;
mod render;
mod storyboard_dispatch;
mod storyboard_generate;
mod storyboard_media;
mod storyboard_sweep;
mod sweep;
mod switches;
mod temp_root;
mod version_artifacts;

use std::sync::OnceLock;

use agents_motion::Fonts;

pub use admission::{
    AdmittedMotionWrite, MotionWriteRequest, MotionWriteTarget, admit_motion_write,
    authorize_motion_replacement, authorize_storyboard_file, require_eligible_motion_version,
};
pub use artifacts::{
    ARTIFACT_ATTEMPT_CAP, ARTIFACT_CLAIM_LEASE_SECS, ARTIFACT_RETRY_BACKOFF_SECS, RenderOutcome,
    render_motion_proposal_artifacts,
};
pub use asset_source::authorize_asset_for_actor;
pub use due::{
    export_cleanup_tenants, export_tenants, motion_tenants, proposal_tenants, storyboard_tenants,
};
pub use export::{
    EXPORT_ATTEMPT_CAP, EXPORT_CLAIM_LEASE_SECS, EXPORT_HEARTBEAT_INTERVAL_MS,
    EXPORT_MAX_OUTPUT_BYTES, EXPORT_RETRY_BACKOFF_SECS, EXPORT_RETRY_JITTER_SECS, ExportOutcome,
    ExportSweepReport, MotionExportClaim, claim_motion_export, process_claimed_motion_export,
    process_next_motion_export, sweep_motion_exports, sweep_motion_exports_tenant,
};
pub use export_audio::{FrozenExportAudio, verify_export_audio_grant};
pub use export_claim::{heartbeat_export, update_progress};
pub use export_cleanup::{
    EXPORT_CLEANUP_BATCH_LIMIT, ExportCleanupReport, sweep_motion_export_cleanup,
    sweep_motion_export_cleanup_tenant,
};
pub use export_commit::complete_motion_export_success;
pub use export_identity::{
    ExportArtifactRow, ExportIdentityError, ResolvedExportIdentity, resolve_saved_export_identity,
};
pub use export_verify::VerifiedReport;
pub use files::{
    AuthorizedMotionFile, FrozenMotionFile, MotionFileError, MotionFileUse,
    authorize_chat_attachment, authorize_file_for_actor, authorize_replacement_asset,
    load_version_file_grants, normalize_replacement_asset_op, normalize_sha256,
    resolve_scene_file_grants, revalidate_proposal_files, revalidate_version_files,
    store_version_file_grants,
};
pub use identity::{
    IDENTITY_UNAVAILABLE_CODE, MotionVersionIdentity, is_sha256_hex,
    persist_motion_version_identity, resolve_motion_version_identity,
};
pub use mapping::map_motion_placements;
pub use model_call::ProposalLlmConfig;
pub use pilot::{
    LATENCY_EDGES_MS, PILOT_BUCKET_COUNT, PilotDimension, PilotMetric, PilotSample,
    PilotScorecardRow, RSS_EDGES_BYTES, SLOW_FRAME_MS, bucket_index, percentile_from_buckets,
    record_export_pilot_histograms, scorecard_rows,
};
pub use proposal_assets::check_in_conn;
pub use proposal_generate::{
    LlmEnv, PROPOSAL_ATTEMPT_CAP, PROPOSAL_CLAIM_LEASE_SECS, ProposalClaim, ProposalRunOutcome,
    RETRY_AFTER_MS, generate_motion_proposal,
};
pub use proposal_scope::{
    MAX_INSTRUCTION_CHARS, MAX_PROPOSAL_THREADS, PROPOSAL_TTL_HOURS, StoredSelectedThread,
    build_context, build_scope_plan, load_selected_threads, normalize_scope,
};
pub use proposal_sweep::{
    ProposalSweepReport, sweep_motion_proposals, sweep_motion_proposals_tenant,
};
pub use proposal_validate::{
    CandidateError, PreparedCandidate, ProposalFlags, check_operation_shapes, prepare_candidate,
};
pub use proposal_verify::{promote_verified_proposal, proposal_visual_proof_in_conn};
pub use rearm::rearm_unavailable_artifacts;
pub(crate) use render::normalize_media_in_boundary;
pub use render::render_motion_proof_frame;
pub use storyboard_generate::{
    StoryboardClaim, StoryboardRunOutcome, generate_motion_storyboard_claimed,
    generate_motion_storyboard_claimed_with_store,
};
pub use storyboard_sweep::{
    StoryboardSweepReport, sweep_motion_storyboards, sweep_motion_storyboards_tenant,
    sweep_motion_storyboards_tenant_with_store, sweep_motion_storyboards_with_store,
};
pub use sweep::{
    DEFAULT_BATCH_LIMIT, MotionSweepReport, sweep_motion, sweep_motion_mapping,
    sweep_motion_mapping_tenant, sweep_motion_tenant,
};
pub use switches::{
    MotionCapability, MotionSwitches, capability_enabled, parse_staff_list, parse_switch,
    scorecard_staff,
};
pub use version_artifacts::render_motion_artifacts;

static FONTS: OnceLock<Fonts> = OnceLock::new();

/// Packaged faces parsed once per process; Motion validation must not rebuild them per request.
pub fn packaged_fonts() -> &'static Fonts {
    FONTS.get_or_init(Fonts::packaged)
}

/// `MOTION_MAX_SCHEMA`: 1 (default) or 2; schema-2 writes stay off until every reader ships.
#[must_use]
pub fn motion_max_schema() -> u8 {
    std::env::var("MOTION_MAX_SCHEMA")
        .ok()
        .and_then(|value| value.trim().parse::<u8>().ok())
        .filter(|value| matches!(value, 1 | 2))
        .unwrap_or(1)
}
