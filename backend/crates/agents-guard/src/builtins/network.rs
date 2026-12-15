//! IP addresses. The regexes find candidates; `std::net` decides whether a candidate is an address,
//! which is why the IPv6 spelling does not need to be re-implemented as a pattern.

use super::{PatternDef, RecognizerDef};
use crate::validators::Check;

pub(crate) const IP_ADDRESS: RecognizerDef = RecognizerDef {
    entity: "IP_ADDRESS",
    slug: "ip_address",
    context: &["ip", "alamat ip", "ip address", "ipv4", "ipv6"],
    patterns: &[
        PatternDef {
            regex: r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b",
            score: 0.6,
            check: Check::Ipv4,
        },
        // Full form, any `::` compression (leading, middle or trailing), greedily matching every
        // hextet so `2001:db8::1:2` is one candidate rather than a prefix. The validator parses it
        // with `std::net` and rejects anything that is not an address.
        PatternDef {
            regex: r"(?:(?:[0-9A-Fa-f]{1,4}:){1,7}:?|::)(?:[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,7})?",
            score: 0.6,
            check: Check::Ipv6,
        },
    ],
};
