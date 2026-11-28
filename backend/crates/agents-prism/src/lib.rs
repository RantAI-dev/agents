//! Prisms (7 kinds), immutable version manifests, Design Systems, and signed preview URLs (M4).

pub mod content_origin;

pub use content_origin::{
    ContentOriginError, MAX_PREVIEW_TTL_SECONDS, SignedPreviewParams, content_origin_csp_header,
    generate_public_share_token, sign_preview_url, verify_preview_signature,
    verify_public_share_token,
};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrismKind {
    Html,
    React,
    Markdown,
    Mermaid,
    Svg,
    Deck,
    Code,
}
