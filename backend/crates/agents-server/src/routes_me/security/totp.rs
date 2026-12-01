//! RFC 6238 TOTP primitives: minimal base32 plus HMAC-SHA1 over a 30-second step.
//!
//! SHA-1 is implemented here rather than pulling in a crate for one 40-line hash: the workspace
//! deliberately keeps its dependency surface small, and the unit tests at the bottom pin the
//! RFC 6238 test vectors so a wrong implementation cannot pass.
//!
//! [`code_for_base32`] is public because the enrollment UI and the integration tests both need to
//! compute the code the user's authenticator would show for the seed they were just given.

use chrono::{DateTime, Utc};

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const STEP_SECONDS: u64 = 30;
const DIGITS: u32 = 6;

/// Encodes bytes as unpadded uppercase base32 (20 bytes -> 32 characters).
#[must_use]
pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(8) / 5 + 1);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = ((buffer >> bits) & 0x1f) as usize;
            if let Some(ch) = ALPHABET.get(index) {
                out.push(char::from(*ch));
            }
        }
    }
    if bits > 0 {
        let index = ((buffer << (5 - bits)) & 0x1f) as usize;
        if let Some(ch) = ALPHABET.get(index) {
            out.push(char::from(*ch));
        }
    }
    out
}

/// Decodes base32, tolerating lowercase, spaces, and `=` padding. `None` on any other byte.
#[must_use]
pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len().saturating_mul(5) / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.chars() {
        if ch == '=' || ch.is_whitespace() {
            continue;
        }
        let upper = ch.to_ascii_uppercase();
        let value = ALPHABET.iter().position(|c| char::from(*c) == upper)?;
        buffer = (buffer << 5) | u32::try_from(value).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// SHA-1 of `data` (FIPS 180-1). Used only inside HMAC for TOTP.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks(64) {
        let mut words: Vec<u32> = chunk
            .chunks(4)
            .map(|word| {
                word.iter()
                    .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte))
            })
            .collect();
        while words.len() < 80 {
            let len = words.len();
            let a = words.get(len.saturating_sub(3)).copied().unwrap_or(0);
            let b = words.get(len.saturating_sub(8)).copied().unwrap_or(0);
            let c = words.get(len.saturating_sub(14)).copied().unwrap_or(0);
            let d = words.get(len.saturating_sub(16)).copied().unwrap_or(0);
            words.push((a ^ b ^ c ^ d).rotate_left(1));
        }
        let mut h0 = state.first().copied().unwrap_or(0);
        let mut h1 = state.get(1).copied().unwrap_or(0);
        let mut h2 = state.get(2).copied().unwrap_or(0);
        let mut h3 = state.get(3).copied().unwrap_or(0);
        let mut h4 = state.get(4).copied().unwrap_or(0);
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((h1 & h2) | (!h1 & h3), 0x5A82_7999),
                20..=39 => (h1 ^ h2 ^ h3, 0x6ED9_EBA1),
                40..=59 => ((h1 & h2) | (h1 & h3) | (h2 & h3), 0x8F1B_BCDC),
                _ => (h1 ^ h2 ^ h3, 0xCA62_C1D6),
            };
            let temp = h0
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(h4)
                .wrapping_add(k)
                .wrapping_add(*word);
            h4 = h3;
            h3 = h2;
            h2 = h1.rotate_left(30);
            h1 = h0;
            h0 = temp;
        }
        let [s0, s1, s2, s3, s4] = state;
        state = [
            s0.wrapping_add(h0),
            s1.wrapping_add(h1),
            s2.wrapping_add(h2),
            s3.wrapping_add(h3),
            s4.wrapping_add(h4),
        ];
    }

    let mut out = [0u8; 20];
    for (slot, value) in out.chunks_mut(4).zip(state.iter()) {
        for (byte, part) in slot.iter_mut().zip(value.to_be_bytes().iter()) {
            *byte = *part;
        }
    }
    out
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    let key_bytes: Vec<u8> = if key.len() > 64 {
        sha1(key).to_vec()
    } else {
        key.to_vec()
    };
    for (slot, byte) in block.iter_mut().zip(key_bytes.iter()) {
        *slot = *byte;
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend(block.iter().map(|byte| byte ^ 0x36));
    inner.extend_from_slice(message);
    let inner_hash = sha1(&inner);
    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend(block.iter().map(|byte| byte ^ 0x5c));
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

/// The 6-digit code for `unix_seconds`. Deterministic, so tests can compute the expected code.
#[must_use]
pub fn code_at(secret: &[u8], unix_seconds: u64) -> String {
    let counter = unix_seconds / STEP_SECONDS;
    let digest = hmac_sha1(secret, &counter.to_be_bytes());
    let offset = usize::from(digest.get(19).copied().unwrap_or(0) & 0x0f);
    let bytes = digest.get(offset..offset.saturating_add(4));
    let binary = bytes.map_or(0u32, |slice| {
        slice
            .iter()
            .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte))
            & 0x7fff_ffff
    });
    format!(
        "{:0width$}",
        binary % 10u32.pow(DIGITS),
        width = DIGITS as usize
    )
}

/// Computes the code for a base32 seed, for clients and tests that hold the enrollment secret.
#[must_use]
pub fn code_for_base32(secret_base32: &str, unix_seconds: u64) -> Option<String> {
    base32_decode(secret_base32).map(|secret| code_at(&secret, unix_seconds))
}

/// Accepts exactly one 6-digit code within `±1` step, so a code sent just before the boundary
/// still verifies without widening the window further.
#[must_use]
pub fn verify(secret: &[u8], candidate: &str, now: DateTime<Utc>) -> bool {
    let candidate = candidate.trim();
    if candidate.len() != DIGITS as usize || !candidate.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    let seconds = u64::try_from(now.timestamp()).unwrap_or(0);
    [-1i64, 0, 1].iter().any(|offset| {
        let shifted = if *offset < 0 {
            seconds.saturating_sub(STEP_SECONDS)
        } else {
            seconds.saturating_add((*offset as u64) * STEP_SECONDS)
        };
        let expected = code_at(secret, shifted);
        // Constant-time compare: never branch on individual digits of a live credential.
        expected
            .bytes()
            .zip(candidate.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    })
}
#[cfg(test)]
mod tests {
    use super::{base32_decode, base32_encode, code_at};

    #[test]
    fn base32_round_trips_rfc4648_vectors() {
        assert_eq!(
            base32_encode(b"12345678901234567890"),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
        assert_eq!(
            base32_decode("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"),
            Some(b"12345678901234567890".to_vec())
        );
        // Lowercase, spaces and padding are accepted; anything else is rejected.
        assert!(base32_decode("gezd gnbv gy3t qojq gezd gnbv gy3t qojq==").is_some());
        assert_eq!(base32_decode("GEZD1NBV"), None);
    }

    #[test]
    fn totp_matches_rfc6238_sha1_vectors() {
        // RFC 6238 appendix B, SHA-1 seed, truncated to the 6 digits this product uses.
        let secret = b"12345678901234567890";
        assert_eq!(code_at(secret, 59), "287082");
        assert_eq!(code_at(secret, 1_111_111_109), "081804");
        assert_eq!(code_at(secret, 1_234_567_890), "005924");
    }
}
