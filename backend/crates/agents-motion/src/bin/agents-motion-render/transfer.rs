//! Bounded stdout transfer and `/out` tmpfs verification for the render child (§7.6).

use std::io::{Read as _, Write as _};
use std::path::Path;

use serde::Serialize;

use super::{JobSpec, Profile};

const TRANSFER_PREFIX: &str = "motion-output-v1 ";
const OUTPUT_QUOTA_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MANIFEST_LINE: usize = 64 * 1024;

#[derive(Serialize)]
struct Manifest {
    entries: Vec<ManifestEntry>,
}

#[derive(Serialize)]
struct ManifestEntry {
    name: String,
    size: u64,
    kind: &'static str,
}

fn parse_size(raw: &str) -> Option<u64> {
    let (digits, multiplier) = match raw.as_bytes().last().copied() {
        Some(b'k') | Some(b'K') => (&raw[..raw.len().saturating_sub(1)], 1024_u64),
        Some(b'm') | Some(b'M') => (&raw[..raw.len().saturating_sub(1)], 1024_u64 * 1024),
        Some(b'g') | Some(b'G') => (&raw[..raw.len().saturating_sub(1)], 1024_u64 * 1024 * 1024),
        _ => (raw, 1_u64),
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|value| value.checked_mul(multiplier))
}

fn mountpoint_matches(mountpoint: &str, out_dir: &Path) -> bool {
    let expected = out_dir.to_string_lossy();
    let expected = expected.trim_end_matches('/');
    let expected = if expected.is_empty() { "/" } else { expected };
    mountpoint == expected
}

fn process_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let effective = rest.split_whitespace().nth(1)?;
            return effective.parse::<u32>().ok();
        }
    }
    None
}

fn verify_tmpfs_mounts(mounts: &str, out_dir: &Path) -> Result<(), String> {
    let line = mounts
        .lines()
        .find_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() >= 4
                && mountpoint_matches(fields.get(1).copied().unwrap_or(""), out_dir)
            {
                Some(fields)
            } else {
                None
            }
        })
        .ok_or_else(|| "sandbox_unavailable".to_owned())?;
    if line.get(2).copied() != Some("tmpfs") {
        return Err("sandbox_unavailable".to_owned());
    }
    let options = line.get(3).copied().unwrap_or("");
    let size = options
        .split(',')
        .find_map(|option| option.strip_prefix("size="))
        .and_then(parse_size)
        .ok_or_else(|| "sandbox_unavailable".to_owned())?;
    if size == 0 || size > OUTPUT_QUOTA_BYTES {
        return Err("sandbox_unavailable".to_owned());
    }
    Ok(())
}

fn verify_out_dir_metadata(out_dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(out_dir).map_err(|_| "sandbox_unavailable".to_owned())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("sandbox_unavailable".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        if meta.permissions().mode() & 0o777 != 0o700 {
            return Err("sandbox_unavailable".to_owned());
        }
        if let Some(uid) = process_uid()
            && meta.uid() != uid
        {
            return Err("sandbox_unavailable".to_owned());
        }
    }
    Ok(())
}

fn out_boundary_enforced_with(mounts: &str, out_dir: &Path) -> Result<(), String> {
    verify_out_dir_metadata(out_dir)?;
    verify_tmpfs_mounts(mounts, out_dir)
}

/// Fails closed unless the production container provides a private size-limited `/out` tmpfs.
///
/// # Errors
/// Returns `sandbox_unavailable` when enforcement is absent or weaker than the quota.
pub(super) fn require_out_boundary(out_dir: &Path) -> Result<(), String> {
    if std::env::var("MOTION_REQUIRE_OUT_TMPFS").ok().as_deref() != Some("1") {
        return Ok(());
    }
    let mounts =
        std::fs::read_to_string("/proc/mounts").map_err(|_| "sandbox_unavailable".to_owned())?;
    out_boundary_enforced_with(&mounts, out_dir)
}

fn add_file_entry(
    entries: &mut Vec<ManifestEntry>,
    out_dir: &Path,
    relative: &str,
    total: &mut u64,
) -> Result<(), String> {
    if relative.split('/').any(|part| {
        part.is_empty()
            || part == "."
            || part == ".."
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    }) {
        return Err("verify_failed".to_owned());
    }
    let meta = std::fs::symlink_metadata(out_dir.join(relative))
        .map_err(|_| "verify_failed".to_owned())?;
    if !meta.file_type().is_file() {
        return Err("verify_failed".to_owned());
    }
    let size = meta.len();
    if size == 0 || size > OUTPUT_QUOTA_BYTES {
        return Err("verify_failed".to_owned());
    }
    *total = total
        .checked_add(size)
        .ok_or_else(|| "verify_failed".to_owned())?;
    if *total > OUTPUT_QUOTA_BYTES {
        return Err("verify_failed".to_owned());
    }
    entries.push(ManifestEntry {
        name: relative.to_owned(),
        size,
        kind: "file",
    });
    Ok(())
}

fn add_dir_entry(
    entries: &mut Vec<ManifestEntry>,
    out_dir: &Path,
    relative: &str,
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(out_dir.join(relative))
        .map_err(|_| "verify_failed".to_owned())?;
    if !meta.file_type().is_dir() {
        return Err("verify_failed".to_owned());
    }
    entries.push(ManifestEntry {
        name: relative.to_owned(),
        size: 0,
        kind: "dir",
    });
    Ok(())
}

fn collect_entries(out_dir: &Path, spec: &JobSpec) -> Result<Vec<ManifestEntry>, String> {
    let mut entries = Vec::new();
    let mut total = 0_u64;
    match spec.profile {
        Profile::Prepare => {
            if spec.outputs.iter().any(|name| name == "audio") {
                add_file_entry(&mut entries, out_dir, "audio.wav", &mut total)?;
            }
            if spec.outputs.iter().any(|name| name == "poster.png") {
                add_file_entry(&mut entries, out_dir, "poster.png", &mut total)?;
            }
            if spec.outputs.iter().any(|name| name == "stills") {
                add_dir_entry(&mut entries, out_dir, "stills")?;
                let mut names = Vec::new();
                for item in std::fs::read_dir(out_dir.join("stills"))
                    .map_err(|_| "verify_failed".to_owned())?
                {
                    let item = item.map_err(|_| "verify_failed".to_owned())?;
                    names.push(
                        item.file_name()
                            .into_string()
                            .map_err(|_| "verify_failed".to_owned())?,
                    );
                }
                names.sort();
                for name in names {
                    let relative = format!("stills/{name}");
                    add_file_entry(&mut entries, out_dir, &relative, &mut total)?;
                }
            }
            if spec.outputs.iter().any(|name| name.starts_with("frame-")) {
                let name = spec
                    .outputs
                    .iter()
                    .find(|name| name.starts_with("frame-"))
                    .ok_or_else(|| "verify_failed".to_owned())?;
                add_file_entry(&mut entries, out_dir, name, &mut total)?;
            }
        }
        Profile::Normalize | Profile::Proof720 | Profile::Delivery1080 => {
            for name in &spec.outputs {
                add_file_entry(&mut entries, out_dir, name, &mut total)?;
            }
        }
    }
    Ok(entries)
}

/// Streams allowlisted outputs to the supervisor when the production boundary requests it.
///
/// # Errors
/// Returns `verify_failed` when an expected output is missing, unsafe, over quota or unreadable.
pub(super) fn emit_outputs(out_dir: &Path, spec: &JobSpec) -> Result<(), String> {
    if std::env::var("MOTION_RENDER_STDOUT_TRANSFER")
        .ok()
        .as_deref()
        != Some("1")
    {
        return Ok(());
    }
    let entries = collect_entries(out_dir, spec)?;
    let manifest = Manifest {
        entries: entries
            .iter()
            .map(|entry| ManifestEntry {
                name: entry.name.clone(),
                size: entry.size,
                kind: entry.kind,
            })
            .collect(),
    };
    let line = format!(
        "{TRANSFER_PREFIX}{}",
        serde_json::to_string(&manifest).map_err(|_| "verify_failed".to_owned())?
    );
    if line.len() > MAX_MANIFEST_LINE {
        return Err("verify_failed".to_owned());
    }
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    writeln!(lock, "{line}").map_err(|_| "verify_failed".to_owned())?;
    lock.flush().map_err(|_| "verify_failed".to_owned())?;
    for entry in entries {
        if entry.kind != "file" {
            continue;
        }
        let path = out_dir.join(&entry.name);
        let mut file = std::fs::File::open(&path).map_err(|_| "verify_failed".to_owned())?;
        let mut remaining = entry.size;
        let mut buffer = [0_u8; 64 * 1024];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
            let chunk = buffer
                .get_mut(..want)
                .ok_or_else(|| "verify_failed".to_owned())?;
            file.read_exact(chunk)
                .map_err(|_| "verify_failed".to_owned())?;
            lock.write_all(chunk)
                .map_err(|_| "verify_failed".to_owned())?;
            remaining -= u64::try_from(want).unwrap_or(0);
        }
    }
    lock.flush().map_err(|_| "verify_failed".to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions validate fixed mount fixtures"
    )]
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("motion-transfer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("mode");
        }
        path
    }

    #[test]
    fn out_boundary_requires_private_bounded_tmpfs() {
        let dir = temp_dir("boundary");
        let mount = format!(
            "tmpfs {} tmpfs rw,nosuid,nodev,size=2097152k 0 0\n",
            dir.display()
        );
        out_boundary_enforced_with(&mount, &dir).expect("bounded private tmpfs");
        let oversized = format!("tmpfs {} tmpfs rw,size=2097153k 0 0\n", dir.display());
        assert!(out_boundary_enforced_with(&oversized, &dir).is_err());
        let missing_size = format!("tmpfs {} tmpfs rw,nosuid,nodev 0 0\n", dir.display());
        assert!(out_boundary_enforced_with(&missing_size, &dir).is_err());
        let ext4 = format!("ext4 {} ext4 rw,size=2g 0 0\n", dir.display());
        assert!(out_boundary_enforced_with(&ext4, &dir).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("mode");
            assert!(out_boundary_enforced_with(&mount, &dir).is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mount_size_parser_handles_units_and_rejects_garbage() {
        assert_eq!(parse_size("2097152k"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("2048m"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("2g"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("bogus"), None);
        assert_eq!(parse_size(""), None);
    }
}
