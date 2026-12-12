//! The shared log of a chat run's frames: one Redis Stream per run, written while the run goes and
//! read by whichever server process a client reconnects to.
//!
//! A deliberately small RESP2 client over `tokio::net::TcpStream`. A frame's sequence number is its
//! stream entry id, so a batch that has to be sent again cannot store a frame twice, and a reader
//! asks Redis for "everything after this frame" with the same command for stored and live frames.

use std::sync::Arc;

use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{Duration, sleep, timeout};

use super::common::{envelope_for, event_name};
use super::run_log::{KEEP_FOR, LogTail};
use super::run_store::RunKey;

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ARRAY_ELEMENTS: usize = 4096;
/// Frames collected before one round trip to Redis.
const BATCH_EVERY: Duration = Duration::from_millis(100);
const MAX_BATCH: usize = 256;
/// A run that says nothing for a while (a long tool call) must not lose the frames it has sent.
const REFRESH_TTL_EVERY: Duration = Duration::from_secs(60);
const RETRY_AFTER: Duration = Duration::from_millis(500);
const READ_COUNT: &str = "512";
/// Below [`IO_TIMEOUT`], so a quiet stream is not mistaken for a dead connection.
const BLOCK_AT_MOST: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreError {
    InvalidUrl,
    Transport,
    Protocol,
    Redis,
    /// The entry is already in the stream.
    Duplicate,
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
            Some(b'-') => Err(if parse_digits(&line).contains("equal or smaller") {
                StoreError::Duplicate
            } else {
                StoreError::Redis
            }),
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
                    .parse::<i64>()
                    .map_err(|_| StoreError::Protocol)?;
                // `*-1` is how a blocking read says it timed out.
                if count <= 0 {
                    return Ok(RespValue::Nil);
                }
                let count = usize::try_from(count).map_err(|_| StoreError::Protocol)?;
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
        encode(&mut out, args);
        self.write(&out).await?;
        self.read_value().await
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        timeout(IO_TIMEOUT, async {
            self.writer.write_all(bytes).await?;
            self.writer.flush().await
        })
        .await
        .map_err(|_| StoreError::Transport)?
        .map_err(|_| StoreError::Transport)
    }
}

fn encode(out: &mut Vec<u8>, args: &[&[u8]]) {
    out.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
    for arg in args {
        out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        out.extend_from_slice(arg);
        out.extend_from_slice(b"\r\n");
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

fn stream_key(key: RunKey) -> String {
    format!("rantai:stream:{}:{}", key.session_id, key.run_id)
}

/// Redis refuses entry id `0-0`, so frame `seq` is entry `seq + 1`.
fn entry_id(seq: u64) -> String {
    format!("{}-0", seq.saturating_add(1))
}

/// Writes one run's frames to Redis in small batches, on a task of its own so that a slow Redis
/// never holds back the answer.
pub(crate) struct StreamPublisher {
    url: Arc<str>,
    key: String,
    conn: Option<RespConn>,
}

impl StreamPublisher {
    pub(crate) fn new(url: Arc<str>, key: RunKey) -> Self {
        Self {
            url,
            key: stream_key(key),
            conn: None,
        }
    }

    /// Runs until the sender is dropped and every frame is stored.
    pub(crate) async fn run(mut self, mut rx: mpsc::UnboundedReceiver<StreamEventEnvelope>) {
        let mut pending: Vec<StreamEventEnvelope> = Vec::new();
        let mut open = true;
        let mut warned = false;
        while open || !pending.is_empty() {
            if pending.is_empty() {
                match timeout(REFRESH_TTL_EVERY, rx.recv()).await {
                    Ok(Some(envelope)) => {
                        let ends = envelope.kind.is_terminal();
                        pending.push(envelope);
                        if !ends {
                            sleep(BATCH_EVERY).await;
                        }
                    }
                    Ok(None) => open = false,
                    Err(_) => {}
                }
            }
            while pending.len() < MAX_BATCH {
                match rx.try_recv() {
                    Ok(envelope) => pending.push(envelope),
                    Err(_) => break,
                }
            }
            if pending.is_empty() && !open {
                break;
            }
            match self.store(&pending).await {
                Ok(()) => pending.clear(),
                Err(error) => {
                    // The connection may hold half a reply; the frames stay for the next attempt.
                    self.conn = None;
                    if !warned {
                        tracing::warn!(?error, "storing chat run frames failed; retrying");
                        warned = true;
                    }
                    sleep(RETRY_AFTER).await;
                }
            }
        }
    }

    /// Stores a batch and refreshes the time to live, in one round trip.
    async fn store(&mut self, frames: &[StreamEventEnvelope]) -> Result<(), StoreError> {
        let mut out = Vec::new();
        for envelope in frames {
            let data = serde_json::to_string(&envelope.kind).map_err(|_| StoreError::Protocol)?;
            encode(
                &mut out,
                &[
                    b"XADD",
                    self.key.as_bytes(),
                    entry_id(envelope.seq).as_bytes(),
                    b"event",
                    event_name(&envelope.kind).as_bytes(),
                    b"data",
                    data.as_bytes(),
                ],
            );
        }
        let ttl = KEEP_FOR.as_secs().to_string();
        encode(&mut out, &[b"EXPIRE", self.key.as_bytes(), ttl.as_bytes()]);
        if self.conn.is_none() {
            self.conn = Some(RespConn::open(&self.url).await?);
        }
        let conn = self.conn.as_mut().ok_or(StoreError::Transport)?;
        conn.write(&out).await?;
        for _ in frames {
            match conn.read_value().await {
                Ok(_) | Err(StoreError::Duplicate) => {}
                Err(error) => return Err(error),
            }
        }
        conn.read_value().await.map(|_| ())
    }
}

/// Reads one run's frames from Redis.
pub(crate) struct StreamReader {
    url: String,
    key: RunKey,
    conn: Option<RespConn>,
}

impl StreamReader {
    pub(crate) async fn open(url: &str, key: RunKey) -> Result<Self, StoreError> {
        Ok(Self {
            url: url.to_owned(),
            key,
            conn: Some(RespConn::open(url).await?),
        })
    }

    async fn command(&mut self, args: &[&[u8]]) -> Result<RespValue, StoreError> {
        let mut conn = match self.conn.take() {
            Some(conn) => conn,
            None => RespConn::open(&self.url).await?,
        };
        let reply = conn.command(args).await?;
        // Kept only after a whole reply, so a broken connection is never read from again.
        self.conn = Some(conn);
        Ok(reply)
    }

    /// The frames after `seq`, waiting up to `wait` for the first of them.
    pub(crate) async fn after(
        &mut self,
        seq: u64,
        wait: Duration,
    ) -> Result<Vec<StreamEventEnvelope>, StoreError> {
        let key = stream_key(self.key);
        let from = entry_id(seq);
        let block = wait.min(BLOCK_AT_MOST).as_millis().to_string();
        let mut args: Vec<&[u8]> = vec![b"XREAD", b"COUNT", READ_COUNT.as_bytes()];
        // `BLOCK 0` would wait forever.
        if !wait.is_zero() {
            args.extend([b"BLOCK".as_slice(), block.as_bytes()]);
        }
        args.extend([b"STREAMS".as_slice(), key.as_bytes(), from.as_bytes()]);
        let RespValue::Array(mut streams) = self.command(&args).await? else {
            return Ok(Vec::new());
        };
        let Some(RespValue::Array(mut stream)) = streams.pop() else {
            return Err(StoreError::Protocol);
        };
        match stream.pop() {
            Some(RespValue::Array(entries)) => self.decode(entries),
            _ => Err(StoreError::Protocol),
        }
    }

    pub(crate) async fn tail(&mut self) -> Result<LogTail, StoreError> {
        let key = stream_key(self.key);
        let reply = self
            .command(&[b"XREVRANGE", key.as_bytes(), b"+", b"-", b"COUNT", b"1"])
            .await?;
        let RespValue::Array(entries) = reply else {
            return Ok(LogTail::Missing);
        };
        Ok(match self.decode(entries)?.last() {
            Some(last) if last.kind.is_terminal() => LogTail::Ended,
            _ => LogTail::Open,
        })
    }

    fn decode(&self, entries: Vec<RespValue>) -> Result<Vec<StreamEventEnvelope>, StoreError> {
        let mut events = Vec::with_capacity(entries.len());
        for entry in entries {
            let RespValue::Array(pair) = entry else {
                return Err(StoreError::Protocol);
            };
            let [id, RespValue::Array(fields)] = pair.as_slice() else {
                return Err(StoreError::Protocol);
            };
            let seq = text_of(id)?
                .split_once('-')
                .and_then(|(ms, _)| ms.parse::<u64>().ok())
                .and_then(|entry| entry.checked_sub(1))
                .ok_or(StoreError::Protocol)?;
            let mut data = None;
            let mut iter = fields.iter();
            while let (Some(name), Some(value)) = (iter.next(), iter.next()) {
                if text_of(name)? == "data" {
                    data = Some(text_of(value)?);
                }
            }
            let kind: StreamEventKind = data
                .and_then(|data| serde_json::from_str(&data).ok())
                .ok_or(StoreError::Protocol)?;
            events.push(envelope_for(self.key.run_id, seq, kind));
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_kernel::RunId;
    use uuid::Uuid;

    /// Publishes `kinds` as one run and returns a reader of it, or `None` without Redis.
    async fn published(kinds: Vec<StreamEventKind>) -> Result<Option<StreamReader>, StoreError> {
        let Ok(url) = std::env::var("REDIS_URL") else {
            assert!(std::env::var("CI").is_err(), "REDIS_URL must be set in CI");
            return Ok(None);
        };
        let key = RunKey {
            session_id: Uuid::now_v7(),
            run_id: RunId::new(),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        for (seq, kind) in (0_u64..).zip(kinds) {
            let _ = tx.send(envelope_for(key.run_id, seq, kind));
        }
        drop(tx);
        StreamPublisher::new(Arc::from(url.as_str()), key)
            .run(rx)
            .await;
        StreamReader::open(&url, key).await.map(Some)
    }

    fn delta(text: &str) -> StreamEventKind {
        StreamEventKind::MessageDelta {
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn retract_and_redact_frames_replay_after_the_deltas_they_affect()
    -> Result<(), StoreError> {
        let Some(mut reader) = published(vec![
            StreamEventKind::RunStarted { prompt_revs: None },
            delta("the full answer"),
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
            StreamEventKind::completed_without_messages(),
        ])
        .await?
        else {
            return Ok(());
        };
        let events = reader.after(0, Duration::ZERO).await?;
        let replayed: Vec<(&str, u64)> = events
            .iter()
            .map(|event| (event_name(&event.kind), event.seq))
            .collect();
        assert_eq!(
            replayed,
            vec![("delta", 1), ("redact", 2), ("retract", 3), ("done", 4)],
            "replay must keep the frames in the order the client first saw them"
        );
        assert!(matches!(
            events.get(1).map(|event| &event.kind),
            Some(StreamEventKind::Redact { start: 4, end: 8, label, slot: 0 }) if label == "EMAIL"
        ));
        assert!(matches!(
            events.get(2).map(|event| &event.kind),
            Some(StreamEventKind::Retract { reason_code, slot: 0 }) if reason_code == "org_policy"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_reader_knows_where_the_log_stands() -> Result<(), StoreError> {
        let Some(mut open) = published(vec![delta("a"), delta("b")]).await? else {
            return Ok(());
        };
        assert_eq!(open.tail().await?, LogTail::Open);
        assert!(
            open.after(1, Duration::from_millis(50)).await?.is_empty(),
            "a wait that times out is an empty answer, not an error"
        );
        let Some(mut ended) = published(vec![
            delta("a"),
            StreamEventKind::completed_without_messages(),
        ])
        .await?
        else {
            return Ok(());
        };
        assert_eq!(ended.tail().await?, LogTail::Ended);
        ended.key.session_id = Uuid::now_v7();
        assert_eq!(ended.tail().await?, LogTail::Missing);
        Ok(())
    }

    #[tokio::test]
    async fn a_batch_sent_again_stores_each_frame_once() -> Result<(), StoreError> {
        let Some(mut reader) = published(vec![delta("a"), delta("b"), delta("c")]).await? else {
            return Ok(());
        };
        let again = reader.after(0, Duration::ZERO).await?;
        let mut publisher = StreamPublisher::new(Arc::from(reader.url.as_str()), reader.key);
        publisher.store(&again).await?;
        assert_eq!(reader.after(0, Duration::ZERO).await?, again);
        Ok(())
    }
}
