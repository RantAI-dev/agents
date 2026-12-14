//! Checksum and structure checks a candidate match must also pass.
//!
//! A regex finds a shape; a validator decides whether the shape is really an identifier. The split
//! matters for Indonesia: a 16-digit order number and a NIK have the same shape, and only the
//! birth-date and province rules tell them apart. Validators are pure functions over the matched
//! text, so a custom recognizer can reuse any of them (`Validator` in `agents_core::ai_policy`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// The check applied to every match of one pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// The pattern alone is the decision.
    None,
    Luhn,
    /// Luhn over a number grouped the way cards are printed.
    PaymentCard,
    Nik,
    Npwp,
    Iban,
    Mod11,
    /// Dotted quad, parsed by the standard library rather than a regex.
    Ipv4,
    /// Any IPv6 spelling, parsed by the standard library.
    Ipv6,
    /// Indonesian mobile number: 10–13 digits and not part of a longer digit run.
    PhoneId,
    /// E.164 number: 8–15 digits and not part of a longer digit run.
    E164,
}

impl Check {
    /// Whether `candidate` passes. Never panics: a candidate that is not on a character boundary
    /// (which the engine never produces) is simply rejected.
    pub(crate) fn accepts(self, candidate: &Candidate<'_>) -> bool {
        let matched = candidate.matched();
        match self {
            Self::None => true,
            Self::Luhn => luhn(matched),
            Self::PaymentCard => is_payment_card(candidate),
            Self::Nik => nik(matched),
            Self::Npwp => npwp(matched),
            Self::Iban => iban(matched),
            Self::Mod11 => mod11(matched),
            Self::Ipv4 => is_ipv4(candidate),
            Self::Ipv6 => is_ipv6(candidate),
            Self::PhoneId => is_delimited_number(candidate, 10, 13),
            Self::E164 => is_delimited_number(candidate, 8, 15),
        }
    }
}

impl From<agents_core::ai_policy::Validator> for Check {
    fn from(validator: agents_core::ai_policy::Validator) -> Self {
        use agents_core::ai_policy::Validator;
        match validator {
            Validator::None => Self::None,
            Validator::Luhn => Self::Luhn,
            Validator::Nik => Self::Nik,
            Validator::Npwp => Self::Npwp,
            Validator::Iban => Self::Iban,
            Validator::Mod11 => Self::Mod11,
        }
    }
}

/// One candidate match with the text around it, so a check can look at the neighbouring character
/// (a number inside a longer digit run must not be split out of it).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Candidate<'a> {
    pub(crate) text: &'a str,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl<'a> Candidate<'a> {
    pub(crate) fn matched(&self) -> &'a str {
        self.text.get(self.start..self.end).unwrap_or_default()
    }

    fn before(&self) -> Option<char> {
        self.text
            .get(..self.start)
            .and_then(|prefix| prefix.chars().next_back())
    }

    fn after(&self) -> Option<char> {
        self.text
            .get(self.end..)
            .and_then(|rest| rest.chars().next())
    }
}

/// ASCII digits of `text`, in order. Separators (`.`, `-`, spaces) are ignored so a formatted
/// number and its plain spelling share one implementation.
fn digits(text: &str) -> Vec<u8> {
    text.chars()
        .filter(char::is_ascii_digit)
        .map(|c| (c as u8).saturating_sub(b'0'))
        .collect()
}

/// Luhn (ISO/IEC 7812) over an already digit-only sequence.
pub(crate) fn luhn_digits(value: &[u8]) -> bool {
    if value.is_empty() {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &digit in value.iter().rev() {
        let mut part = u32::from(digit);
        if double {
            part *= 2;
            if part > 9 {
                part -= 9;
            }
        }
        sum += part;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Luhn over the digits of `text`, ignoring separators.
pub(crate) fn luhn(text: &str) -> bool {
    luhn_digits(&digits(text))
}

/// Days in `month` of `year`, or 0 for a month that does not exist.
fn days_in_month(month: u32, year: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

/// NIK (`python-stdnum` `id.nik`): 16 digits `PPRRSSDDMMYYSSSS`.
///
/// The province is the first two digits (11–96 in the published range), and positions 6–11 are the
/// birth date. A woman's day of birth is stored with 40 added, which `% 40` undoes; the century is
/// not encoded, so a date is accepted when either 19xx or 20xx is a real calendar date.
pub(crate) fn nik(text: &str) -> bool {
    let value = digits(text);
    nik_digits(&value)
}

fn nik_digits(value: &[u8]) -> bool {
    if value.len() != 16 {
        return false;
    }
    let two = |index: usize| -> Option<u32> {
        let high = value.get(index)?;
        let low = value.get(index + 1)?;
        Some(u32::from(*high) * 10 + u32::from(*low))
    };
    let Some(province) = two(0) else {
        return false;
    };
    if !(11..=96).contains(&province) {
        return false;
    }
    let (Some(day_part), Some(month), Some(year)) = (two(6), two(8), two(10)) else {
        return false;
    };
    let day = day_part % 40;
    if day == 0 || !(1..=12).contains(&month) {
        return false;
    }
    day <= days_in_month(month, 1900 + year) || day <= days_in_month(month, 2000 + year)
}

/// NPWP (`python-stdnum` `id.npwp`).
///
/// The legacy 15-digit number is a Luhn check over its first 9 digits. A 16-digit number is either
/// a NIK (every citizen's tax id since 2024) or, when it starts with `0`, the legacy number with a
/// leading zero and a Luhn check over the first 10 digits.
pub(crate) fn npwp(text: &str) -> bool {
    let value = digits(text);
    match value.len() {
        15 => value.get(..9).is_some_and(luhn_digits),
        16 => match value.first() {
            Some(0) => value.get(..10).is_some_and(luhn_digits),
            Some(_) => nik_digits(&value),
            None => false,
        },
        _ => false,
    }
}

/// IBAN check digits (ISO 13616, MOD-97-10): move the first four characters to the end, map letters
/// to 10–35, and the whole number modulo 97 must be 1. Accumulated one character at a time so a
/// 34-character IBAN never needs a big integer.
pub(crate) fn iban(text: &str) -> bool {
    let compact: Vec<char> = text
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if !(15..=34).contains(&compact.len()) {
        return false;
    }
    let Some((country, rest)) = compact.split_at_checked(4) else {
        return false;
    };
    let mut remainder = 0u32;
    for &character in rest.iter().chain(country.iter()) {
        let value = if character.is_ascii_digit() {
            u32::from((character as u8).saturating_sub(b'0'))
        } else {
            u32::from((character as u8).saturating_sub(b'A')) + 10
        };
        // Two-digit values (letters) shift the running remainder by 100, one-digit values by 10.
        let base = if value >= 10 { 100 } else { 10 };
        remainder = (remainder * base + value) % 97;
    }
    remainder == 1
}

/// Weighted mod-11, the scheme used by many national identifiers: walking the digits from the
/// right, each digit before the check digit is multiplied by weights 2, 3, 4, 5, 6, 7, 2, 3, …
/// (cycling), and the check digit is the last digit. A number is valid when
/// `(sum of products + check digit) % 11 == 0`. Numbers whose check digit would be 10 cannot be
/// represented and are rejected.
pub(crate) fn mod11(text: &str) -> bool {
    let value = digits(text);
    let Some((check, body)) = value.split_last() else {
        return false;
    };
    if body.is_empty() {
        return false;
    }
    let mut sum = u32::from(*check);
    for (position, &digit) in body.iter().rev().enumerate() {
        let weight = 2 + (position as u32 % 6);
        sum += u32::from(digit) * weight;
    }
    sum.is_multiple_of(11)
}

/// `127.0.0.1` and `0.0.0.0` name the machine itself and tell nothing about a person, but masking
/// them breaks every setup guide.
fn names_a_host(address: IpAddr) -> bool {
    !address.is_loopback() && !address.is_unspecified()
}

fn is_ipv4(candidate: &Candidate<'_>) -> bool {
    let boundary =
        |character: Option<char>| !matches!(character, Some(c) if c.is_ascii_digit() || c == '.');
    boundary(candidate.before())
        && boundary(candidate.after())
        && Ipv4Addr::from_str(candidate.matched()).is_ok_and(|ip| names_a_host(ip.into()))
}

/// `d::bef` inside `body::before` and the path `ade::add` both parse as IPv6, so an address may not
/// touch another word and must contain a digit.
fn is_ipv6(candidate: &Candidate<'_>) -> bool {
    let boundary = |character: Option<char>| !matches!(character, Some(c) if c.is_alphanumeric() || matches!(c, ':' | '.' | '_'));
    candidate
        .matched()
        .bytes()
        .any(|byte| byte.is_ascii_digit())
        && boundary(candidate.before())
        && boundary(candidate.after())
        && Ipv6Addr::from_str(candidate.matched()).is_ok_and(|ip| names_a_host(ip.into()))
}

/// One number in ten passes Luhn, so a row of drawing coordinates (`110 190 190 248 280 212`) often
/// does. Cards are printed in groups of four or more, only the last may be shorter, and are never
/// the digits after a decimal point.
fn is_payment_card(candidate: &Candidate<'_>) -> bool {
    let groups: Vec<&str> = candidate.matched().split([' ', '-']).collect();
    let grouped = groups
        .split_last()
        .is_some_and(|(_, leading)| leading.iter().all(|group| group.len() >= 4));
    let decimal = candidate
        .text
        .get(..candidate.start)
        .and_then(|prefix| prefix.strip_suffix('.'))
        .is_some_and(|prefix| prefix.ends_with(|c: char| c.is_ascii_digit()));
    grouped && !decimal && luhn(candidate.matched())
}

/// A number with `min..=max` digits that is not glued to other digits on either side.
fn is_delimited_number(candidate: &Candidate<'_>, min: usize, max: usize) -> bool {
    let count = candidate
        .matched()
        .chars()
        .filter(char::is_ascii_digit)
        .count();
    (min..=max).contains(&count)
        && !matches!(candidate.before(), Some(c) if c.is_ascii_digit())
        && !matches!(candidate.after(), Some(c) if c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(text: &str, start: usize, end: usize) -> Candidate<'_> {
        Candidate { text, start, end }
    }

    fn check(text: &str, check: Check) -> bool {
        check.accepts(&candidate(text, 0, text.len()))
    }

    #[test]
    fn luhn_matches_the_published_examples() {
        assert!(luhn("4111111111111111"));
        assert!(luhn("4111 1111 1111 1111"));
        assert!(luhn("79927398713"));
        assert!(!luhn("79927398710"));
        assert!(!luhn(""));
        assert!(!luhn("4111-1111-1111-1112"));
    }

    #[test]
    fn nik_accepts_valid_numbers_and_the_womans_day_offset() {
        // 17-08-1945 in Jakarta, woman (day 17 + 40 = 57).
        assert!(nik("3171015708450001"));
        assert!(nik("3171011708450001"));
        // 29-02-2000 exists; 29-02-1900 does not, and the century is not encoded.
        assert!(nik("3171012902001234"));
        assert!(nik("3201010101800001"));
    }

    #[test]
    fn nik_rejects_an_impossible_birth_date() {
        assert!(!nik("3171013002001234"), "30 February");
        assert!(!nik("3171010002001234"), "day 0");
        assert!(!nik("3171013202001234"), "day 32");
        assert!(!nik("3171010113000001"), "month 13");
    }

    #[test]
    fn nik_rejects_an_out_of_range_province_and_the_wrong_length() {
        assert!(!nik("9971011708450001"), "province 99");
        assert!(!nik("1071011708450001"), "province 10");
        assert!(!nik("317101170845000"), "15 digits");
        assert!(!nik("31710117084500011"), "17 digits");
        assert!(!nik("31710117084500ab"));
    }

    #[test]
    fn nik_ignores_separators_when_the_pattern_allows_them() {
        assert!(nik("31.7101.170845.0001"));
    }

    #[test]
    fn npwp_checks_the_legacy_luhn_digits() {
        assert!(npwp("01.312.166.0-091.000"));
        assert!(npwp("016090524017000"));
        assert!(!npwp("013121661091000"), "a digit in the Luhn body flipped");
        assert!(!npwp("123456789"));
    }

    #[test]
    fn a_sixteen_digit_npwp_is_a_nik_or_a_zero_prefixed_legacy_number() {
        assert!(npwp("3171011708450001"), "a citizen's tax id is a NIK");
        assert!(npwp("0013121660091000"), "zero-prefixed legacy");
        assert!(
            !npwp("9971011708450001"),
            "neither a valid NIK nor zero-prefixed"
        );
    }

    #[test]
    fn iban_passes_mod_97() {
        assert!(iban("GR1601101050000010547023795"));
        assert!(iban("GR16 0110 1050 0000 1054 7023 795"));
        assert!(iban("BE31435411161155"));
        assert!(!iban("GR1601101050000010547023796"));
        assert!(!iban("GR16"), "too short");
    }

    #[test]
    fn mod11_uses_the_documented_weights() {
        // Digits 4 0 7 1 with weights 6 5 4 3 from the right: 4*5 + 0*4 + 7*3 + 1*2 = 43;
        // check digit 1 -> 44, divisible by 11. The same body with another check digit fails.
        assert!(mod11("40711"));
        assert!(!mod11("40712"));
        assert!(!mod11("7"), "a lone check digit has no body");
    }

    #[test]
    fn ipv4_needs_a_parse_and_a_boundary() {
        assert!(check("192.168.1.1", Check::Ipv4));
        assert!(!check("999.168.1.1", Check::Ipv4));
        let text = "1.2.3.4.5";
        assert!(
            !Check::Ipv4.accepts(&candidate(text, 0, 7)),
            "the leading quad of a longer dotted run"
        );
    }

    #[test]
    fn ipv6_parses_full_and_compressed_forms() {
        assert!(check(
            "2001:0db8:0000:0000:0000:ff00:0042:8329",
            Check::Ipv6
        ));
        assert!(check("2001:db8::1", Check::Ipv6));
        assert!(check("fe80::1ff:fe23:4567:890a", Check::Ipv6));
        assert!(
            !check("fe80:1ff:fe23:4567:890a", Check::Ipv6),
            "too few groups"
        );
        assert!(!check("not:an:address", Check::Ipv6));
    }

    #[test]
    fn ipv6_rejects_a_hex_word_that_continues_past_the_match() {
        let text = "a2001:db8::1";
        assert!(!Check::Ipv6.accepts(&candidate(text, 1, text.len())));
    }

    #[test]
    fn phone_and_e164_counts_are_delimited() {
        assert!(check("0812-3456-7890", Check::PhoneId));
        assert!(!check("0812-34567", Check::PhoneId), "9 digits");
        let glued = "1081234567890";
        assert!(!Check::PhoneId.accepts(&candidate(glued, 1, glued.len())));
        assert!(check("+14155552671", Check::E164));
        assert!(!check("+141555", Check::E164), "6 digits");
        assert!(!check("+1415555267123456", Check::E164), "16 digits");
    }

    #[test]
    fn a_validator_from_the_policy_maps_to_its_check() {
        use agents_core::ai_policy::Validator;
        for (validator, expected) in [
            (Validator::None, Check::None),
            (Validator::Luhn, Check::Luhn),
            (Validator::Nik, Check::Nik),
            (Validator::Npwp, Check::Npwp),
            (Validator::Iban, Check::Iban),
            (Validator::Mod11, Check::Mod11),
        ] {
            assert_eq!(Check::from(validator), expected);
        }
    }
}
