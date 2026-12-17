//! The hardened container boundary of the `agents-motion-render` child (§7.6 of
//! `docs/specs/prism-motion.md`).
//!
//! `agents-worker` runs every render job with these arguments and the `agents-eval
//! --suite motion-render` E07 checks run them too, so what CI proves is what production runs.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::Path;

/// Mount point of the read-only job inputs inside the render image.
pub const MOTION_IN: &str = "/in";
/// Mount point of the writable job outputs inside the render image.
pub const MOTION_OUT: &str = "/out";

/// True when `image` is pinned as `<name>@sha256:<64 hex>`; the supervisor refuses anything else.
#[must_use]
pub fn is_digest_pinned(image: &str) -> bool {
    image.split_once("@sha256:").is_some_and(|(_, digest)| {
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// CPU and memory limits from `MOTION_RENDER_CPUS` (default 4) and `MOTION_RENDER_MEMORY_MIB`
/// (default 6,144).
#[must_use]
pub fn motion_limits_from_env() -> (String, String) {
    let read =
        |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    (
        read("MOTION_RENDER_CPUS", "4"),
        read("MOTION_RENDER_MEMORY_MIB", "6144"),
    )
}

/// Docker container name for one render attempt: job id plus attempt, sanitised to Docker's
/// name character set and a bounded length.
#[must_use]
pub fn container_name(job_id: &str, attempt: i32) -> String {
    let mut sanitized = String::new();
    for ch in job_id.chars() {
        if ch.is_ascii_alphanumeric() {
            sanitized.push(ch.to_ascii_lowercase());
        } else if !sanitized.is_empty() && !sanitized.ends_with('-') {
            sanitized.push('-');
        }
    }
    let attempt = attempt.max(0);
    let suffix = format!("-{attempt}");
    let prefix = "motion-render-";
    let max_id = 63usize.saturating_sub(prefix.len() + suffix.len());
    let trimmed = sanitized.trim_matches('-');
    let id_part: String = trimmed.chars().take(max_id).collect();
    let id_part = id_part.trim_end_matches('-');
    if id_part.is_empty() {
        format!("{prefix}job{suffix}")
    } else {
        format!("{prefix}{id_part}{suffix}")
    }
}

/// Arguments that force-remove one named render container.
#[must_use]
pub fn docker_remove_args(name: &str) -> Vec<OsString> {
    vec!["rm".into(), "-f".into(), name.into()]
}

/// Aggregate output quota enforced on every fresh `/out` staging directory (§7.6).
pub const MOTION_OUTPUT_QUOTA_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Environment flag telling the child to stream allowlisted outputs over stdout.
pub const MOTION_RENDER_STDOUT_TRANSFER_ENV: &str = "MOTION_RENDER_STDOUT_TRANSFER";
/// Environment flag requiring the child to verify its `/out` tmpfs boundary before rendering.
pub const MOTION_REQUIRE_OUT_TMPFS_ENV: &str = "MOTION_REQUIRE_OUT_TMPFS";
/// Non-root UID used when the supervisor itself runs as root, matching the image's USER.
pub const MOTION_RENDER_UID: u32 = 65_534;

/// A retained render image per engine fingerprint (§7, release step 3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderImageMap {
    images: BTreeMap<String, String>,
}

impl RenderImageMap {
    /// Parse a JSON object mapping engine fingerprint to digest-pinned image reference.
    ///
    /// # Errors
    /// Returns a string when the JSON is malformed, an entry is unpinned, or a key is empty.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(raw)
            .map_err(|_| "MOTION_RENDER_IMAGES must be a JSON object".to_owned())?;
        let object = value
            .as_object()
            .ok_or_else(|| "MOTION_RENDER_IMAGES must be a JSON object".to_owned())?;
        let mut images = BTreeMap::new();
        for (fingerprint, image) in object {
            let image = image
                .as_str()
                .ok_or_else(|| "MOTION_RENDER_IMAGES values must be strings".to_owned())?;
            if fingerprint.trim().is_empty() || !is_digest_pinned(image) {
                return Err("MOTION_RENDER_IMAGES entries must pin a digest".to_owned());
            }
            images.insert(fingerprint.clone(), image.to_owned());
        }
        Ok(Self { images })
    }

    /// Resolve the retained digest for one fingerprint; an unknown fingerprint is refused.
    #[must_use]
    pub fn resolve(&self, fingerprint: &str) -> Option<&str> {
        self.images.get(fingerprint).map(String::as_str)
    }

    /// True when no image entries are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }
}

/// Reads an optional `MOTION_RENDER_IMAGES` map from the environment.
///
/// # Errors
/// Returns a string when the variable is set to an invalid map.
pub fn render_image_map_from_env() -> Result<Option<RenderImageMap>, String> {
    match std::env::var("MOTION_RENDER_IMAGES") {
        Ok(raw) if !raw.trim().is_empty() => RenderImageMap::parse(&raw).map(Some),
        Ok(_) | Err(_) => Ok(None),
    }
}

/// Process effective UID/GID observed from `/proc/self` (Linux supervisors).
#[must_use]
pub fn current_uid_gid() -> (u32, u32) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let Ok(meta) = std::fs::metadata("/proc/self") {
            return (meta.uid(), meta.gid());
        }
    }
    (MOTION_RENDER_UID, MOTION_RENDER_UID)
}

/// UID/GID the render child runs as: host UID for unprivileged supervisors, 65534 for root.
#[must_use]
pub fn render_identity() -> (u32, u32) {
    let (uid, gid) = current_uid_gid();
    if uid == 0 {
        (MOTION_RENDER_UID, MOTION_RENDER_UID)
    } else {
        (uid, gid)
    }
}

#[cfg(target_os = "linux")]
const O_NOFOLLOW_FLAG: i32 = 0o400_000;

#[cfg(unix)]
fn chown_to_render_uid(path: &Path, uid: u32, gid: u32) -> Result<(), String> {
    if current_uid_gid().0 == 0 {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))
            .map_err(|_| "sandbox_unavailable".to_owned())?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode_checked(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|_| "sandbox_unavailable".to_owned())
}

/// Creates a fresh 0700 private parent directory owned by the render identity.
///
/// # Errors
/// Returns `sandbox_unavailable` when creation or permissions fail.
pub fn prepare_private_root(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|_| "sandbox_unavailable".to_owned())?;
    #[cfg(unix)]
    {
        let (uid, gid) = render_identity();
        chown_to_render_uid(path, uid, gid)?;
        set_mode_checked(path, 0o700)?;
    }
    Ok(())
}

/// Creates one private directory (0700) owned by the render identity.
///
/// # Errors
/// Returns `sandbox_unavailable` when creation or permissions fail.
pub fn prepare_private_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|_| "sandbox_unavailable".to_owned())?;
    #[cfg(unix)]
    {
        let (uid, gid) = render_identity();
        chown_to_render_uid(path, uid, gid)?;
        set_mode_checked(path, 0o700)?;
    }
    Ok(())
}

/// Writes one input file inside a private input directory with readable 0644 modes.
///
/// # Errors
/// Returns `sandbox_unavailable` when writing or chowning fails.
pub fn write_input_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|_| "sandbox_unavailable".to_owned())?;
    #[cfg(unix)]
    {
        let (uid, gid) = render_identity();
        chown_to_render_uid(path, uid, gid)?;
        set_mode_checked(path, 0o644)?;
    }
    Ok(())
}

/// Validates that an output directory is a real 0700 directory owned by the render identity.
///
/// # Errors
/// Returns `sandbox_unavailable` for symlinks, wrong owners or permissive modes.
pub fn validate_private_output_dir(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "sandbox_unavailable".to_owned())?;
    if !meta.is_dir() {
        return Err("sandbox_unavailable".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let (uid, _) = render_identity();
        if meta.uid() != uid || meta.permissions().mode() & 0o777 != 0o700 {
            return Err("sandbox_unavailable".to_owned());
        }
    }
    Ok(())
}

/// Descriptor-based bounded read that refuses symlinks and non-regular files.
///
/// # Errors
/// Returns `verify_failed` when the entry is a symlink, wrong type, empty or too large.
pub fn read_bounded_private(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "linux")]
        options.custom_flags(O_NOFOLLOW_FLAG);
        options.open(path).map_err(|_| "verify_failed".to_owned())?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(path).map_err(|_| "verify_failed".to_owned())?;
    let meta = file.metadata().map_err(|_| "verify_failed".to_owned())?;
    if !meta.is_file() {
        return Err("verify_failed".to_owned());
    }
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if meta.len() == 0 || meta.len() > limit {
        return Err("verify_failed".to_owned());
    }
    let mut out = Vec::new();
    file.by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|_| "verify_failed".to_owned())?;
    if out.is_empty() || out.len() > max_bytes {
        return Err("verify_failed".to_owned());
    }
    Ok(out)
}

fn directory_bytes(path: &Path, depth: u32) -> Result<u64, String> {
    if depth > 8 {
        return Err("verify_failed".to_owned());
    }
    let mut total = 0_u64;
    for entry in std::fs::read_dir(path).map_err(|_| "verify_failed".to_owned())? {
        let entry = entry.map_err(|_| "verify_failed".to_owned())?;
        let meta =
            std::fs::symlink_metadata(entry.path()).map_err(|_| "verify_failed".to_owned())?;
        if meta.file_type().is_symlink() {
            return Err("verify_failed".to_owned());
        }
        if meta.is_dir() {
            total = total.saturating_add(directory_bytes(&entry.path(), depth.saturating_add(1))?);
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else {
            return Err("verify_failed".to_owned());
        }
    }
    Ok(total)
}

/// Refuses an output directory whose aggregate regular-file bytes exceed `limit`.
///
/// # Errors
/// Returns `verify_failed` on symlinks, special entries or an over-quota directory.
pub fn check_output_quota(path: &Path, limit: u64) -> Result<(), String> {
    if directory_bytes(path, 0)? > limit {
        return Err("verify_failed".to_owned());
    }
    Ok(())
}

/// Enforces that an output directory is private and already within its aggregate budget before
/// a child is spawned; setup is denied when enforcement cannot be established.
///
/// # Errors
/// Returns `sandbox_unavailable` for unsafe modes/ownership or `verify_failed` over quota.
pub fn preflight_output_budget(path: &Path, limit: u64) -> Result<(), String> {
    validate_private_output_dir(path).map_err(|_| "sandbox_unavailable".to_owned())?;
    check_output_quota(path, limit)
}

/// One render child container: image, host job directories, limits and child environment.
pub struct MotionRenderBoundary<'a> {
    pub name: &'a str,
    pub image: &'a str,
    pub in_dir: &'a Path,
    pub cpus: &'a str,
    pub memory_mib: &'a str,
    pub uid: u32,
    pub gid: u32,
    /// Child environment after `MOTION_RENDER_IN` and `MOTION_RENDER_OUT`, in order.
    pub env: &'a [(&'a str, String)],
}

impl MotionRenderBoundary<'_> {
    /// The `docker` arguments from `run` through the image reference. The image's entrypoint is
    /// the child, so nothing follows the image.
    #[must_use]
    pub fn docker_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            "run",
            "--rm",
            "--name",
            self.name,
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=256",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(format!("--user={}:{}", self.uid, self.gid).into());
        args.push("--tmpfs=/work:rw,nosuid,size=2g".into());
        args.push(
            format!(
                "--tmpfs={MOTION_OUT}:rw,nosuid,nodev,size={MOTION_OUTPUT_QUOTA_BYTES},mode=0700,uid={},gid={}",
                self.uid, self.gid
            )
            .into(),
        );
        args.push("--ulimit".into());
        args.push(format!("fsize={MOTION_OUTPUT_QUOTA_BYTES}:{MOTION_OUTPUT_QUOTA_BYTES}").into());
        args.push(format!("--memory={}m", self.memory_mib).into());
        args.push(format!("--cpus={}", self.cpus).into());
        args.push("-v".into());
        args.push(format!("{}:{MOTION_IN}:ro", self.in_dir.display()).into());
        args.push("-e".into());
        args.push(format!("MOTION_RENDER_IN={MOTION_IN}").into());
        args.push("-e".into());
        args.push(format!("MOTION_RENDER_OUT={MOTION_OUT}").into());
        args.push("-e".into());
        args.push(format!("{MOTION_RENDER_STDOUT_TRANSFER_ENV}=1").into());
        args.push("-e".into());
        args.push(format!("{MOTION_REQUIRE_OUT_TMPFS_ENV}=1").into());
        for (name, value) in self.env {
            args.push("-e".into());
            args.push(format!("{name}={value}").into());
        }
        args.push(self.image.into());
        args
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "test assertions unwrap fixed local filesystem fixtures"
    )]
    use super::*;

    #[test]
    fn digest_pin_requires_a_full_sha256() {
        let digest = "a".repeat(64);
        assert!(is_digest_pinned(&format!("r/x@sha256:{digest}")));
        assert!(!is_digest_pinned("r/x:latest"));
        assert!(!is_digest_pinned(&format!("r/x@sha256:{}", &digest[..63])));
        assert!(!is_digest_pinned(&format!("r/x@sha256:{}g", &digest[..63])));
    }

    #[test]
    fn docker_args_match_section_7_6() {
        let env = [("MOTION_ENCODER", "libx264".to_owned())];
        let args = MotionRenderBoundary {
            name: "motion-render-job-1",
            image: "img@sha256:00",
            in_dir: Path::new("/j/in"),
            cpus: "4",
            memory_mib: "6144",
            uid: MOTION_RENDER_UID,
            gid: MOTION_RENDER_UID,
            env: &env,
        }
        .docker_args();
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args.join(" "),
            "run --rm --name motion-render-job-1 --network=none --read-only --cap-drop=ALL \
             --security-opt=no-new-privileges --pids-limit=256 --user=65534:65534 \
             --tmpfs=/work:rw,nosuid,size=2g \
             --tmpfs=/out:rw,nosuid,nodev,size=2147483648,mode=0700,uid=65534,gid=65534 \
             --ulimit fsize=2147483648:2147483648 --memory=6144m --cpus=4 \
             -v /j/in:/in:ro -e MOTION_RENDER_IN=/in -e MOTION_RENDER_OUT=/out \
             -e MOTION_RENDER_STDOUT_TRANSFER=1 -e MOTION_REQUIRE_OUT_TMPFS=1 \
             -e MOTION_ENCODER=libx264 img@sha256:00"
        );
    }

    #[test]
    fn container_name_sanitizes_job_id_and_attempt() {
        assert_eq!(
            container_name("Job_42/Weird ID", 3),
            "motion-render-job-42-weird-id-3"
        );
        assert_eq!(container_name("", 1), "motion-render-job-1");
        let long = container_name(&"A".repeat(100), 2);
        assert!(long.len() <= 63, "docker name too long: {}", long.len());
        assert!(long.starts_with("motion-render-"));
        assert!(long.ends_with("-2"));
        assert!(
            long.chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        );
    }

    #[test]
    fn remove_args_force_remove_named_container() {
        let args: Vec<String> = docker_remove_args("motion-render-job-1")
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["rm", "-f", "motion-render-job-1"]);
    }

    #[test]
    fn image_map_resolves_only_configured_digest_pinned_fingerprints() {
        let digest = "b".repeat(64);
        let map = RenderImageMap::parse(&format!(
            r#"{{"motion-engine/1":"repo/render@sha256:{digest}"}}"#
        ))
        .expect("valid map");
        assert_eq!(
            map.resolve("motion-engine/1"),
            Some(format!("repo/render@sha256:{digest}").as_str())
        );
        assert_eq!(map.resolve("motion-engine/2"), None);
        assert!(RenderImageMap::parse("{}").expect("empty map").is_empty());
        assert!(RenderImageMap::parse(r#"{"motion-engine/1":"repo/render:latest"}"#).is_err());
        assert!(RenderImageMap::parse("[]").is_err());
        assert!(RenderImageMap::parse("").is_err());
    }

    #[test]
    fn private_staging_dirs_descriptor_reads_and_quota_fail_closed() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let root = std::env::temp_dir().join(format!(
            "rantai-boundary-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        prepare_private_root(&root).expect("root");
        let (uid, _) = render_identity();
        let meta = std::fs::metadata(&root).expect("root metadata");
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        assert_eq!(meta.uid(), uid);
        let dir = root.join("out");
        prepare_private_dir(&dir).expect("out");
        validate_private_output_dir(&dir).expect("private output passes");
        set_mode_checked(&dir, 0o755).expect("chmod");
        assert!(validate_private_output_dir(&dir).is_err());
        assert!(
            preflight_output_budget(&dir, 1024).is_err(),
            "preflight must deny a non-private output directory"
        );
        set_mode_checked(&dir, 0o700).expect("chmod back");
        let file = dir.join("film.mp4");
        write_input_file(&file, b"bytes").expect("write");
        assert_eq!(read_bounded_private(&file, 5).expect("read"), b"bytes");
        assert!(read_bounded_private(&file, 4).is_err());
        assert!(check_output_quota(&dir, 1024).is_ok());
        let link = dir.join("link.mp4");
        std::os::unix::fs::symlink(&file, &link).expect("symlink");
        assert!(read_bounded_private(&link, 64).is_err());
        std::fs::remove_file(&link).expect("remove symlink");
        let multi_a = dir.join("part-a.bin");
        let multi_b = dir.join("part-b.bin");
        let a = std::fs::File::create(&multi_a).expect("sparse a");
        a.set_len(700).expect("len a");
        let b = std::fs::File::create(&multi_b).expect("sparse b");
        b.set_len(700).expect("len b");
        assert!(
            preflight_output_budget(&dir, 1024).is_err(),
            "aggregate over quota"
        );
        assert!(
            check_output_quota(&dir, 2048).is_ok(),
            "small aggregate control"
        );
        std::fs::remove_file(&multi_a).expect("remove a");
        std::fs::remove_file(&multi_b).expect("remove b");
        let sparse = dir.join("big.bin");
        let handle = std::fs::File::create(&sparse).expect("sparse");
        handle.set_len(1025).expect("len");
        assert!(check_output_quota(&dir, 1024).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
