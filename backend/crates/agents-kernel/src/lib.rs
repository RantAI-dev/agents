//! Leaf kernel types shared across every RantAI Agents v2 crate.
//!
//! Zero I/O, zero database drivers, zero HTTP clients — changes here trigger a workspace rebuild,
//! so keep this crate small and stable.

pub mod api_error;
pub mod clock;
pub mod error_codes;
pub mod ids;
pub mod money;

pub use api_error::{ApiError, FieldError, sent_request_id};
pub use clock::{Clock, FixedClock, SystemClock, format_iso_utc, format_iso_utc_opt};
pub use error_codes::ErrorCode;
pub use ids::{
    AgentId, MessageId, PrismId, ProjectId, RequestId, RunId, SessionId, TenantId, UserId,
};
pub use money::{Currency, Money};
