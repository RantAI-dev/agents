//! Post-commit Motion version side effects: map open review threads and schedule artifacts.
//!
//! Mapping is durable and idempotent; artifact rendering is detached so a save never waits on
//! the render child or reports a skipped/failed render as success.

use uuid::Uuid;

use super::prism_motion_artifacts::render_motion_artifacts;
use super::prism_motion_mapping::map_motion_placements;
use crate::AppState;

/// Runs immediately after a Motion version transaction committed. Placement errors are logged
/// and never turn a committed save into a failure.
pub(crate) async fn after_motion_version_saved(
    state: &AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) {
    if let Err(err) = map_motion_placements(state, tenant, prism_id, version).await {
        tracing::warn!(
            tenant_id = %tenant,
            prism_id = %prism_id,
            version,
            code = err.code.as_str(),
            "motion placement mapping failed"
        );
    }
    schedule_motion_artifacts(state.clone(), tenant, prism_id, version);
}

/// Detaches artifact production; the save response never waits on the render child.
pub(crate) fn schedule_motion_artifacts(
    state: AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) {
    tokio::spawn(async move {
        if let Err(code) = render_motion_artifacts(&state, tenant, prism_id, version).await {
            tracing::warn!(
                tenant_id = %tenant,
                prism_id = %prism_id,
                version,
                code,
                "motion artifacts were not produced"
            );
        }
    });
}
