//! Vertical routes for Projects, Chats, SSE Streaming, Memory, and Personalization (Slice P2-B).

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
}
