//! Vertical routes for Email/SSO Auth, SCIM 2.0, and Admin Governance (Slice P2-A).

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
}
