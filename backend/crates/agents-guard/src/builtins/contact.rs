//! Contact identifiers: phone numbers (Indonesian mobile and E.164) and email addresses.

use super::{PatternDef, RecognizerDef};
use crate::validators::Check;

/// Indonesian mobile numbers are written `+62 812-3456-7890`, `62812...` or `0812...`; the groups
/// are separated by spaces or dashes. The generic E.164 pattern covers other countries, and its
/// lower score lets the specific Indonesian match win when both fit the same span.
pub(crate) const PHONE: RecognizerDef = RecognizerDef {
    entity: "PHONE",
    slug: "phone",
    context: &[
        "telepon",
        "telp",
        "hp",
        "handphone",
        "whatsapp",
        "wa",
        "phone",
        "mobile",
        "nomor telepon",
    ],
    patterns: &[
        PatternDef {
            regex: r"(?:\+62|62|0)8(?:[ -]?\d){8,11}\b",
            score: 0.6,
            check: Check::PhoneId,
        },
        PatternDef {
            regex: r"\+[1-9](?:[ .\-]?\d){7,14}\b",
            score: 0.5,
            check: Check::E164,
        },
    ],
};

/// A local part, one or more domain labels and a letters-only TLD.
pub(crate) const EMAIL: RecognizerDef = RecognizerDef {
    entity: "EMAIL",
    slug: "email",
    context: &["email", "e-mail", "surel", "alamat email"],
    patterns: &[PatternDef {
        regex: r"[A-Za-z0-9._%+\-]+@(?:[A-Za-z0-9\-]+\.)+[A-Za-z]{2,}",
        score: 0.85,
        check: Check::None,
    }],
};
