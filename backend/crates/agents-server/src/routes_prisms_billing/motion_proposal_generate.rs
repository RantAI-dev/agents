//! HTTP-process entry into the shared Motion proposal generator (§6).
//!
//! Generation and recovery live in `agents-worker::motion` so the API fast path and the worker
//! sweep share one implementation, claim protocol and terminal-write fence.

use agents_auth::sessions::ActorRef;
use agents_worker::motion::{ProposalLlmConfig, generate_motion_proposal};
use uuid::Uuid;

use crate::AppState;

pub(crate) use agents_worker::motion::RETRY_AFTER_MS;

pub(crate) fn spawn_generation(
    state: AppState,
    actor: ActorRef,
    prism_id: Uuid,
    proposal_id: Uuid,
) {
    let Some(pool) = state.db.clone() else {
        tracing::warn!(
            tenant_id = %actor.tenant_id.as_uuid(),
            prism_id = %prism_id,
            proposal_id = %proposal_id,
            "motion proposal generation skipped because the database is unavailable"
        );
        return;
    };
    let config = ProposalLlmConfig {
        base_url: state.llm_base_url.clone(),
        api_key: state.llm_api_key.clone(),
        deadlines: state.llm_deadlines,
    };
    tokio::spawn(async move {
        if let Err(code) = generate_motion_proposal(
            &pool,
            &config,
            actor.tenant_id,
            actor.user_id,
            prism_id,
            proposal_id,
        )
        .await
        {
            tracing::warn!(
                tenant_id = %actor.tenant_id.as_uuid(),
                prism_id = %prism_id,
                proposal_id = %proposal_id,
                error = code,
                "motion proposal generation failed"
            );
        }
    });
}
