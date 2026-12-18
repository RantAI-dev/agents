//! Deterministic Motion scene validation, evaluation, text layout and rasterisation.

mod build;

/// Engine build fingerprint; any change that alters a draw list or pixel increments it.
#[cfg(feature = "wasm")]
pub use wasm_bindgen;

pub const ENGINE_FINGERPRINT: &str = "motion-engine/1";

/// Pinned rasteriser version recorded by the golden manifest.
pub const TINY_SKIA_VERSION: &str = "0.12.0";
/// Pinned text engine version recorded by the golden manifest.
pub const COSMIC_TEXT_VERSION: &str = "0.19.0";
pub mod detmath;
pub mod drawlist;
pub mod ease;
pub mod error;
pub mod eval;
pub mod fonts;
#[cfg(feature = "render-cli")]
pub mod frame_pool;
pub mod geometry;
pub mod icon_raster;
pub mod image_normalize;
pub mod operation_schema;
pub mod ops;
pub mod path;
pub mod raster;
mod raster_effects;
pub mod schema;
pub mod text;

pub use drawlist::{Affine, DrawList};
pub use error::EngineError;
pub use eval::{EvaluatedFrame, Film, Pose, TransitionInfo, UnitPose};
pub use fonts::{Fonts, font_manifest_hash};
pub use geometry::{Bounds, Hit};
pub use operation_schema::{operation_fields, operation_schema, worked_example};
pub use ops::{Affected, Applied, Operation, apply_operations};
pub use raster::{RenderTarget, RgbaFrame, Stills};
pub use schema::{EaseConfig, MotionError, Scene, ValidateOptions, validate_scene};
