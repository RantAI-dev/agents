//! Injectable UTC clock and RFC 3339 3-decimal timestamp formatter.

use chrono::{DateTime, Utc};

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FixedClock(pub DateTime<Utc>);

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

/// Formats an instant as RFC 3339 UTC with exactly three fractional seconds (`2026-11-11T08:30:00.000Z`).
#[must_use]
pub fn format_iso_utc(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Formats an optional instant in the standard wire format.
#[must_use]
pub fn format_iso_utc_opt(t: Option<DateTime<Utc>>) -> Option<String> {
    t.map(format_iso_utc)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn formats_utc_with_three_decimals() {
        let dt = Utc.with_ymd_and_hms(2026, 11, 11, 8, 30, 0).single();
        assert_eq!(
            dt.map(format_iso_utc),
            Some("2026-11-11T08:30:00.000Z".to_owned())
        );
    }
}
