//! Shared assets for Prisms (P0): inventory, promotion, revocation, version pins and catalog.

pub(crate) mod access;
pub(crate) mod approval;
pub(crate) mod catalog;
mod cursor;
pub(crate) mod dto;
mod inventory;
pub(crate) mod motion;
pub mod pins;
pub(crate) mod promotion;
pub(crate) mod registration;
pub(crate) mod render;
pub(crate) mod search;
pub(crate) mod source_refs;
mod source_refs_react;
pub(crate) mod turn;

use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(catalog::router())
        .merge(inventory::router())
        .merge(promotion::router())
}
