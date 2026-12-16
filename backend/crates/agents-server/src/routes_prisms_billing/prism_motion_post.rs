//! Post-commit Motion version side effects: map open review threads and schedule artifacts.
//!
//! Mapping is durable and idempotent; artifact rendering is detached so a save never waits on
//! the render child or reports a skipped/failed render as success. The worker recovery sweep
//! retries anything that a crash, failure or lease expiry leaves behind.

use agents_kernel::TenantId;
use agents_worker::motion::{
    map_motion_placements, render_motion_artifacts, render_motion_proposal_artifacts,
};
use uuid::Uuid;

use crate::AppState;

/// Runs immediately after a Motion version transaction committed. Placement errors are logged
/// and never turn a committed save into a failure.
pub(crate) async fn after_motion_version_saved(
    state: &AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) {
    let Some(pool) = state.db.as_ref() else {
        return;
    };
    if let Err(error) =
        map_motion_placements(pool, TenantId::from_uuid(tenant), prism_id, version).await
    {
        tracing::warn!(
            tenant_id = %tenant,
            prism_id = %prism_id,
            version,
            error = %error,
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
    let Some(pool) = state.db.clone() else {
        return;
    };
    let storage = state.storage.clone();
    tokio::spawn(async move {
        if let Err(code) = render_motion_artifacts(
            &pool,
            &storage,
            TenantId::from_uuid(tenant),
            prism_id,
            version,
        )
        .await
        {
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

/// Schedules normalized candidate stills for a ready proposal, idempotently. The worker sweep
/// retries anything a crash or render failure leaves behind.
pub(crate) fn schedule_proposal_artifacts(
    state: AppState,
    tenant: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
) {
    let Some(pool) = state.db.clone() else {
        return;
    };
    let storage = state.storage.clone();
    tokio::spawn(async move {
        if let Err(code) = render_motion_proposal_artifacts(
            &pool,
            &storage,
            TenantId::from_uuid(tenant),
            prism_id,
            proposal_id,
        )
        .await
        {
            tracing::warn!(
                tenant_id = %tenant,
                prism_id = %prism_id,
                proposal_id = %proposal_id,
                code,
                "motion proposal candidate stills were not produced"
            );
        }
    });
}
