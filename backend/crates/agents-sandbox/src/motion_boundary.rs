//! The hardened container boundary of the `agents-motion-render` child (§7.6 of
//! `docs/specs/prism-motion.md`).
//!
//! `agents-worker` runs every render job with these arguments and the `agents-eval
//! --suite motion-render` E07 checks run them too, so what CI proves is what production runs.

use std::ffi::OsString;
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

/// One render child container: image, host job directories, limits and child environment.
pub struct MotionRenderBoundary<'a> {
    pub name: &'a str,
    pub image: &'a str,
    pub in_dir: &'a Path,
    pub out_dir: &'a Path,
    pub cpus: &'a str,
    pub memory_mib: &'a str,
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
            "--user=65534:65534",
            "--tmpfs=/work:rw,nosuid,size=2g",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(format!("--memory={}m", self.memory_mib).into());
        args.push(format!("--cpus={}", self.cpus).into());
        args.push("-v".into());
        args.push(format!("{}:{MOTION_IN}:ro", self.in_dir.display()).into());
        args.push("-v".into());
        args.push(format!("{}:{MOTION_OUT}:rw", self.out_dir.display()).into());
        args.push("-e".into());
        args.push(format!("MOTION_RENDER_IN={MOTION_IN}").into());
        args.push("-e".into());
        args.push(format!("MOTION_RENDER_OUT={MOTION_OUT}").into());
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
            out_dir: Path::new("/j/out"),
            cpus: "4",
            memory_mib: "6144",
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
             --tmpfs=/work:rw,nosuid,size=2g --memory=6144m --cpus=4 -v /j/in:/in:ro \
             -v /j/out:/out:rw -e MOTION_RENDER_IN=/in -e MOTION_RENDER_OUT=/out \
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
}
