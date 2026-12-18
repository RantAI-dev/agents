//! Structured asset-reference scanning and rewriting for HTML, React, Markdown and deck sources.
//!
//! Handles are read only from validated literal placements: HTML `img[src]` and literal CSS
//! `url(...)`, React literal JSX `<img src="...">` plus named Lucide imports, Markdown image
//! nodes, and deck slide `visual.ref`. Text, code, comments, script strings and arbitrary
//! attributes are left untouched. Rewrites replace the exact parsed value spans with
//! server-produced data URIs, never global string search.

use std::collections::HashMap;

use super::catalog;
use super::pins::is_valid_asset_handle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RefTarget {
    Asset(String),
    Icon(String),
}

impl RefTarget {
    pub(crate) fn handle(&self) -> &str {
        match self {
            Self::Asset(handle) | Self::Icon(handle) => handle,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FoundRef {
    pub target: RefTarget,
    /// Byte range of the literal value inside the source (quotes excluded).
    pub start: usize,
    pub end: usize,
}

impl FoundRef {
    pub(crate) fn handle(&self) -> &str {
        self.target.handle()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ScanResult {
    pub refs: Vec<FoundRef>,
    pub imported_icons: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UsedHandles {
    pub handles: Vec<String>,
}

pub(super) fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

pub(super) fn push_error(scan: &mut ScanResult, message: impl Into<String>) {
    let message = message.into();
    if !scan.errors.iter().any(|existing| existing == &message) {
        scan.errors.push(message);
    }
}

pub(super) fn starts_with_ci(source: &str, at: usize, needle: &str) -> bool {
    at.checked_add(needle.len())
        .and_then(|end| source.get(at..end))
        .is_some_and(|slice| slice.eq_ignore_ascii_case(needle))
}

fn find_ci(source: &str, from: usize, needle: &str) -> Option<usize> {
    let mut at = from;
    while at < source.len() {
        if starts_with_ci(source, at, needle) {
            return Some(at);
        }
        let ch = source.get(at..)?.chars().next()?;
        at = at.checked_add(ch.len_utf8())?;
    }
    None
}

fn dynamic_markers(value: &str) -> bool {
    ["${", "{{", "{%", "<%"]
        .iter()
        .any(|marker| value.contains(marker))
}

fn looks_like_uuid(value: &str) -> bool {
    value.len() == 36
        && value.chars().enumerate().all(|(index, ch)| match index {
            8 | 13 | 18 | 23 => ch == '-',
            _ => ch.is_ascii_hexdigit(),
        })
}

pub(super) fn classify_literal(
    value: &str,
    start: usize,
    end: usize,
    css: bool,
) -> Result<Option<FoundRef>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(if css {
            "Empty CSS url() reference".to_owned()
        } else {
            "Empty image src is not allowed".to_owned()
        });
    }
    if dynamic_markers(trimmed) {
        return Err("Dynamic asset expressions are not allowed".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("asset:") {
        if !is_valid_asset_handle(trimmed) {
            return Err(format!("Invalid asset handle: {trimmed}"));
        }
        return Ok(Some(FoundRef {
            target: RefTarget::Asset(trimmed.to_owned()),
            start,
            end,
        }));
    }
    if lower.starts_with("icon:") {
        if !catalog::is_lucide_icon_key(trimmed) {
            return Err(format!("Unknown built-in icon: {trimmed}"));
        }
        return Ok(Some(FoundRef {
            target: RefTarget::Icon(trimmed.to_owned()),
            start,
            end,
        }));
    }
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("//")
        || lower.starts_with("ftp://")
        || lower.starts_with("javascript:")
        || lower.starts_with("blob:")
    {
        return Err("External URLs are not allowed in Prism sources".to_owned());
    }
    if looks_like_uuid(trimmed) {
        return Err("Asset UUIDs are not valid placement references".to_owned());
    }
    if css {
        // Non-network CSS values such as gradients or data URIs are not asset placements.
        return Ok(None);
    }
    if lower.starts_with("data:") {
        return Ok(None);
    }
    Err(format!(
        "Unsupported image source; use a literal asset handle: {trimmed}"
    ))
}

// ---------------------------------------------------------------------------
// HTML
// ---------------------------------------------------------------------------

pub(super) fn find_tag_end(source: &str, from: usize) -> Option<usize> {
    let mut at = from;
    let mut quote: Option<u8> = None;
    while let Some(byte) = source.as_bytes().get(at).copied() {
        match quote {
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(at),
            None => {}
        }
        at += 1;
    }
    None
}

pub(super) fn is_tag_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':' | b'_')
}

pub(super) fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
}

pub(super) fn scan_css(css: &str, base: usize, scan: &mut ScanResult) {
    let mut at = 0usize;
    while at < css.len() {
        if starts_with_ci(css, at, "/*") {
            at = find_ci(css, at.saturating_add(2), "*/")
                .map_or(css.len(), |found| found.saturating_add(2));
            continue;
        }
        let Some(ch) = css.get(at..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        if ch == '"' || ch == '\'' {
            at = skip_quoted(css, at, ch as u8);
            continue;
        }
        if starts_with_ci(css, at, "url(") {
            let mut p = at.saturating_add(4);
            while css.as_bytes().get(p).copied().is_some_and(is_space) {
                p += 1;
            }
            let Some(next) = css.as_bytes().get(p).copied() else {
                break;
            };
            if next == b'"' || next == b'\'' {
                let value_start = p.saturating_add(1);
                let value_end = find_quote(css, value_start, next);
                let value = css.get(value_start..value_end).unwrap_or("");
                match classify_literal(
                    value,
                    base.saturating_add(value_start),
                    base.saturating_add(value_end),
                    true,
                ) {
                    Ok(Some(found)) => scan.refs.push(found),
                    Ok(None) => {}
                    Err(error) => push_error(scan, error),
                }
                at = value_end.saturating_add(1);
                if css.as_bytes().get(at).copied() == Some(b')') {
                    at += 1;
                }
                continue;
            }
            let value_start = p;
            while let Some(byte) = css.as_bytes().get(p).copied() {
                if byte == b')' || is_space(byte) {
                    break;
                }
                p += 1;
            }
            let value = css.get(value_start..p).unwrap_or("");
            match classify_literal(
                value,
                base.saturating_add(value_start),
                base.saturating_add(p),
                true,
            ) {
                Ok(Some(found)) => scan.refs.push(found),
                Ok(None) => {}
                Err(error) => push_error(scan, error),
            }
            at = p.saturating_add(1);
            continue;
        }
        at = at.saturating_add(ch.len_utf8());
    }
}

fn skip_quoted(source: &str, at: usize, quote: u8) -> usize {
    let end = find_quote(source, at.saturating_add(1), quote);
    end.saturating_add(1)
}

fn find_quote(source: &str, from: usize, quote: u8) -> usize {
    let mut at = from;
    while let Some(byte) = source.as_bytes().get(at).copied() {
        if byte == b'\\' && quote != b'\'' && source.as_bytes().get(at.saturating_add(1)).is_some()
        {
            at += 2;
            continue;
        }
        if byte == quote {
            return at;
        }
        at += 1;
    }
    source.len()
}

#[allow(
    clippy::too_many_arguments,
    reason = "tag context and absolute attribute offset are all needed by the scanner"
)]
fn html_attr(
    scan: &mut ScanResult,
    tag: &str,
    attr: &str,
    value: &str,
    value_start: usize,
    value_end: usize,
) {
    let lower_attr = attr.to_ascii_lowercase();
    if tag == "img"
        && matches!(
            lower_attr.as_str(),
            ":src" | "v-bind:src" | "[src]" | "x-bind:src"
        )
    {
        push_error(scan, "Dynamic asset reference is not allowed in img src");
        return;
    }
    if lower_attr == "style" {
        scan_css(value, value_start, scan);
        return;
    }
    if tag != "img" {
        return;
    }
    if lower_attr == "src" {
        match classify_literal(value, value_start, value_end, false) {
            Ok(Some(found)) => scan.refs.push(found),
            Ok(None) => {}
            Err(error) => push_error(scan, error),
        }
    } else if lower_attr == "srcset" && (value.contains("asset:") || value.contains("icon:")) {
        push_error(
            scan,
            "srcset asset references are not supported; use img src",
        );
    }
}

fn scan_html_attrs(attrs: &str, base: usize, tag: &str, scan: &mut ScanResult) {
    let bytes = attrs.as_bytes();
    let mut at = 0usize;
    while at < bytes.len() {
        while bytes
            .get(at)
            .copied()
            .is_some_and(|b| is_space(b) || b == b'/' || b == b'>')
        {
            at += 1;
        }
        if at >= bytes.len() {
            break;
        }
        let name_start = at;
        while let Some(byte) = bytes.get(at).copied() {
            if is_space(byte) || byte == b'=' || byte == b'/' || byte == b'>' {
                break;
            }
            at += 1;
        }
        if at == name_start {
            at += 1;
            continue;
        }
        let name = attrs.get(name_start..at).unwrap_or("");
        while bytes.get(at).copied().is_some_and(is_space) {
            at += 1;
        }
        if bytes.get(at).copied() != Some(b'=') {
            if tag == "img"
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    ":src" | "v-bind:src" | "[src]" | "x-bind:src"
                )
            {
                push_error(scan, "Dynamic asset reference is not allowed in img src");
            }
            continue;
        }
        at += 1;
        while bytes.get(at).copied().is_some_and(is_space) {
            at += 1;
        }
        let Some(next) = bytes.get(at).copied() else {
            break;
        };
        if next == b'"' || next == b'\'' {
            let start = at.saturating_add(1);
            let mut end = start;
            while let Some(byte) = bytes.get(end).copied() {
                if byte == next {
                    break;
                }
                end += 1;
            }
            let value = attrs.get(start..end).unwrap_or("");
            html_attr(
                scan,
                tag,
                name,
                value,
                base.saturating_add(start),
                base.saturating_add(end),
            );
            at = end.saturating_add(1);
        } else {
            let start = at;
            while let Some(byte) = bytes.get(at).copied() {
                if is_space(byte) || byte == b'>' {
                    break;
                }
                at += 1;
            }
            let value = attrs.get(start..at).unwrap_or("");
            html_attr(
                scan,
                tag,
                name,
                value,
                base.saturating_add(start),
                base.saturating_add(at),
            );
        }
    }
}

pub(crate) fn scan_html(body: &str) -> ScanResult {
    let mut scan = ScanResult::default();
    let mut at = 0usize;
    while at < body.len() {
        let Some(rest) = body.get(at..) else {
            break;
        };
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch != '<' {
            at = at.saturating_add(ch.len_utf8());
            continue;
        }
        if body.get(at..).is_some_and(|s| s.starts_with("<!--")) {
            at = body
                .get(at.saturating_add(4)..)
                .and_then(|rest| rest.find("-->"))
                .map_or(body.len(), |found| {
                    at.saturating_add(4).saturating_add(found).saturating_add(3)
                });
            continue;
        }
        if body
            .get(at..)
            .is_some_and(|s| s.starts_with("<!") || s.starts_with("<?"))
        {
            at = find_tag_end(body, at.saturating_add(2)).map_or(body.len(), |end| end + 1);
            continue;
        }
        let closing = body.get(at..).is_some_and(|s| s.starts_with("</"));
        let name_start = at.saturating_add(if closing { 2 } else { 1 });
        let mut name_end = name_start;
        while body
            .as_bytes()
            .get(name_end)
            .copied()
            .is_some_and(is_tag_name_byte)
        {
            name_end += 1;
        }
        if name_end == name_start {
            at += 1;
            continue;
        }
        let name = body
            .get(name_start..name_end)
            .unwrap_or("")
            .to_ascii_lowercase();
        let Some(tag_end) = find_tag_end(body, name_end) else {
            break;
        };
        if closing {
            at = tag_end.saturating_add(1);
            continue;
        }
        let attrs = body.get(name_end..tag_end).unwrap_or("");
        if matches!(
            name.as_str(),
            "script" | "style" | "textarea" | "code" | "pre" | "template"
        ) {
            let close_marker = format!("</{name}");
            let close_at =
                find_ci(body, tag_end.saturating_add(1), &close_marker).unwrap_or(body.len());
            if name == "style" {
                let css = body.get(tag_end.saturating_add(1)..close_at).unwrap_or("");
                scan_css(css, tag_end.saturating_add(1), &mut scan);
            }
            at = if close_at >= body.len() {
                body.len()
            } else {
                close_at
            };
            continue;
        }
        scan_html_attrs(attrs, name_end, &name, &mut scan);
        at = tag_end.saturating_add(1);
    }
    scan
}

pub(crate) fn scan_react(body: &str) -> ScanResult {
    super::source_refs_react::scan_react(body)
}

/// Handles embedded in source that does not support asset placement (Mermaid, runnable code, SVG).
pub(crate) fn unsupported_asset_refs(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for needle in ["asset:a", "icon:lucide/"] {
        let mut from = 0usize;
        while let Some(at) = body.get(from..).and_then(|rest| rest.find(needle)) {
            let start = from.saturating_add(at);
            let after = body.get(start.saturating_add(needle.len())..).unwrap_or("");
            let valid = if needle == "asset:a" {
                after
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_digit() && ch != '0')
            } else {
                after
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
            };
            if valid {
                let end = body
                    .get(start..)
                    .map(|rest| {
                        rest.char_indices()
                            .take_while(|(_, ch)| {
                                ch.is_ascii_alphanumeric() || matches!(ch, ':' | '/' | '-' | '_')
                            })
                            .map(|(index, ch)| index.saturating_add(ch.len_utf8()))
                            .last()
                            .unwrap_or(needle.len())
                    })
                    .unwrap_or(needle.len());
                let handle = body
                    .get(start..start.saturating_add(end))
                    .unwrap_or(needle)
                    .to_owned();
                if !out.iter().any(|existing| existing == &handle) {
                    out.push(handle);
                }
            }
            from = start.saturating_add(needle.len());
        }
    }
    out
}

fn scan_markdown(body: &str) -> ScanResult {
    let mut scan = ScanResult::default();
    for image in agents_sandbox::scan_image_destinations(body) {
        let trimmed = image.dest.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with("asset:") && !lower.starts_with("icon:") {
            // Ordinary Markdown images keep the renderer's own URL/CSP policy.
            continue;
        }
        let Some((start, end)) = image.span else {
            push_error(
                &mut scan,
                "Reference-style image asset references are not supported; use ![alt](asset:aN)",
            );
            continue;
        };
        match classify_literal(trimmed, start, end, false) {
            Ok(Some(found)) => scan.refs.push(found),
            Ok(None) => {}
            Err(error) => push_error(&mut scan, error),
        }
    }
    scan
}

fn scan_deck(body: &str) -> ScanResult {
    let mut scan = ScanResult::default();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return scan;
    };
    let Some(slides) = value.get("slides").and_then(serde_json::Value::as_array) else {
        return scan;
    };
    for (index, slide) in slides.iter().enumerate() {
        let Some(visual) = slide.get("visual") else {
            continue;
        };
        if visual.is_null() {
            continue;
        }
        let Some(object) = visual.as_object() else {
            push_error(
                &mut scan,
                format!("Slide {} visual must be an object", index + 1),
            );
            continue;
        };
        let Some(raw_ref) = object.get("ref") else {
            push_error(
                &mut scan,
                format!("Slide {} visual is missing ref", index + 1),
            );
            continue;
        };
        let Some(reference) = raw_ref.as_str() else {
            push_error(
                &mut scan,
                format!("Slide {} visual ref must be a string", index + 1),
            );
            continue;
        };
        let trimmed = reference.trim();
        match classify_literal(trimmed, 0, 0, false) {
            Ok(Some(found)) => scan.refs.push(found),
            Ok(None) => push_error(
                &mut scan,
                format!(
                    "Unsupported slide visual reference; use an asset handle or built-in key: {trimmed}"
                ),
            ),
            Err(error) => push_error(&mut scan, error),
        }
    }
    scan
}

pub(crate) fn scan_kind(kind: &str, body: &str) -> ScanResult {
    match kind {
        "html" => scan_html(body),
        "react" => scan_react(body),
        "markdown" => scan_markdown(body),
        "deck" => scan_deck(body),
        _ => ScanResult::default(),
    }
}

pub(crate) fn used_handles(kind: &str, body: &str) -> UsedHandles {
    let scan = scan_kind(kind, body);
    let mut handles = Vec::new();
    for found in &scan.refs {
        push_unique(&mut handles, found.target.handle().to_owned());
    }
    for icon in &scan.imported_icons {
        push_unique(&mut handles, icon.clone());
    }
    UsedHandles { handles }
}

pub(crate) fn rewrite_refs(
    body: &str,
    refs: &[FoundRef],
    data_uris: &HashMap<String, String>,
) -> Result<String, Vec<String>> {
    let mut ordered: Vec<&FoundRef> = refs.iter().collect();
    ordered.sort_by_key(|found| found.start);
    let mut errors = Vec::new();
    let mut out = String::with_capacity(body.len());
    let mut cursor = 0usize;
    for found in ordered {
        if found.start < cursor || found.end < found.start || found.end > body.len() {
            errors.push("Overlapping or invalid asset reference span".to_owned());
            continue;
        }
        let Some(uri) = data_uris.get(found.handle()) else {
            errors.push(format!("No resolved media for {}", found.handle()));
            continue;
        };
        out.push_str(body.get(cursor..found.start).unwrap_or(""));
        out.push_str(uri);
        cursor = found.end;
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    out.push_str(body.get(cursor..).unwrap_or(""));
    Ok(out)
}

pub(crate) fn apply_resolved_refs(
    kind: &str,
    body: &str,
    scan: &ScanResult,
    data_uris: &HashMap<String, String>,
) -> Result<String, Vec<String>> {
    if !scan.errors.is_empty() {
        return Err(scan.errors.clone());
    }
    match kind {
        "html" | "react" | "markdown" => rewrite_refs(body, &scan.refs, data_uris),
        // Decks keep their JSON intact; the renderer consumes the resolved media map keyed by ref.
        "deck" => Ok(body.to_owned()),
        _ => Ok(body.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uris() -> HashMap<String, String> {
        let mut map = HashMap::new();
        map.insert(
            "asset:a1".to_owned(),
            "data:image/png;base64,AAA".to_owned(),
        );
        map.insert(
            "asset:a2".to_owned(),
            "data:image/png;base64,BBB".to_owned(),
        );
        map.insert(
            "icon:lucide/search".to_owned(),
            catalog::icon_data_uri("icon:lucide/search").unwrap_or_default(),
        );
        map
    }

    #[test]
    fn html_reads_only_literal_img_and_css_placements() {
        let body = r#"<html><body>
            <p>asset:a1 is literal text</p>
            <code><img src="asset:a1"></code>
            <!-- <img src="asset:a1"> -->
            <script>const s = "<img src='asset:a1'>"; const c = "url(asset:a1)";</script>
            <img src="asset:a1" alt="logo">
            <div style="background: url('asset:a2')"></div>
            <style>.x { background-image: url("asset:a2"); } /* url(asset:a1) */</style>
            <img src="icon:lucide/search" alt="">
        </body></html>"#;
        let scan = scan_html(body);
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        let handles: Vec<&str> = scan.refs.iter().map(FoundRef::handle).collect();
        assert_eq!(
            handles,
            vec!["asset:a1", "asset:a2", "asset:a2", "icon:lucide/search"]
        );
        let rewritten = rewrite_refs(body, &scan.refs, &uris()).unwrap_or_default();
        assert!(rewritten.contains("<p>asset:a1 is literal text</p>"));
        assert!(rewritten.contains("<code><img src=\"asset:a1\"></code>"));
        assert!(rewritten.contains("<!-- <img src=\"asset:a1\"> -->"));
        assert!(rewritten.contains("const s = \"<img src='asset:a1'>\""));
        assert!(rewritten.contains("src=\"data:image/png;base64,AAA\""));
        assert!(rewritten.contains("url('data:image/png;base64,BBB')"));
        assert!(rewritten.contains(&format!(
            "src=\"{}\"",
            catalog::icon_data_uri("icon:lucide/search").unwrap_or_default()
        )));
    }

    #[test]
    fn html_rejects_unknown_handles_external_urls_and_dynamic_values() {
        for (fixture, contains) in [
            ("<img src=\"asset:a0\">", "Invalid asset handle"),
            ("<img src=\"https://evil.test/x.png\">", "External URLs"),
            ("<img src=\"asset:a${n}\">", "Dynamic asset"),
            (
                "<div style=\"background:url(https://evil.test/x)\"></div>",
                "External URLs",
            ),
            (
                "<img src=\"icon:lucide/not-real\">",
                "Unknown built-in icon",
            ),
            (
                "<img src=\"018f5f36-1f1f-7c3a-9f5f-123456789abc\">",
                "Asset UUIDs",
            ),
        ] {
            let scan = scan_html(fixture);
            assert!(
                scan.errors.iter().any(|error| error.contains(contains)),
                "{fixture}: {:?}",
                scan.errors
            );
        }
    }

    #[test]
    fn react_reads_literal_jsx_and_allowlisted_named_imports() {
        let body = r#"import { useState } from "react";
import { Search, Users as Team } from "lucide-react";
// asset:a1 <img src="asset:a1" />
/* <img src="asset:a2" /> */
const label = "asset:a1 <img src='asset:a2' />";
export default function App() {
  return <div className="p-4">
    <p>asset:a1 stays text</p>
    <img src="asset:a1" alt="Logo" />
    <img alt="Icon" src='icon:lucide/search' />
    <Search size={16} /><Team />
  </div>;
}"#;
        let scan = scan_react(body);
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        let handles: Vec<&str> = scan.refs.iter().map(FoundRef::handle).collect();
        assert_eq!(handles, vec!["asset:a1", "icon:lucide/search"]);
        assert_eq!(
            scan.imported_icons,
            vec!["icon:lucide/search", "icon:lucide/users"]
        );
        let rewritten = rewrite_refs(body, &scan.refs, &uris()).unwrap_or_default();
        assert!(rewritten.contains("<p>asset:a1 stays text</p>"));
        assert!(rewritten.contains("<img src=\"data:image/png;base64,AAA\" alt=\"Logo\" />"));
    }

    #[test]
    fn markdown_and_deck_scan_only_structured_placements() {
        let markdown = "# Doc\n\n![a](asset:a1)\n\n`![b](asset:a1)`\n\n```md\n![c](asset:a1)\n```\n\n![icon](icon:lucide/search)\n";
        let scan = scan_kind("markdown", markdown);
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        let handles: Vec<&str> = scan.refs.iter().map(FoundRef::handle).collect();
        assert_eq!(handles, vec!["asset:a1", "icon:lucide/search"]);
        let rewritten =
            apply_resolved_refs("markdown", markdown, &scan, &uris()).unwrap_or_default();
        assert!(rewritten.contains("![a](data:image/png;base64,AAA)"));
        assert!(rewritten.contains("`![b](asset:a1)`"));
        assert!(rewritten.contains("![c](asset:a1)"));
        assert!(rewritten.contains("data:image/svg+xml;base64,"));

        let reference_style = "![a][shot]\n\n[shot]: asset:a1\n";
        let scan = scan_kind("markdown", reference_style);
        assert!(
            scan.errors
                .iter()
                .any(|line| line.contains("Reference-style"))
        );

        let deck = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[
            {"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,"visual":{"ref":"asset:a1","alt":""}},
            {"slideNumber":2,"layoutKind":"bullets","heading":"I","bullets":["b"],"speakerNotes":null,"visual":{"ref":"icon:lucide/users","alt":""}}
        ]}"#;
        let scan = scan_kind("deck", deck);
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        let handles: Vec<&str> = scan.refs.iter().map(FoundRef::handle).collect();
        assert_eq!(handles, vec!["asset:a1", "icon:lucide/users"]);

        for (fixture, contains) in [
            ("![x](asset:a0)", "Invalid asset handle"),
            ("![x](icon:lucide/not-real)", "Unknown built-in icon"),
            ("![x][shot]\n\n[shot]: asset:a1\n", "Reference-style"),
        ] {
            let scan = scan_kind("markdown", fixture);
            assert!(
                scan.errors.iter().any(|error| error.contains(contains)),
                "{fixture}: {:?}",
                scan.errors
            );
        }
        let bad_deck = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,"visual":{"ref":"https://evil.test/a.png","alt":""}}]}"#;
        let scan = scan_kind("deck", bad_deck);
        assert!(
            scan.errors
                .iter()
                .any(|error| error.contains("External URLs"))
        );
        let data_deck = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,"visual":{"ref":"data:image/png;base64,AAA","alt":""}}]}"#;
        let scan = scan_kind("deck", data_deck);
        assert!(
            scan.errors
                .iter()
                .any(|error| error.contains("Unsupported slide visual"))
        );
    }

    #[test]
    fn react_rejects_dynamic_img_unknown_icons_network_and_other_modules() {
        for (fixture, contains) in [
            ("export default () => <img src={logo} />;", "Dynamic asset"),
            (
                "import { NotAnIcon } from \"lucide-react\"; export default () => null;",
                "allowlist",
            ),
            (
                "import axios from \"axios\"; export default () => null;",
                "Unsupported import",
            ),
            (
                "export default async () => { await fetch(\"/x\"); return null; };",
                "fetch()",
            ),
            (
                "export default async () => import(\"./x\");",
                "Dynamic import()",
            ),
            (
                "import * as Icons from \"lucide-react\"; export default () => null;",
                "named imports",
            ),
            (
                "export default () => <img src=\"https://evil.test/a.png\" />;",
                "External URLs",
            ),
        ] {
            let scan = scan_react(fixture);
            assert!(
                scan.errors.iter().any(|error| error.contains(contains)),
                "{fixture}: {:?}",
                scan.errors
            );
        }
    }
}
