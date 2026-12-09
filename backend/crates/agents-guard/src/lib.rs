//! L0 guardrails: Presidio-style PII and pattern recognition in pure Rust.
//!
//! This is the first layer of `docs/design/decision-engine.md` §4: a tenant's `PiiPolicy` compiled
//! once into regex recognizers and validators, then run over a prompt or an answer in linear time.
//! It does no I/O — no database, no HTTP, no clock — so it can run inside a request without
//! touching a dependency, and it is unit-testable without one.
//!
//! ```no_run
//! use agents_core::ai_policy::AiPolicy;
//! use agents_guard::{CompiledPolicy, Direction, mask};
//!
//! let policy = CompiledPolicy::compile(&AiPolicy::default().pii)?;
//! let text = "NIK saya 3171011708450001";
//! let findings = policy.scan(text, Direction::Input);
//! assert_eq!(mask(text, &findings), "NIK saya [NIK]");
//! # Ok::<(), Vec<agents_kernel::FieldError>>(())
//! ```
//!
//! Patterns come from three places, all compiled through the same builder with a program size and
//! DFA cache limit: the built-ins in §4.1, the tenant's custom recognizers, and the allow/deny
//! terms. A pattern that cannot compile under those limits is rejected on save with a field error,
//! never at request time.

mod builtins;
mod engine;
mod masker;
mod validators;

pub use engine::{CompiledPolicy, Direction, Finding};
pub use masker::{MAX_HELD, StreamMasker, mask, utf16_span};
