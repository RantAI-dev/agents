//! Money-moving identifiers: bank accounts, payment cards and IBANs.

use super::{PatternDef, RecognizerDef};
use crate::validators::Check;

/// No public checksum exists for an Indonesian account number, so 10–16 digits score below the
/// minimum and only a context word (`rekening`, `norek`, …) makes it a finding.
pub(crate) const BANK_ACCOUNT: RecognizerDef = RecognizerDef {
    entity: "BANK_ACCOUNT",
    slug: "bank_account",
    context: &[
        "rekening",
        "no. rek",
        "norek",
        "nomor rekening",
        "rek",
        "account number",
        "acct",
    ],
    patterns: &[PatternDef {
        regex: r"\b\d{10,16}\b",
        score: 0.3,
        check: Check::None,
    }],
};

/// 13–19 digits, grouped with spaces or dashes, and only a candidate that passes Luhn and is
/// grouped like a card counts. That separates a card number from other long numbers.
pub(crate) const PAYMENT_CARD: RecognizerDef = RecognizerDef {
    entity: "PAYMENT_CARD",
    slug: "payment_card",
    context: &[
        "kartu",
        "card",
        "kartu kredit",
        "kartu debit",
        "credit",
        "debit",
        "visa",
        "mastercard",
    ],
    patterns: &[PatternDef {
        regex: r"\b\d(?:[ \-]?\d){12,18}\b",
        score: 0.6,
        check: Check::PaymentCard,
    }],
};

/// Two country letters, two check digits and up to 30 more characters, printed in groups of four.
pub(crate) const IBAN: RecognizerDef = RecognizerDef {
    entity: "IBAN",
    slug: "iban",
    context: &["iban", "swift", "bank account"],
    patterns: &[PatternDef {
        regex: r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,4})?\b",
        score: 0.6,
        check: Check::Iban,
    }],
};
