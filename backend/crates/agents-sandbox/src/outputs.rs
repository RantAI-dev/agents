//! Bounded collection of code-run output files from a sandbox output directory.
//!
//! Files are classified once, here, so both backends (Docker mount, CubeSandbox VM)
//! report kept files and skipped files with the same reasons.

use std::path::{Path, PathBuf};

use tokio::fs;

use crate::executor::{MAX_OUTPUT_FILES, MAX_SINGLE_FILE_BYTES, SandboxOutputFile};

/// A file a run produced that was not kept, with the reason why.
#[derive(Debug, Clone)]
pub struct SkippedOutputFile {
    pub filename: String,
    /// Stable snake_case reason: `too_large`, `too_many`, `unsupported_type`, `empty`,
    /// `hidden`, or `unreadable`.
    pub reason: String,
}

/// Output files kept from a run, plus every regular file that was not kept.
#[derive(Debug, Clone, Default)]
pub struct CollectedOutputs {
    pub files: Vec<SandboxOutputFile>,
    pub skipped: Vec<SkippedOutputFile>,
    /// The directory could not be read, so nothing is known about what the run produced.
    pub unlisted: bool,
}

pub(crate) fn detect_output_mime(filename: &str, bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => Some("image/svg+xml"),
        "csv" => Some("text/csv"),
        "json" => Some("application/json"),
        "txt" | "log" | "md" => Some("text/plain"),
        "html" => Some("text/html"),
        _ => None,
    }
}

/// Classifies one produced file: its mime type when kept, or the reason it is skipped.
pub(crate) fn classify_output(filename: &str, bytes: &[u8]) -> Result<&'static str, &'static str> {
    if bytes.is_empty() {
        return Err("empty");
    }
    if bytes.len() > MAX_SINGLE_FILE_BYTES {
        return Err("too_large");
    }
    detect_output_mime(filename, bytes).ok_or("unsupported_type")
}

pub(crate) async fn collect_output_files(out_dir: &Path) -> CollectedOutputs {
    let mut collected = CollectedOutputs::default();
    let Ok(mut entries) = fs::read_dir(out_dir).await else {
        collected.unlisted = true;
        return collected;
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        paths.push(entry.path());
    }
    // Sorted so the cap keeps a deterministic set and skipped reasons are stable.
    paths.sort();
    for path in paths {
        let Ok(meta) = fs::symlink_metadata(&path).await else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let skip = |collected: &mut CollectedOutputs, reason: &str| {
            collected.skipped.push(SkippedOutputFile {
                filename: name.to_owned(),
                reason: reason.to_owned(),
            });
        };
        if name.starts_with('.') {
            skip(&mut collected, "hidden");
            continue;
        }
        let Ok(size) = usize::try_from(meta.len()) else {
            skip(&mut collected, "unreadable");
            continue;
        };
        if size == 0 {
            skip(&mut collected, "empty");
            continue;
        }
        if size > MAX_SINGLE_FILE_BYTES {
            skip(&mut collected, "too_large");
            continue;
        }
        let Ok(bytes) = fs::read(&path).await else {
            skip(&mut collected, "unreadable");
            continue;
        };
        match classify_output(name, &bytes) {
            Err(reason) => skip(&mut collected, reason),
            Ok(mime) => {
                if collected.files.len() >= MAX_OUTPUT_FILES {
                    skip(&mut collected, "too_many");
                } else {
                    collected.files.push(SandboxOutputFile {
                        filename: name.to_owned(),
                        mime_type: mime.to_owned(),
                        bytes,
                    });
                }
            }
        }
    }
    collected
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::collect_output_files;
    use crate::executor::MAX_SINGLE_FILE_BYTES;

    fn write_file(dir: &std::path::Path, name: &str, bytes: &[u8]) {
        let written = std::fs::write(dir.join(name), bytes);
        assert!(written.is_ok(), "write {name}: {:?}", written.err());
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rantai-collect-{tag}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let created = std::fs::create_dir_all(&dir);
        assert!(created.is_ok(), "mkdir {dir:?}: {:?}", created.err());
        dir
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn kept_outputs_are_capped_and_every_skipped_file_says_why() {
        let dir = scratch_dir("mixed");
        let png = b"\x89PNG\r\n\x1a\nrest";
        // Nine valid PNGs: the cap keeps eight.
        for name in [
            "a.png", "v1.png", "v2.png", "v3.png", "v4.png", "v5.png", "v6.png", "v7.png", "v8.png",
        ] {
            write_file(&dir, name, png);
        }
        write_file(&dir, "b.bin", b"not an output type");
        write_file(&dir, "d.png", b"");
        write_file(&dir, ".hidden.png", png);
        let big = vec![0_u8; MAX_SINGLE_FILE_BYTES + 1];
        write_file(&dir, "c.txt", &big);

        let collected = collect_output_files(&dir).await;
        let kept: Vec<&str> = collected
            .files
            .iter()
            .map(|f| f.filename.as_str())
            .collect();
        assert_eq!(
            kept,
            [
                "a.png", "v1.png", "v2.png", "v3.png", "v4.png", "v5.png", "v6.png", "v7.png"
            ],
            "kept: {kept:?}"
        );
        let skipped: Vec<(&str, &str)> = collected
            .skipped
            .iter()
            .map(|s| (s.filename.as_str(), s.reason.as_str()))
            .collect();
        assert!(
            skipped.contains(&("b.bin", "unsupported_type")),
            "skipped: {skipped:?}"
        );
        assert!(
            skipped.contains(&("c.txt", "too_large")),
            "skipped: {skipped:?}"
        );
        assert!(
            skipped.contains(&("d.png", "empty")),
            "skipped: {skipped:?}"
        );
        assert!(
            skipped.contains(&(".hidden.png", "hidden")),
            "skipped: {skipped:?}"
        );
        assert!(
            skipped.contains(&("v8.png", "too_many")),
            "skipped: {skipped:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_ordinary_output_set_keeps_everything_and_skips_nothing() {
        let dir = scratch_dir("clean");
        write_file(&dir, "chart.png", b"\x89PNG\r\n\x1a\nrest");
        write_file(&dir, "notes.txt", b"hello");
        let collected = collect_output_files(&dir).await;
        assert_eq!(collected.files.len(), 2);
        assert!(
            collected.skipped.is_empty(),
            "skipped: {:?}",
            collected.skipped
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
