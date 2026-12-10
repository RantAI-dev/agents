//! Zero-dependency Redis Streams replay store for cross-pod SSE resume.
//!
//! A deliberately small RESP2 client over `tokio::net::TcpStream` writes each stream frame into
//! `rantai:stream:{run_id}` with `XADD` and a 180s disconnect-grace `EXPIRE`, and replays frames
//! with `XRANGE` filtered by cursor sequence. When no Redis URL is configured the caller falls
//! back transparently to the process-local `InMemoryStreamLog`.

use agents_kernel::RunId;
use agents_runtime::stream::{ReplayError, StreamEventEnvelope, StreamEventKind};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::time::{Duration, timeout};

use super::common::{event_name, replay_stream};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const STREAM_TTL_SECS: &str = "180";
const MAX_ARRAY_ELEMENTS: usize = 4096;

/// One durable frame as stored in Redis: `seq`, `event` and JSON-encoded `data` fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplayFrame {
    pub seq: u64,
    pub event: &'static str,
    pub data: String,
}

impl ReplayFrame {
    pub(crate) fn from_envelope(envelope: &StreamEventEnvelope) -> Self {
        Self {
            seq: envelope.seq,
            event: event_name(&envelope.kind),
            data: serde_json::to_string(&envelope.kind).unwrap_or_else(|_| "{}".to_owned()),
        }
    }
}

/// Frames read back from the replay store, already ordered by sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplayOutcome {
    pub events: Vec<StreamEventEnvelope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreError {
    InvalidUrl,
    InvalidCursor,
    NotFound,
    Transport,
    Protocol,
    Redis,
}

#[derive(Debug)]
enum RespValue {
    Ok,
    Integer,
    Bulk(Option<Vec<u8>>),
    Array(Vec<RespValue>),
    Nil,
}

struct RespConn {
    reader: BufReader<ReadHalf<TcpStream>>,
    writer: WriteHalf<TcpStream>,
}

impl RespConn {
    async fn open(url: &str) -> Result<Self, StoreError> {
        let (host, port, password) = parse_redis_url(url)?;
        let addr = format!("{host}:{port}");
        let stream = timeout(IO_TIMEOUT, TcpStream::connect(&addr))
            .await
            .map_err(|_| StoreError::Transport)?
            .map_err(|_| StoreError::Transport)?;
        let (reader, writer) = tokio::io::split(stream);
        let mut conn = Self {
            reader: BufReader::new(reader),
            writer,
        };
        if let Some(password) = password {
            conn.command(&[b"AUTH", password.as_bytes()]).await?;
        }
        Ok(conn)
    }

    async fn read_line(&mut self) -> Result<Vec<u8>, StoreError> {
        let mut line = Vec::new();
        let read = timeout(IO_TIMEOUT, self.reader.read_until(b'\n', &mut line))
            .await
            .map_err(|_| StoreError::Transport)?
            .map_err(|_| StoreError::Transport)?;
        if read == 0 {
            return Err(StoreError::Transport);
        }
        while matches!(line.last(), Some(b'\n') | Some(b'\r')) {
            line.pop();
        }
        Ok(line)
    }

    async fn read_value(&mut self) -> Result<RespValue, StoreError> {
        let line = self.read_line().await?;
        match line.first() {
            Some(b'+') => Ok(RespValue::Ok),
            Some(b'-') => Err(StoreError::Redis),
            Some(b':') => parse_digits(&line)
                .parse::<i64>()
                .map(|_| RespValue::Integer)
                .map_err(|_| StoreError::Protocol),
            Some(b'$') => {
                let len = parse_digits(&line)
                    .parse::<i64>()
                    .map_err(|_| StoreError::Protocol)?;
                if len < 0 {
                    return Ok(RespValue::Bulk(None));
                }
                let len = usize::try_from(len).map_err(|_| StoreError::Protocol)?;
                let mut buf = vec![0_u8; len.saturating_add(2)];
                timeout(IO_TIMEOUT, self.reader.read_exact(&mut buf))
                    .await
                    .map_err(|_| StoreError::Transport)?
                    .map_err(|_| StoreError::Transport)?;
                let payload = buf.get(..len).ok_or(StoreError::Protocol)?.to_vec();
                Ok(RespValue::Bulk(Some(payload)))
            }
            Some(b'*') => {
                let count = parse_digits(&line)
                    .parse::<usize>()
                    .map_err(|_| StoreError::Protocol)?;
                if count == 0 {
                    return Ok(RespValue::Nil);
                }
                if count > MAX_ARRAY_ELEMENTS {
                    return Err(StoreError::Protocol);
                }
                let mut values = Vec::new();
                for _ in 0..count {
                    // Box::pin breaks the async recursion cycle; RESP arrays are shallow here.
                    values.push(Box::pin(self.read_value()).await?);
                }
                Ok(RespValue::Array(values))
            }
            _ => Err(StoreError::Protocol),
        }
    }

    async fn command(&mut self, args: &[&[u8]]) -> Result<RespValue, StoreError> {
        let mut out = Vec::new();
        out.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
        for arg in args {
            out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            out.extend_from_slice(arg);
            out.extend_from_slice(b"\r\n");
        }
        timeout(IO_TIMEOUT, self.writer.write_all(&out))
            .await
            .map_err(|_| StoreError::Transport)?
            .map_err(|_| StoreError::Transport)?;
        timeout(IO_TIMEOUT, self.writer.flush())
            .await
            .map_err(|_| StoreError::Transport)?
            .map_err(|_| StoreError::Transport)?;
        self.read_value().await
    }
}

fn parse_digits(line: &[u8]) -> &str {
    std::str::from_utf8(line.get(1..).unwrap_or(&[])).unwrap_or("")
}

fn text_of(value: &RespValue) -> Result<String, StoreError> {
    match value {
        RespValue::Bulk(Some(bytes)) => Ok(String::from_utf8_lossy(bytes).into_owned()),
        _ => Err(StoreError::Protocol),
    }
}

fn parse_redis_url(url: &str) -> Result<(String, u16, Option<String>), StoreError> {
    let rest = url.strip_prefix("redis://").ok_or(StoreError::InvalidUrl)?;
    let (auth, authority) = match rest.rsplit_once('@') {
        Some((auth, authority)) => (Some(auth.to_owned()), authority.to_owned()),
        None => (None, rest.to_owned()),
    };
    let authority = authority.split('/').next().unwrap_or(&authority);
    let (host, port) = authority.rsplit_once(':').ok_or(StoreError::InvalidUrl)?;
    if host.is_empty() {
        return Err(StoreError::InvalidUrl);
    }
    let port = port.parse::<u16>().map_err(|_| StoreError::InvalidUrl)?;
    let password = auth.map(|raw| match raw.split_once(':') {
        Some(("", pass)) => pass.to_owned(),
        Some((_, pass)) => pass.to_owned(),
        None => raw,
    });
    Ok((host.to_owned(), port, password))
}

fn parse_cursor(cursor: &str, run_id: &RunId) -> Result<u64, StoreError> {
    let (run, raw_seq) = cursor.rsplit_once(':').ok_or(StoreError::InvalidCursor)?;
    if run != run_id.to_string() {
        return Err(StoreError::InvalidCursor);
    }
    raw_seq
        .parse::<u64>()
        .map_err(|_| StoreError::InvalidCursor)
}

/// Publishes one run's frames into Redis. A `None` URL is a no-op (in-memory fallback mode).
///
/// # Errors
/// Returns a backend error when the Redis endpoint cannot be reached or rejects a command.
pub(crate) async fn publish_frames(
    redis_url: Option<&str>,
    run_id: RunId,
    frames: &[ReplayFrame],
) -> Result<(), StoreError> {
    let Some(url) = redis_url else {
        return Ok(());
    };
    let key = format!("rantai:stream:{run_id}");
    let mut conn = RespConn::open(url).await?;
    for frame in frames {
        let seq = frame.seq.to_string();
        conn.command(&[
            b"XADD",
            key.as_bytes(),
            b"*",
            b"seq",
            seq.as_bytes(),
            b"event",
            frame.event.as_bytes(),
            b"data",
            frame.data.as_bytes(),
        ])
        .await?;
    }
    conn.command(&[b"EXPIRE", key.as_bytes(), STREAM_TTL_SECS.as_bytes()])
        .await?;
    Ok(())
}

/// Replays frames strictly after the exclusive cursor. With no Redis URL the process-local
/// `InMemoryStreamLog` is used; otherwise only Redis is consulted, so a fresh pod needs no
/// in-process history to resume a run.
///
/// # Errors
/// Returns `InvalidCursor` for a malformed or foreign-run cursor, `NotFound` for an unknown
/// in-memory run, and a backend error for transport/protocol failures.
pub(crate) async fn replay_after(
    redis_url: Option<&str>,
    run_id: RunId,
    last_event_id: Option<&str>,
) -> Result<ReplayOutcome, StoreError> {
    let cursor = last_event_id.map_or_else(|| format!("{run_id}:0"), str::to_owned);
    let after_seq = parse_cursor(&cursor, &run_id)?;
    let Some(url) = redis_url else {
        let events = replay_stream(&cursor).map_err(|err| match err {
            ReplayError::MalformedCursor(_) | ReplayError::CursorNotFound(_) => {
                StoreError::InvalidCursor
            }
            ReplayError::UnknownRun(_) => StoreError::NotFound,
        })?;
        return Ok(ReplayOutcome { events });
    };

    let key = format!("rantai:stream:{run_id}");
    let mut conn = RespConn::open(url).await?;
    let reply = conn
        .command(&[b"XRANGE", key.as_bytes(), b"-", b"+"])
        .await?;
    let entries = match reply {
        RespValue::Array(entries) => entries,
        RespValue::Nil => Vec::new(),
        _ => return Err(StoreError::Protocol),
    };
    let mut events = Vec::new();
    for entry in entries {
        let RespValue::Array(pair) = entry else {
            return Err(StoreError::Protocol);
        };
        let mut pair = pair.into_iter();
        let Some(_id) = pair.next() else {
            return Err(StoreError::Protocol);
        };
        let Some(RespValue::Array(fields)) = pair.next() else {
            return Err(StoreError::Protocol);
        };
        let mut seq = None;
        let mut data = None;
        let mut iter = fields.iter();
        while let (Some(name), Some(value)) = (iter.next(), iter.next()) {
            let name = text_of(name)?;
            let value = text_of(value)?;
            match name.as_str() {
                "seq" => seq = value.parse::<u64>().ok(),
                "data" => data = Some(value),
                _ => {}
            }
        }
        let (Some(seq), Some(data)) = (seq, data) else {
            continue;
        };
        if seq <= after_seq {
            continue;
        }
        let Ok(kind) = serde_json::from_str::<StreamEventKind>(&data) else {
            continue;
        };
        events.push(StreamEventEnvelope {
            cursor: format!("{run_id}:{seq}"),
            seq,
            kind,
        });
    }
    Ok(ReplayOutcome { events })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retract_and_redact_frames_replay_after_the_deltas_they_affect() -> Result<(), String> {
        let Ok(url) = std::env::var("REDIS_URL") else {
            assert!(std::env::var("CI").is_err(), "REDIS_URL must be set in CI");
            return Ok(());
        };
        let run = RunId::new();
        let kinds = [
            StreamEventKind::RunStarted { prompt_revs: None },
            StreamEventKind::MessageDelta {
                text: "the full answer".to_owned(),
            },
            StreamEventKind::Redact {
                start: 4,
                end: 8,
                label: "EMAIL".to_owned(),
                slot: 0,
            },
            StreamEventKind::Retract {
                reason_code: "org_policy".to_owned(),
                slot: 0,
            },
            StreamEventKind::RunCompleted,
        ];
        let frames: Vec<ReplayFrame> = kinds
            .iter()
            .enumerate()
            .map(|(seq, kind)| ReplayFrame {
                seq: u64::try_from(seq).unwrap_or(0),
                event: event_name(kind),
                data: serde_json::to_string(kind).unwrap_or_default(),
            })
            .collect();
        publish_frames(Some(&url), run, &frames)
            .await
            .map_err(|err| format!("publish failed: {err:?}"))?;

        let cursor = format!("{run}:0");
        let outcome = replay_after(Some(&url), run, Some(&cursor))
            .await
            .map_err(|err| format!("replay failed: {err:?}"))?;
        let replayed: Vec<(&str, u64)> = outcome
            .events
            .iter()
            .map(|event| (event_name(&event.kind), event.seq))
            .collect();
        assert_eq!(
            replayed,
            vec![("delta", 1), ("redact", 2), ("retract", 3), ("done", 4)],
            "replay must keep the frames in the order the client first saw them"
        );
        assert!(matches!(
            outcome.events.get(1).map(|event| &event.kind),
            Some(StreamEventKind::Redact { start: 4, end: 8, label, slot: 0 }) if label.as_str() == "EMAIL"
        ));
        assert!(matches!(
            outcome.events.get(2).map(|event| &event.kind),
            Some(StreamEventKind::Retract { reason_code, slot: 0 }) if reason_code.as_str() == "org_policy"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn resp2_publish_and_replay_roundtrip() -> Result<(), String> {
        let Some(url) = std::env::var("REDIS_URL").ok() else {
            return Ok(());
        };
        let run = RunId::new();
        let kinds = [
            StreamEventKind::RunStarted { prompt_revs: None },
            StreamEventKind::MessageDelta {
                text: "hello".to_owned(),
            },
            StreamEventKind::RunCompleted,
        ];
        let frames: Vec<ReplayFrame> = kinds
            .iter()
            .enumerate()
            .map(|(seq, kind)| ReplayFrame {
                seq: seq as u64,
                event: event_name(kind),
                data: serde_json::to_string(kind).unwrap_or_default(),
            })
            .collect();
        publish_frames(Some(&url), run, &frames)
            .await
            .map_err(|err| format!("publish failed: {err:?}"))?;
        let cursor = format!("{run}:0");
        let outcome = replay_after(Some(&url), run, Some(&cursor))
            .await
            .map_err(|err| format!("replay failed: {err:?}"))?;
        assert_eq!(outcome.events.len(), 2);
        assert_eq!(outcome.events.first().map(|event| event.seq), Some(1));
        Ok(())
    }
}
