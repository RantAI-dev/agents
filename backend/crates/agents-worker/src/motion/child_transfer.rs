//! Supervisor-side framing for the Motion child's allowlisted stdout output transfer (§7.6).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agents_sandbox::motion_transfer::{
    MOTION_TRANSFER_MAX_LINE, MOTION_TRANSFER_PREFIX, OutputKind, TransferEntry,
    create_output_entry, parse_manifest_line,
};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};

pub(super) async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Option<String>, &'static str> {
    let mut out = Vec::new();
    loop {
        let (chunk_len, newline, over) = {
            let buf = reader.fill_buf().await.map_err(|_| "verify_failed")?;
            if buf.is_empty() {
                return if out.is_empty() {
                    Ok(None)
                } else {
                    Err("verify_failed")
                };
            }
            let newline = buf.iter().position(|byte| *byte == b'\n');
            let take = newline.map_or(buf.len(), |index| index.saturating_add(1));
            let over = out.len().saturating_add(take) > max;
            if !over {
                out.extend_from_slice(buf.get(..take).ok_or("verify_failed")?);
            }
            (take, newline.is_some(), over)
        };
        if over {
            return Err("verify_failed");
        }
        reader.consume(chunk_len);
        if newline {
            return String::from_utf8(out)
                .map(Some)
                .map_err(|_| "verify_failed");
        }
    }
}

pub(super) async fn stream_transfer_entries<R: AsyncRead + Unpin>(
    reader: &mut R,
    out_dir: &Path,
    entries: Vec<TransferEntry>,
) -> Result<(), &'static str> {
    for entry in entries {
        let created = create_output_entry(out_dir, &entry)?;
        let Some(std_file) = created else {
            continue;
        };
        let mut file = tokio::fs::File::from_std(std_file);
        let mut remaining = entry.size;
        let mut buffer = [0_u8; 64 * 1024];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
            let chunk = buffer.get_mut(..want).ok_or("verify_failed")?;
            reader
                .read_exact(chunk)
                .await
                .map_err(|_| "verify_failed")?;
            file.write_all(chunk).await.map_err(|_| "verify_failed")?;
            remaining -= u64::try_from(want).unwrap_or(0);
        }
        file.flush().await.map_err(|_| "verify_failed")?;
    }
    Ok(())
}

pub(super) async fn stream_docker_output(
    stdout: tokio::process::ChildStdout,
    out_dir: PathBuf,
    expected: BTreeMap<String, OutputKind>,
) -> Result<(), &'static str> {
    let mut reader = BufReader::new(stdout);
    loop {
        let Some(line) = read_bounded_line(&mut reader, MOTION_TRANSFER_MAX_LINE).await? else {
            return Err("missing_manifest");
        };
        if line.starts_with(MOTION_TRANSFER_PREFIX) {
            let entries = parse_manifest_line(&line, &expected)?;
            return stream_transfer_entries(&mut reader, &out_dir, entries).await;
        }
        if !line.trim().is_empty() && !line.starts_with("progress ") {
            return Err("verify_failed");
        }
    }
}

pub(super) async fn settle_transfer(
    expect_transfer: bool,
    transfer_done: bool,
    transfer_ok: bool,
    transfer_failed: bool,
    transfer_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Result<(), &'static str>>,
    transfer_task: Option<tokio::task::JoinHandle<()>>,
) -> (bool, bool) {
    let mut ok = transfer_ok;
    let mut failed = transfer_failed;
    if expect_transfer && !transfer_done {
        match tokio::time::timeout(Duration::from_secs(10), transfer_rx.recv()).await {
            Ok(Some(Ok(()))) => ok = true,
            Ok(Some(Err("missing_manifest"))) | Ok(None) | Err(_) => failed = true,
            Ok(Some(Err(_))) => failed = true,
        }
    }
    if let Some(task) = transfer_task {
        if failed || !ok {
            task.abort();
        }
        let _ = task.await;
    }
    (ok, failed)
}
