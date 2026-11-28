//! Prisms (7 kinds), immutable version manifests, Design Systems, and signed preview URLs (M4).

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
