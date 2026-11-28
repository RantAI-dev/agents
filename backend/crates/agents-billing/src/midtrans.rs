//! Midtrans SHA-512 webhook verification and replay-safe event deduplication.
//!
//! The signature is `SHA512(order_id + status_code + gross_amount + server_key)`
//! and is compared in constant time. Dedup keys contain only `(order_id,
//! transaction_status)` — deliberately no month/billing-period component — so a
//! replay across a month boundary can never double-grant credits.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;
use utoipa::ToSchema;

/// Computes lowercase hex `SHA512(order_id + status_code + gross_amount + server_key)`.
#[must_use]
pub fn compute_midtrans_signature(
    order_id: &str,
    status_code: &str,
    gross_amount: &str,
    server_key: &str,
) -> String {
    let mut hasher = Sha512::new();
    hasher.update(order_id.as_bytes());
    hasher.update(status_code.as_bytes());
    hasher.update(gross_amount.as_bytes());
    hasher.update(server_key.as_bytes());
    hex::encode(hasher.finalize())
}

/// Verifies a Midtrans webhook signature in constant time with respect to its content.
///
/// Hex casing is normalised to lowercase because Midtrans emits lowercase while
/// some proxies uppercase header values. The comparison length is public data.
#[must_use]
pub fn verify_midtrans_signature(
    order_id: &str,
    status_code: &str,
    gross_amount: &str,
    server_key: &str,
    received_sig_hex: &str,
) -> bool {
    if server_key.trim().is_empty() || received_sig_hex.trim().is_empty() {
        return false;
    }
    let expected = compute_midtrans_signature(order_id, status_code, gross_amount, server_key);
    let received = received_sig_hex.to_ascii_lowercase();
    bool::from(expected.as_bytes().ct_eq(received.as_bytes()))
}

/// Normalizes Midtrans statuses so card `capture` (with `accept`) and `settlement` collapse into
/// one idempotent terminal `"settled"` key, preventing double top-up credit grants.
#[must_use]
pub fn normalize_midtrans_status(transaction_status: &str, fraud_status: Option<&str>) -> String {
    let status = transaction_status.trim().to_ascii_lowercase();
    if status == "settlement"
        || (status == "capture"
            && fraud_status.is_none_or(|f| f.trim().eq_ignore_ascii_case("accept")))
    {
        "settled".to_owned()
    } else {
        status
    }
}

/// Idempotency key for one Midtrans notification. Contains no time component.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookEventKey {
    pub order_id: String,
    pub transaction_status: String,
}

impl WebhookEventKey {
    #[must_use]
    pub fn new(order_id: impl Into<String>, transaction_status: impl Into<String>) -> Self {
        let status = transaction_status.into();
        Self {
            order_id: order_id.into(),
            transaction_status: normalize_midtrans_status(&status, None),
        }
    }

    #[must_use]
    pub fn with_fraud_status(
        order_id: impl Into<String>,
        transaction_status: &str,
        fraud_status: Option<&str>,
    ) -> Self {
        Self {
            order_id: order_id.into(),
            transaction_status: normalize_midtrans_status(transaction_status, fraud_status),
        }
    }
}

/// In-memory replay guard; the production adapter persists the same key with a
/// unique constraint in Postgres.
#[derive(Debug, Default)]
pub struct WebhookDeduplicator {
    seen: HashSet<WebhookEventKey>,
}

impl WebhookDeduplicator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an event. Returns `true` only for the first delivery.
    pub fn register(&mut self, key: WebhookEventKey) -> bool {
        self.seen.insert(key)
    }

    /// Same as [`Self::register`], but makes explicit that the observation time
    /// is not part of the key: replays across month boundaries stay deduplicated.
    pub fn register_with_time(
        &mut self,
        key: WebhookEventKey,
        _observed_at: DateTime<Utc>,
    ) -> bool {
        self.register(key)
    }

    #[must_use]
    pub fn is_duplicate(&self, key: &WebhookEventKey) -> bool {
        self.seen.contains(key)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER_KEY: &str = "SB-Mid-server-test-key";
    const ORDER_ID: &str = "order-2026-11-0001";
    const SIGNATURE: &str = "5aec05ae0131848c1d19673680fb4759c4cbcab0514466ec5a86acab459090953fad9b109c308126e66e06af67c0f12004635f2085452edbd781fb59557ee5ab";

    fn ts(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .map(|parsed| parsed.with_timezone(&Utc))
            .unwrap_or(DateTime::UNIX_EPOCH)
    }

    #[test]
    fn known_answer_signature_matches() {
        assert!(verify_midtrans_signature(
            ORDER_ID, "200", "199000", SERVER_KEY, SIGNATURE
        ));
        // Hex casing is irrelevant but content is not.
        assert!(verify_midtrans_signature(
            ORDER_ID,
            "200",
            "199000",
            SERVER_KEY,
            &SIGNATURE.to_ascii_uppercase()
        ));
    }

    #[test]
    fn one_character_tamper_is_rejected() {
        let tampered_signature = "5aec05ae0131848c1d19673680fb4759c4cbcab0514466ec5a86acab459090953fad9b109c308126e66e06af67c0f12004635f2085452edbd781fb59557ee5ac";
        assert!(!verify_midtrans_signature(
            ORDER_ID,
            "200",
            "199000",
            SERVER_KEY,
            tampered_signature
        ));
        assert!(!verify_midtrans_signature(
            "order-2026-11-0002",
            "200",
            "199000",
            SERVER_KEY,
            SIGNATURE
        ));
        assert!(!verify_midtrans_signature(
            ORDER_ID, "200", "199001", SERVER_KEY, SIGNATURE
        ));
        assert!(!verify_midtrans_signature(
            ORDER_ID, "201", "199000", SERVER_KEY, SIGNATURE
        ));
        assert!(!verify_midtrans_signature(
            ORDER_ID,
            "200",
            "199000",
            "SB-Mid-server-other",
            SIGNATURE
        ));
    }

    #[test]
    fn duplicate_replay_across_month_boundary_is_idempotent() {
        let mut dedup = WebhookDeduplicator::new();
        let key = WebhookEventKey::new(ORDER_ID, "settlement");

        assert!(dedup.is_empty());
        assert!(dedup.register_with_time(key.clone(), ts("2026-11-30T23:59:59Z")));
        assert!(!dedup.register_with_time(key.clone(), ts("2026-12-01T00:00:01Z")));
        assert!(!dedup.register_with_time(key.clone(), ts("2027-01-01T00:00:01Z")));
        assert!(dedup.is_duplicate(&key));
        assert_eq!(dedup.len(), 1);

        // Card capture followed by settlement MUST collapse into one terminal settled key (no double-grant).
        let captured = WebhookEventKey::with_fraud_status(ORDER_ID, "capture", Some("accept"));
        assert!(!dedup.register_with_time(captured, ts("2026-12-01T12:00:00Z")));
        assert_eq!(dedup.len(), 1);

        // Refund is a distinct lifecycle event for the same order.
        let refunded = WebhookEventKey::new(ORDER_ID, "refund");
        assert!(dedup.register_with_time(refunded, ts("2026-12-02T12:00:00Z")));
        assert_eq!(dedup.len(), 2);

        // Empty server key is always rejected.
        assert!(!verify_midtrans_signature(
            ORDER_ID, "200", "199000", "", SIGNATURE
        ));

        // A different order is also distinct.
        assert!(dedup.register(WebhookEventKey::new("order-2026-12-0002", "settlement")));
        assert_eq!(dedup.len(), 3);
    }
}
