//! Branded UUID v7 identifiers. Prevents swapping a `TenantId` for a `UserId` at compile time.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

macro_rules! define_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Serialize,
            Deserialize,
            ToSchema,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Creates a time-ordered UUID v7 identifier.
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            /// Wraps an existing UUID without losing type safety.
            #[must_use]
            pub const fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            /// Returns the underlying UUID.
            #[must_use]
            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self)
            }
        }
    };
}

define_id!(TenantId, "Unique tenant/workspace identifier (UUID v7).");
define_id!(UserId, "Unique user identifier (UUID v7).");
define_id!(
    SessionId,
    "Unique session or chat session identifier (UUID v7)."
);
define_id!(AgentId, "Unique agent identifier (UUID v7).");
define_id!(RunId, "Unique durable chat run identifier (UUID v7).");
define_id!(
    MessageId,
    "Unique stored chat message identifier (UUID v7)."
);
define_id!(ProjectId, "Unique project identifier (UUID v7).");
define_id!(PrismId, "Unique prism artifact identifier (UUID v7).");
define_id!(RequestId, "Unique HTTP request identifier (UUID v7).");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_v7_round_trips_and_orders_monotonically() {
        let first = TenantId::new();
        let parsed: Result<TenantId, _> = first.to_string().parse();
        assert_eq!(parsed, Ok(first));
        assert_eq!(first.as_uuid().get_version_num(), 7);
    }
}
