//! Identity numbers issued in Indonesia: NIK, NPWP and BPJS.

use super::{PatternDef, RecognizerDef};
use crate::validators::Check;

/// 16 digits with a province, a birth date and a serial. Written without separators in every real
/// document, so the pattern is plain digits and the validator does the work.
pub(crate) const NIK: RecognizerDef = RecognizerDef {
    entity: "NIK",
    slug: "nik",
    context: &[
        "nik",
        "ktp",
        "e-ktp",
        "nomor induk kependudukan",
        "kependudukan",
    ],
    patterns: &[PatternDef {
        regex: r"\b\d{16}\b",
        score: 0.5,
        check: Check::Nik,
    }],
};

/// The legacy 15-digit number is printed as `99.999.999.9-999.999`; the 16-digit form is either a
/// NIK or the legacy number with a leading zero.
///
/// The plain 16-digit pattern scores below the minimum on purpose: a bare 16-digit number is a NIK
/// candidate, and only the word NPWP nearby makes it a tax id (`decision-engine.md` §4.1).
pub(crate) const NPWP: RecognizerDef = RecognizerDef {
    entity: "NPWP",
    slug: "npwp",
    context: &["npwp", "nomor pokok wajib pajak", "pajak", "tax id"],
    patterns: &[
        PatternDef {
            regex: r"\b\d{2}\.\d{3}\.\d{3}\.\d-\d{3}\.\d{3}\b",
            score: 0.5,
            check: Check::Npwp,
        },
        PatternDef {
            regex: r"\b\d{15}\b",
            score: 0.5,
            check: Check::Npwp,
        },
        PatternDef {
            regex: r"\b\d{16}\b",
            score: 0.3,
            check: Check::Npwp,
        },
    ],
};

/// 13 digits with no check digit at all; only the context word makes it a BPJS number. The base
/// score sits below the minimum so a bare 13-digit number is never flagged.
pub(crate) const BPJS: RecognizerDef = RecognizerDef {
    entity: "BPJS",
    slug: "bpjs",
    context: &["bpjs", "kartu indonesia sehat", "kis", "jkn", "jamsostek"],
    patterns: &[PatternDef {
        regex: r"\b\d{13}\b",
        score: 0.3,
        check: Check::None,
    }],
};
