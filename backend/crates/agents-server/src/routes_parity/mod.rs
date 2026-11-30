//! Phase 5 parity routes: design systems, AI agent drafter, agent sharing grants,
//! public Prism rendering, and admin invite / SSO / access-check endpoints.

mod admin_extra;
mod agent_draft;
mod agent_grants;
mod design_systems;
mod dto;
mod public_share;

use axum::response::Response;
use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(design_systems::router())
        .merge(agent_draft::router())
        .merge(agent_grants::router())
        .merge(admin_extra::router())
}

/// Called by `lib.rs::public_share_shell` once it has validated the token's shape.
pub async fn render_public_prism(state: &AppState, token: &str) -> Response {
    public_share::render(state, token).await
}

/// Called by `lib.rs::public_invite_shell` once it has validated the token's shape.
pub async fn render_prism_email_invite(state: &AppState, token: &str) -> Response {
    public_share::render_invite(state, token).await
}
