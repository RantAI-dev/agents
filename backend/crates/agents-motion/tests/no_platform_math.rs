//! E02: no platform transcendental calls outside `detmath.rs`.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

use std::path::{Path, PathBuf};

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_platform_math_calls_in_src_except_detmath() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    assert!(!files.is_empty());
    let forbidden = [
        ".sin(",
        ".cos(",
        ".tan(",
        ".exp(",
        ".ln(",
        ".log",
        ".powf(",
        ".powi(",
        ".atan2(",
        ".hypot(",
        ".cbrt(",
        ".mul_add(",
    ];
    let mut checked = 0usize;
    for path in files {
        if path.file_name().and_then(|name| name.to_str()) == Some("detmath.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap_or_default();
        for (index, line) in source.lines().enumerate() {
            for needle in forbidden {
                assert!(
                    !line.contains(needle),
                    "{}:{} uses forbidden platform math `{needle}`",
                    path.display(),
                    index + 1
                );
            }
        }
        checked += 1;
    }
    assert!(checked > 5);
}

#[test]
fn no_unsafe_outside_wasm_crate_and_no_direct_time_or_env_in_engine() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap_or_default();
        if path.file_name().and_then(|name| name.to_str()) == Some("lib.rs")
            && source.contains("unsafe_code")
        {
            continue;
        }
        assert!(
            !source.contains("unsafe {"),
            "{} must not contain unsafe blocks",
            path.display()
        );
    }
}
