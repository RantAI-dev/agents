//! Motion version side effects shared by the API fast path and the worker recovery sweep:
//! placement mapping and isolated poster/still production (§5, §7.5, §7.6).

mod artifacts;
mod mapping;
mod render;
mod sweep;

pub use artifacts::{
    ARTIFACT_ATTEMPT_CAP, ARTIFACT_CLAIM_LEASE_SECS, ARTIFACT_RETRY_BACKOFF_SECS, RenderOutcome,
    render_motion_artifacts,
};
pub use mapping::map_motion_placements;
pub use sweep::{DEFAULT_BATCH_LIMIT, MotionSweepReport, sweep_motion, sweep_motion_tenant};
