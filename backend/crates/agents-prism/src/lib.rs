//! Prisms (8 kinds), immutable version manifests, Design Systems, and signed preview URLs (M4).

pub mod content_origin;
pub mod design_system;
pub mod manifest;
pub mod motion;
pub mod motion_build;
pub mod motion_lineage;
pub mod motion_mapping;
pub mod motion_mapping_chain;
pub mod patching;
pub mod svg;

pub use content_origin::{
    ContentOriginError, MAX_PREVIEW_TTL_SECONDS, SignedPreviewParams, content_origin_csp_header,
    generate_public_share_token, sign_preview_url, verify_preview_signature,
    verify_public_share_token,
};
pub use design_system::{DesignSystemSpec, compile_design_prompt};
pub use manifest::{ManifestFileEntry, PrismVersionManifest, build_manifest, manifest_object_key};
pub use motion::{MotionError, Scene, ValidateOptions, validate_scene};
pub use motion_build::{
    motion_build_key, motion_design_revision, motion_export_object_key,
    motion_export_staging_object_key, motion_media_manifest_sha256, motion_poster_object_key,
    motion_still_object_key, scene_build_key,
};
pub use motion_lineage::{
    LINEAGE_SCHEMA, ShotLineage, ShotTombstone, VersionLineage, declared_retimes_from_operations,
    derive_lineage, derive_lineage_json, identity_lineage, map_shot_interval,
};
pub use motion_mapping::{MappingOutcome, MappingState, map_motion_anchor};
pub use motion_mapping_chain::map_motion_anchor_across_versions;
pub use patching::{
    CommentBridgeHandshake, PatchOptions, RidPatchOp, apply_data_rid_patches,
    apply_data_rid_patches_with_options, verify_bridge_message,
};
pub use svg::svg_diagnostics;

use agents_kernel::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Internal Prism domain errors. No client-facing text is built from these.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrismError {
    #[error("invalid relative path: {0}")]
    InvalidPath(String),
    #[error("duplicate path in version manifest: {0}")]
    DuplicatePath(String),
    #[error("data-rid not found: {0}")]
    RidNotFound(String),
    #[error("multiple elements carry data-rid: {0}")]
    DuplicateRid(String),
    #[error("data-rid patches overlap: {0} and {1}")]
    OverlappingRids(String, String),
    #[error("script tags are not permitted in comment-patched content")]
    ScriptInPatchContent,
    #[error("MessageChannel nonce mismatch")]
    NonceMismatch,
    #[error("empty MessageChannel nonce")]
    EmptyNonce,
    #[error("user gesture was not confirmed for the comment bridge")]
    UserGestureRequired,
    #[error("design tokens must be an object containing color and typography")]
    InvalidDesignTokens,
    #[error("design rules exceed the 16 KiB limit ({actual} bytes)")]
    RulesTooLong { actual: usize },
    #[error("design tokens could not be serialized")]
    TokenSerialization,
}

impl PrismError {
    /// Maps a domain failure onto an existing registered code; no new API code is needed.
    #[must_use]
    pub const fn error_code(&self) -> ErrorCode {
        match self {
            Self::RidNotFound(_) => ErrorCode::NotFound,
            Self::DuplicateRid(_) => ErrorCode::Conflict,
            Self::ScriptInPatchContent
            | Self::NonceMismatch
            | Self::EmptyNonce
            | Self::UserGestureRequired => ErrorCode::PermissionDenied,
            Self::OverlappingRids(..) => ErrorCode::InvalidRequest,
            Self::InvalidPath(_)
            | Self::DuplicatePath(_)
            | Self::InvalidDesignTokens
            | Self::RulesTooLong { .. }
            | Self::TokenSerialization => ErrorCode::InvalidRequest,
        }
    }
}

impl From<PrismError> for ApiError {
    fn from(err: PrismError) -> Self {
        Self::new(err.error_code())
    }
}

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
    Motion,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prism_domain_errors_map_to_registered_codes() {
        assert_eq!(
            PrismError::RidNotFound("x".into()).error_code(),
            ErrorCode::NotFound
        );
        assert_eq!(
            PrismError::NonceMismatch.error_code(),
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            PrismError::InvalidDesignTokens.error_code(),
            ErrorCode::InvalidRequest
        );
    }
}
