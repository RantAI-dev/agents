//! The render child refuses to run when the production `/out` tmpfs boundary is missing.
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "fixed local fixtures assert test outcomes"
)]

use std::process::Command;

#[test]
fn child_refuses_missing_tmpfs_enforcement() {
    let root =
        std::env::temp_dir().join(format!("motion-out-boundary-child-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("root");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).expect("root mode");
    }
    let out = root.join("out");
    std::fs::create_dir_all(&out).expect("out");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o700)).expect("out mode");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_agents-motion-render"))
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_REQUIRE_OUT_TMPFS", "1")
        .env("MOTION_RENDER_IN", root.join("in"))
        .env("MOTION_RENDER_OUT", &out)
        .output()
        .expect("spawn child");
    assert_eq!(output.status.code(), Some(3), "stderr: {:?}", output.stderr);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).lines().next(),
        Some("sandbox_unavailable")
    );
    let _ = std::fs::remove_dir_all(&root);
}
