//! Credentials and keys. These are the findings that `block` on input by default (`AiPolicy`), so
//! their shapes are deliberately specific rather than "any long random-looking string".

use super::{PatternDef, RecognizerDef};
use crate::validators::Check;

pub(crate) const SECRET: RecognizerDef = RecognizerDef {
    entity: "SECRET",
    slug: "secret",
    context: &[
        "api key",
        "api-key",
        "apikey",
        "token",
        "secret",
        "password",
        "kata sandi",
        "kunci",
        "credential",
        "authorization",
    ],
    patterns: &[
        PatternDef {
            regex: r"\bsk-[A-Za-z0-9]{20,}\b",
            score: 0.9,
            check: Check::None,
        },
        PatternDef {
            regex: r"\brantai_sk_[A-Za-z0-9]{16,}\b",
            score: 0.95,
            check: Check::None,
        },
        PatternDef {
            regex: r"\bAKIA[0-9A-Z]{16}\b",
            score: 0.95,
            check: Check::None,
        },
        PatternDef {
            regex: r"\bghp_[A-Za-z0-9]{36}\b",
            score: 0.9,
            check: Check::None,
        },
        PatternDef {
            regex: r"\bxox[baprs]-[A-Za-z0-9\-]{10,}\b",
            score: 0.9,
            check: Check::None,
        },
        // Dotted JWT: header and payload are base64url JSON, so both start with `eyJ`.
        PatternDef {
            regex: r"\beyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}",
            score: 0.85,
            check: Check::None,
        },
        // `.*?` with the `s` flag spans the newlines of a PEM block. Output masking of a PEM block in
        // a stream is bounded by the hold-back window (see `masker::StreamMasker`); the final pass
        // over the stored text still catches it.
        PatternDef {
            regex: r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
            score: 0.95,
            check: Check::None,
        },
    ],
};
