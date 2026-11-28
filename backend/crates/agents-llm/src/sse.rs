//! Hardened incremental Server-Sent Events parser with bounded buffer/event caps.
//!
//! Harvested from v1 `agents-llm/src/sse.rs` and upgraded with strict byte caps so an upstream
//! provider sending an unbounded line without newlines cannot exhaust server memory.

use thiserror::Error;

pub const DEFAULT_MAX_BUFFER_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_MAX_EVENT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SseError {
    #[error("sse line buffer exceeded limit")]
    BufferLimitExceeded,
    #[error("sse event payload exceeded limit")]
    EventLimitExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Data(String),
    Done,
}

#[derive(Debug)]
pub struct SseParser {
    buffer: Vec<u8>,
    start: usize,
    data: String,
    has_data: bool,
    max_buffer_bytes: usize,
    max_event_bytes: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::with_limits(DEFAULT_MAX_BUFFER_BYTES, DEFAULT_MAX_EVENT_BYTES)
    }
}

impl SseParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn with_limits(max_buffer_bytes: usize, max_event_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            start: 0,
            data: String::new(),
            has_data: false,
            max_buffer_bytes,
            max_event_bytes,
        }
    }

    /// Feeds bytes in any chunking and returns completed events.
    ///
    /// # Errors
    /// Returns `SseError` if buffered bytes or an assembled event exceeds configured caps.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>, SseError> {
        let unread = self.buffer.len().saturating_sub(self.start);
        if unread.saturating_add(bytes.len()) > self.max_buffer_bytes {
            return Err(SseError::BufferLimitExceeded);
        }
        let mut events = Vec::new();
        self.buffer.extend_from_slice(bytes);
        while let Some(offset) = self
            .buffer
            .get(self.start..)
            .unwrap_or(&[])
            .iter()
            .position(|b| *b == b'\n')
        {
            let end = self.start + offset;
            let line = self.buffer.get(self.start..end).unwrap_or(&[]).to_vec();
            self.start = end + 1;
            self.handle_line(&line, &mut events)?;
        }
        self.compact();
        Ok(events)
    }

    /// Flushes any trailing line when the upstream stream ends.
    ///
    /// # Errors
    /// Returns `SseError` if the final event exceeds the configured cap.
    pub fn finish(&mut self) -> Result<Vec<SseEvent>, SseError> {
        let mut events = Vec::new();
        if self.start < self.buffer.len() {
            let line = self.buffer.get(self.start..).unwrap_or(&[]).to_vec();
            self.start = self.buffer.len();
            self.handle_line(&line, &mut events)?;
        }
        self.dispatch(&mut events);
        self.compact();
        Ok(events)
    }

    fn handle_line(&mut self, raw: &[u8], events: &mut Vec<SseEvent>) -> Result<(), SseError> {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.is_empty() {
            self.dispatch(events);
            return Ok(());
        }
        if line.first() == Some(&b':') {
            return Ok(());
        }
        let Some(index) = line.iter().position(|b| *b == b':') else {
            return Ok(());
        };
        let field = line.get(..index).unwrap_or(&[]);
        let mut value = line.get(index + 1..).unwrap_or(&[]);
        if value.first() == Some(&b' ') {
            value = value.get(1..).unwrap_or(&[]);
        }
        if field == b"data" {
            let decoded = String::from_utf8_lossy(value);
            if self
                .data
                .len()
                .saturating_add(decoded.len())
                .saturating_add(1)
                > self.max_event_bytes
            {
                return Err(SseError::EventLimitExceeded);
            }
            self.data.push_str(&decoded);
            self.data.push('\n');
            self.has_data = true;
        }
        Ok(())
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) {
        if !self.has_data {
            return;
        }
        let payload = self
            .data
            .strip_suffix('\n')
            .unwrap_or(&self.data)
            .to_owned();
        self.data.clear();
        self.has_data = false;
        if payload == "[DONE]" {
            events.push(SseEvent::Done);
        } else {
            events.push(SseEvent::Data(payload));
        }
    }

    fn compact(&mut self) {
        if self.start == self.buffer.len() {
            self.buffer.clear();
            self.start = 0;
        } else if self.start > 64 * 1024 {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_utf8_and_done_sentinel() -> Result<(), SseError> {
        let payload = "data: {\"a\":\"\u{00e9}\"}\n\ndata: [DONE]\n\n";
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        for b in payload.as_bytes() {
            events.extend(parser.push(&[*b])?);
        }
        assert_eq!(
            events,
            vec![SseEvent::Data(r#"{"a":"é"}"#.to_owned()), SseEvent::Done]
        );
        Ok(())
    }

    #[test]
    fn rejects_unbounded_frames_and_events() {
        let mut small_buf = SseParser::with_limits(16, 64);
        assert_eq!(
            small_buf.push(b"data: 0123456789abcdef"),
            Err(SseError::BufferLimitExceeded)
        );

        let mut small_evt = SseParser::with_limits(256, 8);
        assert_eq!(
            small_evt.push(b"data: 0123456789\n\n"),
            Err(SseError::EventLimitExceeded)
        );
    }
}
