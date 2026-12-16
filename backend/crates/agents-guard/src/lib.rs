//! Guardrails: Presidio-style PII and pattern recognition, plus the L2 safety classifier.
//!
//! The L0 half is `docs/design/decision-engine.md` §4.1: a tenant's `PiiPolicy` compiled once into
//! regex recognizers and validators, then run over a prompt or an answer in linear time. It does no
//! I/O — no database, no HTTP, no clock — so it can run inside a request without touching a
//! dependency, and it is unit-testable without one.
//!
//! The L2 half is §4.2: [`SafetyClassifier`] and the [`Qwen3GuardClassifier`] adapter that speaks to
//! a separately served Qwen3Guard-Gen behind an OpenAI-compatible endpoint. Its wire format and the
//! tenant policy applied to it ([`parse_verdict`], [`policy_action`]) are pure; only the adapter in
//! [`classifier`] does network I/O, through `agents-llm` and `agents-egress`.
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
mod classifier;
mod engine;
mod masker;
mod output_window;
mod safety;
mod validators;

pub use classifier::{
    DEFAULT_GUARD_MODEL, DEFAULT_GUARD_TIMEOUT, GuardEndpoint, GuardUsage, MAX_GUARD_INPUT_CHARS,
    Qwen3GuardClassifier, SafetyClassifier, SafetyError, classify_response_timed, classify_timed,
    is_loopback_url,
};
pub use engine::{CompiledPolicy, Direction, Finding};
pub use masker::{
    MAX_HELD, Placeholders, StreamMasker, mask, mentions_placeholder, pseudonymize,
    pseudonymize_with, utf16_span,
};
pub use output_window::{
    Claim, GuardJob, MAX_PENDING_WINDOWS, Offered, OutputWindow, WINDOW_CHARS,
    WINDOW_OVERLAP_CHARS, WindowPlanner, WindowQueue,
};
pub use safety::{
    GuardCategory, SafetyAction, SafetyLevel, SafetyParseError, SafetyVerdict, is_enabled,
    parse_verdict, policy_action, unavailable_action,
};
