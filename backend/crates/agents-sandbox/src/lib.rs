//! Sandbox backend capability detection (CubeSandbox KVM+XFS vs gVisor `runsc` fallback).

pub mod artifact_tags;
pub(crate) mod connect_frames;
pub mod cubesandbox;
pub mod deck;
pub mod design_tokens;
pub mod executor;
pub mod layout_guard;
pub mod markdown;
pub mod motion_boundary;
pub mod motion_transfer;
pub mod outputs;
pub mod policy;
pub mod preview_check;
mod react_build;
pub mod render;
pub mod session;
pub mod svg_theme;

use std::path::Path;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use cubesandbox::{CubeSandboxClient, CubeSandboxConfig, CubeSandboxProbe};
pub use deck::{
    DeckDocument, DeckSlide, DeckVisual, SlideLayoutKind, VisualFit, VisualPosition,
    deck_raw_diagnostics, is_valid_visual_ref, split_columns, split_metric, split_metrics,
    validate_deck,
};
pub use design_tokens::{ResolvedDesignPalette, project_design_tokens, unknown_token_paths};
pub use executor::{
    BuiltPreview, CodeLanguage, CodeRunResult, DockerSandboxExecutor, SandboxBackendMode,
    SandboxExecError, SandboxOutputFile, SandboxRuntimeConfig, SandboxRuntimeStatus,
    SkippedOutputFile,
};
pub use layout_guard::{LayoutAuditReport, LayoutViolation, evaluate_layout_guard};
pub use markdown::{
    MarkdownImageRef, render_markdown_article, render_markdown_article_with_resolved,
    render_markdown_document, render_markdown_document_with_resolved, scan_image_destinations,
};
pub use policy::{
    QuotaPolicy, SandboxError, SandboxQuota, select_driver, validate_quota,
    validate_quota_with_policy,
};
pub use preview_check::{PreviewCheckReport, evaluate_preview_check};
pub use render::{
    has_mountable_react_export, render_deck_html, render_deck_html_with_palette,
    render_deck_html_with_palette_and_media, wrap_html_preview, wrap_html_preview_with_palette,
};
pub use session::SandboxSessionScope;
pub use svg_theme::resolve_svg_theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxDriver {
    CubeSandboxKvm,
    GvisorRunsc,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostSandboxCapabilities {
    pub has_kvm: bool,
    pub has_runsc: bool,
    pub selected_driver: SandboxDriver,
}

/// Probes local host capabilities without executing privileged operations.
#[must_use]
pub fn probe_host() -> HostSandboxCapabilities {
    let has_kvm = Path::new("/dev/kvm").exists();
    let has_runsc =
        Path::new("/usr/bin/runsc").exists() || Path::new("/usr/local/bin/runsc").exists();
    let selected_driver = if has_kvm {
        SandboxDriver::CubeSandboxKvm
    } else if has_runsc {
        SandboxDriver::GvisorRunsc
    } else {
        SandboxDriver::Unavailable
    };
    HostSandboxCapabilities {
        has_kvm,
        has_runsc,
        selected_driver,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_host_returns_consistent_driver() {
        let caps = probe_host();
        if caps.has_kvm {
            assert_eq!(caps.selected_driver, SandboxDriver::CubeSandboxKvm);
        } else if caps.has_runsc {
            assert_eq!(caps.selected_driver, SandboxDriver::GvisorRunsc);
        } else {
            assert_eq!(caps.selected_driver, SandboxDriver::Unavailable);
        }
    }
}
