//! Four-part HTTP deadlines for provider streams.
//!
//! The legacy client applied a single 60s timeout to the whole request, which killed long but
//! healthy generations. These budgets are independent: connection, first token, idle gap between
//! chunks, and the total run.

use std::time::Duration;

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_FIRST_TOKEN_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_INTER_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_OVERALL_RUN_DEADLINE: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamDeadlines {
    /// TCP/TLS connection budget, also applied to the pinned egress client.
    pub connect_timeout: Duration,
    /// Time from sending the request to receiving the first content/tool token.
    pub first_token_timeout: Duration,
    /// Maximum silence between two body chunks; resets on every chunk.
    pub inter_chunk_idle_timeout: Duration,
    /// Absolute budget for the whole attempt, including retries and backoff.
    pub overall_run_deadline: Duration,
}

impl Default for StreamDeadlines {
    fn default() -> Self {
        Self {
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            first_token_timeout: DEFAULT_FIRST_TOKEN_TIMEOUT,
            inter_chunk_idle_timeout: DEFAULT_INTER_CHUNK_IDLE_TIMEOUT,
            overall_run_deadline: DEFAULT_OVERALL_RUN_DEADLINE,
        }
    }
}

impl StreamDeadlines {
    #[must_use]
    pub const fn new(
        connect_timeout: Duration,
        first_token_timeout: Duration,
        inter_chunk_idle_timeout: Duration,
        overall_run_deadline: Duration,
    ) -> Self {
        Self {
            connect_timeout,
            first_token_timeout,
            inter_chunk_idle_timeout,
            overall_run_deadline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_blueprint() {
        let d = StreamDeadlines::default();
        assert_eq!(d.first_token_timeout, Duration::from_secs(120));
        assert_eq!(d.inter_chunk_idle_timeout, Duration::from_secs(30));
        assert_eq!(d.overall_run_deadline, Duration::from_secs(300));
    }
}
