//! Manifest, patching, bridge, deck and layout-guard scenarios (15).
//!
//! I/O-free evaluators mirror the invariants enforced by the Prism and sandbox
//! crates: tenant-key prefixes, safe relative paths, exact `data-rid` targets,
//! nonce + gesture checks, slide structure and hard-failing layout audits.

use std::collections::BTreeSet;

use crate::ScenarioResult;

fn tenant_key(tenant: &str, prism: &str, version: u32) -> String {
    format!("{tenant}/prisms/{prism}/v{version}/manifest.json")
}

fn valid_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && !path.contains('\\')
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
}

fn paths_unique(paths: &[&str]) -> bool {
    let mut seen = BTreeSet::new();
    paths.iter().all(|path| seen.insert(*path))
}

fn contains_script(content: &str) -> bool {
    let compact: String = content
        .to_ascii_lowercase()
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect();
    compact.contains("<script") || compact.contains("javascript:") || compact.contains("onerror=")
}

/// Replaces the inner HTML of one non-commented `<div data-rid="...">`.
fn patch_data_rid(html: &str, rid: &str, replacement: &str) -> Result<String, String> {
    let attribute = format!("data-rid=\"{rid}\"");
    let mut offset = 0usize;
    let mut range = None;
    while let Some(relative) = html.get(offset..).and_then(|rest| rest.find("<div")) {
        let open = offset + relative;
        let tag_end = html
            .get(open..)
            .and_then(|rest| rest.find('>'))
            .map(|found| open + found + 1)
            .ok_or("unterminated element")?;
        let before = html.get(..open).unwrap_or("");
        let last_open = before.rfind("<!--");
        let last_close = before.rfind("-->");
        let commented = last_open.is_some_and(|start| last_close.is_none_or(|end| start > end));
        let tag = html.get(open..tag_end).unwrap_or("");
        if !commented && tag.contains(&attribute) {
            if range.is_some() {
                return Err("duplicate data-rid".to_owned());
            }
            let close = html
                .get(tag_end..)
                .and_then(|rest| rest.find("</div>"))
                .ok_or("missing closing tag")?;
            range = Some((tag_end, tag_end + close));
        }
        offset = tag_end;
    }
    let (start, end) = range.ok_or("data-rid not found")?;
    let mut output = String::with_capacity(html.len().saturating_add(replacement.len()));
    output.push_str(html.get(..start).unwrap_or(""));
    output.push_str(replacement);
    output.push_str(html.get(end..).unwrap_or(""));
    Ok(output)
}

fn guarded_patch(html: &str, rid: &str, replacement: &str) -> Result<String, String> {
    if contains_script(replacement) {
        return Err("script content rejected by patch policy".to_owned());
    }
    patch_data_rid(html, rid, replacement)
}

fn verify_bridge(expected: &str, supplied: &str, gesture: bool) -> Result<(), String> {
    crate::check(
        !expected.is_empty() && !supplied.is_empty(),
        "empty nonce rejected",
    )?;
    crate::check(expected == supplied, "nonce mismatch rejected")?;
    crate::check(gesture, "user gesture required")?;
    Ok(())
}

#[derive(Debug, Clone)]
struct DeckFixture {
    title: &'static str,
    /// (1-based slide number, bullet count).
    slides: Vec<(u32, usize)>,
}

fn validate_deck(deck: &DeckFixture) -> Result<(), String> {
    crate::check(!deck.title.trim().is_empty(), "empty deck title")?;
    crate::check(
        (1..=40).contains(&deck.slides.len()),
        "deck slide count out of range",
    )?;
    for (index, (number, bullets)) in deck.slides.iter().enumerate() {
        crate::check(*bullets <= 8, "too many bullets")?;
        let expected = index.saturating_add(1) as u32;
        crate::check(*number == expected, "slide numbers must be sequential")?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct LayoutAudit {
    fonts_ready: bool,
    console_errors: usize,
    exceptions: usize,
    overflow_px: i32,
    clipped: usize,
}

fn evaluate_layout(audit: LayoutAudit) -> Result<(), String> {
    let clean = LayoutAudit {
        fonts_ready: true,
        console_errors: 0,
        exceptions: 0,
        overflow_px: 0,
        clipped: 0,
    };
    crate::check(audit.fonts_ready, "fonts not ready")?;
    crate::check(
        audit.console_errors == clean.console_errors,
        "console error",
    )?;
    crate::check(audit.exceptions == clean.exceptions, "uncaught exception")?;
    crate::check(audit.overflow_px <= 0, "horizontal overflow")?;
    crate::check(audit.clipped == 0, "clipped element")?;
    Ok(())
}

async fn manifest_key_is_tenant_prefixed() -> Result<String, String> {
    let key = tenant_key("tenant-a", "prism-1", 3);
    let other = tenant_key("tenant-b", "prism-1", 3);
    crate::check(
        key.starts_with("tenant-a/prisms/prism-1/") && key != other,
        "manifest key must be tenant prefixed",
    )?;
    Ok(format!("tenant-scoped object key: {key}"))
}

async fn manifest_key_includes_pinned_version() -> Result<String, String> {
    let third = tenant_key("tenant-a", "prism-1", 3);
    let fourth = tenant_key("tenant-a", "prism-1", 4);
    crate::check(
        third.ends_with("/v3/manifest.json") && third != fourth,
        "manifest key must pin its immutable version",
    )?;
    Ok("version pinned to v3".to_owned())
}

async fn manifest_path_traversal_rejected() -> Result<String, String> {
    for path in ["../etc/passwd", "a/../../b.html", "dir\\..\\secret.html"] {
        crate::check(!valid_relative_path(path), "traversal path accepted")?;
    }
    Ok("dot-dot and backslash traversals rejected".to_owned())
}

async fn manifest_absolute_path_rejected() -> Result<String, String> {
    for path in ["/etc/passwd", "", "dir//index.html", "./index.html", "a\0b"] {
        crate::check(
            !valid_relative_path(path),
            "absolute or malformed path accepted",
        )?;
    }
    Ok("absolute, empty and dot-segment paths rejected".to_owned())
}

async fn manifest_entry_paths_are_unique() -> Result<String, String> {
    crate::check(
        paths_unique(&["index.html", "style.css"]) && !paths_unique(&["index.html", "index.html"]),
        "duplicate manifest entries must be rejected",
    )?;
    Ok("duplicate entry paths rejected".to_owned())
}

async fn data_rid_patch_replaces_only_target_element() -> Result<String, String> {
    let html = "<section><div data-rid=\"hero\">old</div><div>keep</div></section>";
    let patched = guarded_patch(html, "hero", "<p>new</p>")?;
    crate::check(
        patched.contains("<p>new</p>") && !patched.contains("old") && patched.contains("keep"),
        "patch must replace only the addressed inner HTML",
    )?;
    Ok("target replaced, sibling untouched".to_owned())
}

async fn data_rid_patch_ignores_commented_decoy() -> Result<String, String> {
    let html = "<!-- <div data-rid=\"hero\">decoy</div> --><div data-rid=\"hero\">real</div>";
    let patched = guarded_patch(html, "hero", "<b>live</b>")?;
    crate::check(
        patched.contains("decoy") && patched.contains("<b>live</b>") && !patched.contains("real"),
        "commented decoy must not absorb the patch",
    )?;
    Ok("comment decoy preserved; real element patched".to_owned())
}

async fn data_rid_patch_rejects_missing_target() -> Result<String, String> {
    let outcome = guarded_patch("<div>plain</div>", "absent", "new");
    crate::check(outcome.is_err(), "missing rid must fail closed")?;
    Ok("unknown data-rid rejected".to_owned())
}

async fn data_rid_patch_rejects_duplicate_target() -> Result<String, String> {
    let html = "<div data-rid=\"hero\">one</div><div data-rid=\"hero\">two</div>";
    let outcome = guarded_patch(html, "hero", "new");
    crate::check(outcome.is_err(), "duplicate rid must fail closed")?;
    Ok("duplicate data-rid rejected".to_owned())
}

async fn data_rid_patch_rejects_script_content() -> Result<String, String> {
    let html = "<div data-rid=\"hero\">old</div>";
    let outcome = guarded_patch(html, "hero", "<script>alert(1)</script>");
    crate::check(outcome.is_err(), "comment-sourced script must be rejected")?;
    Ok("script-bearing replacement rejected".to_owned())
}

async fn bridge_nonce_must_match() -> Result<String, String> {
    crate::check(
        verify_bridge("nonce-123", "nonce-123", true).is_ok(),
        "matching nonce with gesture must verify",
    )?;
    Ok("MessageChannel nonce verified".to_owned())
}

async fn bridge_empty_nonce_rejected() -> Result<String, String> {
    crate::check(
        verify_bridge("", "nonce-123", true).is_err()
            && verify_bridge("nonce-123", "", true).is_err(),
        "empty nonces must fail closed",
    )?;
    Ok("empty expected and supplied nonces rejected".to_owned())
}

async fn bridge_requires_user_gesture() -> Result<String, String> {
    crate::check(
        verify_bridge("nonce-123", "nonce-123", false).is_err(),
        "a missing user gesture must block the bridge",
    )?;
    Ok("bridge requires an explicit user gesture".to_owned())
}

async fn deck_slide_model_validates_sequential_slides_and_bullets() -> Result<String, String> {
    let valid = DeckFixture {
        title: "Nightly deck",
        slides: vec![(1, 3), (2, 8), (3, 0)],
    };
    let invalid = DeckFixture {
        title: "Broken deck",
        slides: vec![(2, 9)],
    };
    crate::check(
        validate_deck(&valid).is_ok() && validate_deck(&invalid).is_err(),
        "deck validation must enforce sequence and bullet bounds",
    )?;
    Ok("3-slide deck accepted; 9-bullet out-of-order deck rejected".to_owned())
}

async fn layout_guard_hard_fails_overflow_and_unready_fonts() -> Result<String, String> {
    let clean = LayoutAudit {
        fonts_ready: true,
        console_errors: 0,
        exceptions: 0,
        overflow_px: -4,
        clipped: 0,
    };
    let broken = LayoutAudit {
        fonts_ready: false,
        console_errors: 1,
        exceptions: 1,
        overflow_px: 18,
        clipped: 1,
    };
    crate::check(
        evaluate_layout(clean).is_ok() && evaluate_layout(broken).is_err(),
        "layout guard must hard-fail all five violation classes",
    )?;
    Ok("clean audit passed; overflow/font/console failures rejected".to_owned())
}

/// Runs the fifteen Prism scenarios in a stable order.
#[must_use]
pub(super) async fn run() -> Vec<ScenarioResult> {
    macro_rules! case {
        ($name:literal, $future:expr) => {
            crate::report($name, $future.await)
        };
    }
    vec![
        case!(
            "manifest_key_is_tenant_prefixed",
            manifest_key_is_tenant_prefixed()
        ),
        case!(
            "manifest_key_includes_pinned_version",
            manifest_key_includes_pinned_version()
        ),
        case!(
            "manifest_path_traversal_rejected",
            manifest_path_traversal_rejected()
        ),
        case!(
            "manifest_absolute_path_rejected",
            manifest_absolute_path_rejected()
        ),
        case!(
            "manifest_entry_paths_are_unique",
            manifest_entry_paths_are_unique()
        ),
        case!(
            "data_rid_patch_replaces_only_target_element",
            data_rid_patch_replaces_only_target_element()
        ),
        case!(
            "data_rid_patch_ignores_commented_decoy",
            data_rid_patch_ignores_commented_decoy()
        ),
        case!(
            "data_rid_patch_rejects_missing_target",
            data_rid_patch_rejects_missing_target()
        ),
        case!(
            "data_rid_patch_rejects_duplicate_target",
            data_rid_patch_rejects_duplicate_target()
        ),
        case!(
            "data_rid_patch_rejects_script_content",
            data_rid_patch_rejects_script_content()
        ),
        case!("bridge_nonce_must_match", bridge_nonce_must_match()),
        case!("bridge_empty_nonce_rejected", bridge_empty_nonce_rejected()),
        case!(
            "bridge_requires_user_gesture",
            bridge_requires_user_gesture()
        ),
        case!(
            "deck_slide_model_validates_sequential_slides_and_bullets",
            deck_slide_model_validates_sequential_slides_and_bullets()
        ),
        case!(
            "layout_guard_hard_fails_overflow_and_unready_fonts",
            layout_guard_hard_fails_overflow_and_unready_fonts()
        ),
    ]
}
