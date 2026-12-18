//! P1 image generation: catalog, preferences, proposal-only tools and durable approval jobs.

pub mod admin;
pub mod admission;
pub mod catalog;
pub mod dto;
pub mod jobs;
pub mod preferences;
pub mod store;
pub mod tools;

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(admin::router())
        .merge(preferences::router())
        .merge(admission::router())
        .merge(jobs::router())
}
