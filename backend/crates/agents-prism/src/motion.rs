//! Motion scene validation moved to the engine crate; this re-export keeps the shipped path.
pub use agents_motion::schema::{MotionError, Scene, ValidateOptions, validate_scene};
