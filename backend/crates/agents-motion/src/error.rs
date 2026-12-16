//! Engine errors with the stable codes of §12.

use std::fmt;

/// One engine failure code (`font_unavailable`, `asset_unavailable`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineError {
    code: &'static str,
}

impl EngineError {
    pub(crate) const fn new(code: &'static str) -> Self {
        Self { code }
    }

    /// Stable code from `docs/specs/prism-motion.md` §12.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code)
    }
}

impl std::error::Error for EngineError {}
