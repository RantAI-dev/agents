//! Vertical routes for Prisms, Agents/MCP Approvals, Billing/Midtrans, and GDPR Erasure (Slice P2-C).

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
}
