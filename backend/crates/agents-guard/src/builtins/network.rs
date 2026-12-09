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
        // Full form, a `::` in the middle, a trailing `::`, and a leading `::`. The validator parses
        // the candidate with `std::net` and rejects anything that is not an address.
        PatternDef {
            regex: r"(?:[0-9A-Fa-f]{1,4}:){7}[0-9A-Fa-f]{1,4}|(?:[0-9A-Fa-f]{1,4}:){1,6}:[0-9A-Fa-f]{1,4}|(?:[0-9A-Fa-f]{1,4}:){1,7}:|::[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,6}",
            score: 0.6,
            check: Check::Ipv6,
        },
    ],
};
