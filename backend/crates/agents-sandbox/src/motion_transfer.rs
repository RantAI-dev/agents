//! Bounded, allowlisted stdout transfer for the Motion render child (§7.6).
//!
//! Production containers write to a private size-limited `/out` tmpfs. The supervisor never
//! bind-mounts that directory; after the child finishes it streams only the expected entries over
//! stdout, which the supervisor validates and writes into its fresh private output directory.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write as _};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::motion_boundary::MOTION_OUTPUT_QUOTA_BYTES;

/// Prefix of the single manifest line the child emits before output bytes.
pub const MOTION_TRANSFER_PREFIX: &str = "motion-output-v1 ";
/// Upper bound for one manifest or progress line read from the child.
pub const MOTION_TRANSFER_MAX_LINE: usize = 64 * 1024;

/// Whether a transferred entry is a regular file or a private directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// Regular file with a positive bounded size.
    File,
    /// Empty directory.
    Dir,
}

/// One validated manifest entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferEntry {
    /// Safe relative output name.
    pub name: String,
    /// File size, or zero for a directory.
    pub size: u64,
    /// Entry kind.
    pub kind: OutputKind,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    entries: Vec<RawEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    name: String,
    size: u64,
    kind: OutputKind,
}

/// Builds the manifest line emitted by the child for `entries`.
///
/// # Errors
/// Returns `verify_failed` when the manifest cannot be serialized or exceeds the line bound.
pub fn encode_manifest(entries: &[TransferEntry]) -> Result<String, &'static str> {
    let raw = RawManifest {
        entries: entries
            .iter()
            .map(|entry| RawEntry {
                name: entry.name.clone(),
                size: entry.size,
                kind: entry.kind,
            })
            .collect(),
    };
    let json = serde_json::to_string(&raw).map_err(|_| "verify_failed")?;
    let line = format!("{MOTION_TRANSFER_PREFIX}{json}");
    if line.len() > MOTION_TRANSFER_MAX_LINE {
        return Err("verify_failed");
    }
    Ok(line)
}

fn safe_relative_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
}

/// Validates one manifest line against the exact expected output map.
///
/// # Errors
/// Returns `verify_failed` for malformed, unknown, missing, duplicated, oversized or over-quota
/// entries. An entry list of several individually legal files whose aggregate exceeds the cap is
/// rejected before any file bytes are read.
pub fn parse_manifest_line(
    line: &str,
    expected: &BTreeMap<String, OutputKind>,
) -> Result<Vec<TransferEntry>, &'static str> {
    if line.len() > MOTION_TRANSFER_MAX_LINE {
        return Err("verify_failed");
    }
    let json = line
        .trim_end_matches(['\r', '\n'])
        .strip_prefix(MOTION_TRANSFER_PREFIX)
        .ok_or("verify_failed")?;
    let raw: RawManifest = serde_json::from_str(json).map_err(|_| "verify_failed")?;
    if raw.entries.len() != expected.len() {
        return Err("verify_failed");
    }
    let mut seen = BTreeMap::new();
    let mut entries = Vec::with_capacity(raw.entries.len());
    let mut total: u64 = 0;
    for entry in raw.entries {
        if !safe_relative_name(&entry.name) {
            return Err("verify_failed");
        }
        let Some(expected_kind) = expected.get(&entry.name) else {
            return Err("verify_failed");
        };
        if *expected_kind != entry.kind || seen.insert(entry.name.clone(), ()).is_some() {
            return Err("verify_failed");
        }
        match entry.kind {
            OutputKind::File => {
                if entry.size == 0 || entry.size > MOTION_OUTPUT_QUOTA_BYTES {
                    return Err("verify_failed");
                }
                total = total.checked_add(entry.size).ok_or("verify_failed")?;
                if total > MOTION_OUTPUT_QUOTA_BYTES {
                    return Err("verify_failed");
                }
            }
            OutputKind::Dir => {
                if entry.size != 0 {
                    return Err("verify_failed");
                }
            }
        }
        entries.push(TransferEntry {
            name: entry.name,
            size: entry.size,
            kind: entry.kind,
        });
    }
    if seen.len() != expected.len() {
        return Err("verify_failed");
    }
    Ok(entries)
}

#[cfg(unix)]
fn ensure_private_dir(path: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err("verify_failed");
            }
            if meta.permissions().mode() & 0o777 != 0o700 {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                    .map_err(|_| "verify_failed")?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder.create(path).map_err(|_| "verify_failed")?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "verify_failed")?;
            Ok(())
        }
        Err(_) => Err("verify_failed"),
    }
}

#[cfg(not(unix))]
fn ensure_private_dir(path: &Path) -> Result<(), &'static str> {
    if path.exists() {
        if path.is_dir() {
            Ok(())
        } else {
            Err("verify_failed")
        }
    } else {
        std::fs::create_dir(path).map_err(|_| "verify_failed")
    }
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> Result<File, &'static str> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.open(path).map_err(|_| "verify_failed")
}

#[cfg(not(unix))]
fn create_private_file(path: &Path) -> Result<File, &'static str> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "verify_failed")
}

/// Creates one destination entry inside the fresh private host output directory.
///
/// The name is expected to be in the already-validated manifest, but is checked again so this
/// helper is safe on its own. Returns `None` for a directory.
///
/// # Errors
/// Returns `verify_failed` for an unsafe name, existing entry or filesystem failure.
pub fn create_output_entry(
    out_dir: &Path,
    entry: &TransferEntry,
) -> Result<Option<File>, &'static str> {
    if !safe_relative_name(&entry.name) {
        return Err("verify_failed");
    }
    let mut current = out_dir.to_path_buf();
    ensure_private_dir(&current)?;
    let parts: Vec<&str> = entry.name.split('/').collect();
    let (file_name, parents) = parts.split_last().ok_or("verify_failed")?;
    for part in parents {
        current.push(part);
        ensure_private_dir(&current)?;
    }
    match entry.kind {
        OutputKind::Dir => {
            current.push(file_name);
            ensure_private_dir(&current)?;
            Ok(None)
        }
        OutputKind::File => {
            current.push(file_name);
            if std::fs::symlink_metadata(&current).is_ok() {
                return Err("verify_failed");
            }
            create_private_file(&current).map(Some)
        }
    }
}

/// Copies exactly `size` bytes from a synchronous reader into a created output file.
///
/// # Errors
/// Returns `verify_failed` on short reads or write failures.
pub fn copy_exact_sync<R: Read>(
    reader: &mut R,
    file: &mut File,
    size: u64,
) -> Result<(), &'static str> {
    let mut remaining = size;
    let mut buffer = [0_u8; 64 * 1024];
    while remaining > 0 {
        let want = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        let chunk = buffer.get_mut(..want).ok_or("verify_failed")?;
        reader.read_exact(chunk).map_err(|_| "verify_failed")?;
        file.write_all(chunk).map_err(|_| "verify_failed")?;
        remaining -= u64::try_from(want).unwrap_or(0);
    }
    file.sync_all().map_err(|_| "verify_failed")
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions validate fixed manifest fixtures"
    )]
    use super::*;
    use std::collections::BTreeMap;

    fn expected_prepare() -> BTreeMap<String, OutputKind> {
        BTreeMap::from([
            ("poster.png".to_owned(), OutputKind::File),
            ("stills".to_owned(), OutputKind::Dir),
        ])
    }

    #[test]
    fn manifest_accepts_exact_small_transfer_and_short_burst_fails_before_bytes() {
        let expected = expected_prepare();
        let small = vec![
            TransferEntry {
                name: "stills".to_owned(),
                size: 0,
                kind: OutputKind::Dir,
            },
            TransferEntry {
                name: "poster.png".to_owned(),
                size: 12,
                kind: OutputKind::File,
            },
        ];
        let line = encode_manifest(&small).expect("encode");
        assert_eq!(
            parse_manifest_line(&line, &expected).expect("valid small transfer"),
            small
        );

        let staged = vec![
            TransferEntry {
                name: "poster.png".to_owned(),
                size: 1_073_741_824,
                kind: OutputKind::File,
            },
            TransferEntry {
                name: "stills".to_owned(),
                size: 0,
                kind: OutputKind::Dir,
            },
            TransferEntry {
                name: "stills/part-a.bin".to_owned(),
                size: 1_073_741_824,
                kind: OutputKind::File,
            },
            TransferEntry {
                name: "stills/part-b.bin".to_owned(),
                size: 1_073_741_824,
                kind: OutputKind::File,
            },
        ];
        let mut expected_burst = expected.clone();
        expected_burst.insert("stills/part-a.bin".to_owned(), OutputKind::File);
        expected_burst.insert("stills/part-b.bin".to_owned(), OutputKind::File);
        let line = encode_manifest(&staged).expect("encode");
        assert_eq!(
            parse_manifest_line(&line, &expected_burst),
            Err("verify_failed")
        );
    }

    #[test]
    fn manifest_rejects_wrong_name_duplicate_traversal_and_bad_size() {
        let expected = expected_prepare();
        let wrong_index = encode_manifest(&[
            TransferEntry {
                name: "stills".to_owned(),
                size: 0,
                kind: OutputKind::Dir,
            },
            TransferEntry {
                name: "frame-0.png".to_owned(),
                size: 12,
                kind: OutputKind::File,
            },
            TransferEntry {
                name: "poster.png".to_owned(),
                size: 12,
                kind: OutputKind::File,
            },
        ])
        .expect("encode");
        assert!(parse_manifest_line(&wrong_index, &expected).is_err());
        let same_count_wrong = encode_manifest(&[
            TransferEntry {
                name: "stills".to_owned(),
                size: 0,
                kind: OutputKind::Dir,
            },
            TransferEntry {
                name: "frame-0.png".to_owned(),
                size: 12,
                kind: OutputKind::File,
            },
        ])
        .expect("encode");
        assert!(
            parse_manifest_line(&same_count_wrong, &expected).is_err(),
            "same-count unknown output name must be rejected"
        );

        let duplicate = format!(
            "{MOTION_TRANSFER_PREFIX}{}",
            serde_json::json!({"entries": [
                {"name":"poster.png","size":12,"kind":"file"},
                {"name":"poster.png","size":12,"kind":"file"}
            ]})
        );
        assert!(
            parse_manifest_line(
                &duplicate,
                &BTreeMap::from([("poster.png".to_owned(), OutputKind::File)])
            )
            .is_err()
        );

        let traversal = format!(
            "{MOTION_TRANSFER_PREFIX}{}",
            serde_json::json!({"entries": [{"name":"../poster.png","size":12,"kind":"file"}]})
        );
        assert!(
            parse_manifest_line(
                &traversal,
                &BTreeMap::from([("../poster.png".to_owned(), OutputKind::File)])
            )
            .is_err()
        );

        let oversized_dir = format!(
            "{MOTION_TRANSFER_PREFIX}{}",
            serde_json::json!({"entries": [{"name":"stills","size":3,"kind":"dir"}]})
        );
        assert!(parse_manifest_line(&oversized_dir, &expected).is_err());
    }

    #[test]
    fn output_entry_creation_is_private_and_streams_exact_bytes() {
        let root = std::env::temp_dir().join(format!(
            "rantai-transfer-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&root).expect("root");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).expect("mode");
        }
        let dir = TransferEntry {
            name: "stills".to_owned(),
            size: 0,
            kind: OutputKind::Dir,
        };
        assert!(create_output_entry(&root, &dir).expect("dir").is_none());
        let file = TransferEntry {
            name: "stills/frame.png".to_owned(),
            size: 5,
            kind: OutputKind::File,
        };
        let mut created = create_output_entry(&root, &file)
            .expect("file")
            .expect("regular file");
        let mut bytes = b"hello".as_slice();
        copy_exact_sync(&mut bytes, &mut created, 5).expect("copy");
        assert_eq!(
            std::fs::read(root.join("stills/frame.png")).expect("read"),
            b"hello"
        );
        assert!(create_output_entry(&root, &file).is_err(), "no overwrite");
        assert!(
            create_output_entry(
                &root,
                &TransferEntry {
                    name: "stills/a.bin".to_owned(),
                    size: 1,
                    kind: OutputKind::File
                }
            )
            .is_ok()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
