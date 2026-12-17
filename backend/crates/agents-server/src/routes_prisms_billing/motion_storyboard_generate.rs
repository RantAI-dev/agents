//! HTTP-process entry into the shared Motion storyboard draft generator (§3).

use agents_auth::sessions::ActorRef;
use agents_worker::motion::{
    ProposalLlmConfig, StoryboardClaim, StoryboardRunOutcome,
    generate_motion_storyboard_claimed_with_store,
};
use uuid::Uuid;

use crate::AppState;

pub(crate) fn spawn_draft(
    state: AppState,
    actor: ActorRef,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
) {
    let Some(pool) = state.db.clone() else {
        tracing::warn!(
            tenant_id = %actor.tenant_id.as_uuid(),
            storyboard_id = %storyboard_id,
            "motion storyboard draft generation skipped because the database is unavailable"
        );
        return;
    };
    let config = ProposalLlmConfig {
        base_url: state.llm_base_url.clone(),
        api_key: state.llm_api_key.clone(),
        deadlines: state.llm_deadlines,
    };
    let storage = state.storage.clone();
    tokio::spawn(async move {
        match generate_motion_storyboard_claimed_with_store(
            &storage,
            &pool,
            &config,
            actor.tenant_id,
            actor.user_id,
            storyboard_id,
            claim,
        )
        .await
        {
            Ok(StoryboardRunOutcome::Ready { prism_id, version }) => {
                crate::routes_prisms_billing::prism_motion_post::after_motion_version_saved(
                    &state,
                    actor.tenant_id.as_uuid(),
                    prism_id,
                    version,
                )
                .await;
            }
            Ok(_) => {}
            Err(code) => {
                tracing::warn!(
                    tenant_id = %actor.tenant_id.as_uuid(),
                    storyboard_id = %storyboard_id,
                    error = code,
                    "motion storyboard draft generation failed"
                );
            }
        }
    });
}
