//! Motion pilot instrumentation: content-free client samples and the staff scorecard.

mod motion_rate_limit;
mod motion_samples;
mod motion_scorecard;

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(motion_samples::router())
        .merge(motion_scorecard::router())
}
