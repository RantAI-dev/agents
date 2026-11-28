//! Three-level memory (User General, Siloed Project, Incognito) with user-only extraction (M2).
//!
//! Every entry point here is pure domain logic: no I/O, no database driver, no HTTP client. The
//! storage layer owns persistence; this crate owns the invariants that keep untrusted model and
//! tool output out of long-term memory.

pub mod guard;
pub mod markdown_sanitizer;

pub use guard::{
    MemoryAccessContext, MemoryEntryRef, MemoryGuardError, MemoryScope, MemorySource, TurnInput,
    TurnRole, can_auto_modify, extractable_user_turns, format_memory_prompt_block,
    guard_auto_update, guard_memory_read, guard_memory_write, validate_candidate_fact,
};
pub use markdown_sanitizer::sanitize_markdown_images;
