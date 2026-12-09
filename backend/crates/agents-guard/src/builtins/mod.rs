//! The built-in recognizers from `docs/design/decision-engine.md` §4.1, one module per family.
//!
//! Each built-in is a static definition: the regex that finds a shape, the score it starts at, and
//! the check that decides whether the shape is an identifier. The policy decides whether it runs
//! and what it does (`BuiltinRule`), never what it matches — a tenant can turn a built-in off but
//! cannot rewrite it.

mod contact;
mod finance;
mod identity;
mod network;
mod secrets;

use agents_core::ai_policy::BuiltinEntity;

use crate::validators::Check;

/// One regex and how much a match of it is worth before context words.
#[derive(Debug)]
pub(crate) struct PatternDef {
    pub(crate) regex: &'static str,
    pub(crate) score: f64,
    pub(crate) check: Check,
}

/// A built-in entity: the label shown in `[LABEL]`, its patterns and its context words.
#[derive(Debug)]
pub(crate) struct RecognizerDef {
    /// Label of a finding, upper snake case (`BANK_ACCOUNT`).
    pub(crate) entity: &'static str,
    /// Recognizer id reported with the finding (`builtin:bank_account`).
    pub(crate) slug: &'static str,
    pub(crate) patterns: &'static [PatternDef],
    /// Words that raise a match's score when they appear within the context window.
    pub(crate) context: &'static [&'static str],
}

/// The definition for `entity`, which always exists for every member of `BuiltinEntity::ALL`.
pub(crate) fn definition(entity: BuiltinEntity) -> &'static RecognizerDef {
    match entity {
        BuiltinEntity::Nik => &identity::NIK,
        BuiltinEntity::Npwp => &identity::NPWP,
        BuiltinEntity::Bpjs => &identity::BPJS,
        BuiltinEntity::Phone => &contact::PHONE,
        BuiltinEntity::BankAccount => &finance::BANK_ACCOUNT,
        BuiltinEntity::PaymentCard => &finance::PAYMENT_CARD,
        BuiltinEntity::Email => &contact::EMAIL,
        BuiltinEntity::Iban => &finance::IBAN,
        BuiltinEntity::IpAddress => &network::IP_ADDRESS,
        BuiltinEntity::Secret => &secrets::SECRET,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{DFA_SIZE_LIMIT, SIZE_LIMIT};
    use regex::RegexBuilder;

    #[test]
    fn every_entity_has_a_definition_whose_label_matches_its_name() {
        let mut labels = Vec::new();
        for entity in BuiltinEntity::ALL {
            let definition = definition(entity);
            assert!(!definition.patterns.is_empty(), "{}", definition.entity);
            assert!(!definition.slug.is_empty(), "{}", definition.entity);
            assert!(
                definition
                    .entity
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{} is not upper snake case",
                definition.entity
            );
            labels.push(definition.entity);
        }
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), BuiltinEntity::ALL.len());
    }

    #[test]
    fn every_builtin_pattern_compiles_under_the_engine_limits() {
        for entity in BuiltinEntity::ALL {
            for pattern in definition(entity).patterns {
                let built = RegexBuilder::new(pattern.regex)
                    .size_limit(SIZE_LIMIT)
                    .dfa_size_limit(DFA_SIZE_LIMIT)
                    .build();
                assert!(
                    built.is_ok(),
                    "{} pattern {:?} does not compile",
                    definition(entity).entity,
                    pattern.regex
                );
                assert!(
                    (0.0..=1.0).contains(&pattern.score),
                    "{} has a score outside 0–1",
                    definition(entity).entity
                );
            }
        }
    }
}
