//! Bounded response-body reads.
//!
//! A provider that streams forever must not be able to hold a call open past its deadline, and a
//! success body has no business being unbounded when the caller only needs one JSON document. The
//! read stops at the caller's limit, so the rest of the body is never drained.

/// A body read that ended at the caller's limit, carrying the bytes read so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedBody {
    /// The provider finished inside the limit.
    Complete(Vec<u8>),
    /// The limit was reached before the provider finished; the rest was not read.
    Truncated(Vec<u8>),
}

impl BoundedBody {
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Complete(body) | Self::Truncated(body) => body,
        }
    }

    #[must_use]
    pub fn is_truncated(&self) -> bool {
        matches!(self, Self::Truncated(_))
    }
}

/// Reads at most `limit` bytes from `response`, stopping as soon as the limit is reached.
///
/// # Errors
/// Returns the transport error when the body cannot be read; a short or stalled body is reported as
/// [`BoundedBody::Truncated`] at the limit instead.
pub async fn read_bounded(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<BoundedBody, reqwest::Error> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let room = limit.saturating_sub(body.len());
        if room == 0 {
            return Ok(BoundedBody::Truncated(body));
        }
        let take = chunk.len().min(room);
        body.extend_from_slice(chunk.get(..take).unwrap_or(&[]));
        if take < chunk.len() {
            return Ok(BoundedBody::Truncated(body));
        }
    }
    Ok(BoundedBody::Complete(body))
}
