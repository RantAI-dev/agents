//! Monetary representation.
//!
//! Documented deviation from ISO 4217 minor units: IDR amounts represent **whole rupiah**
//! (matching Midtrans), e.g. `{ "amount": 199000, "currency": "IDR" }` is Rp 199,000.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum Currency {
    Idr,
    Usd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Money {
    pub amount: i64,
    pub currency: Currency,
}

impl Money {
    #[must_use]
    pub const fn idr(whole_rupiah: i64) -> Self {
        Self {
            amount: whole_rupiah,
            currency: Currency::Idr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_whole_rupiah_with_camel_case_wire_shape() -> Result<(), serde_json::Error> {
        let price = Money::idr(199_000);
        let json = serde_json::to_string(&price)?;
        assert_eq!(json, r#"{"amount":199000,"currency":"IDR"}"#);
        let decoded: Money = serde_json::from_str(&json)?;
        assert_eq!(decoded, price);
        Ok(())
    }
}
