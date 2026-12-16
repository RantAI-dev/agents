//! Fence classification and the explicit-create fallback. Mirrors the web `fenceArtifactKind`
//! and `splitFences` rules so a fenced answer means the same Prism on both sides.

use agents_prism::PrismKind;

use super::{
    ParsedArtifact, default_title, infer_language, is_deck, kind_slug, normalize_language,
};
use crate::CodeLanguage;

const SCRIPT_LINES: usize = 15;
const SHORT_SCRIPT_LINES: usize = 5;

/// JavaScript `String.prototype.trim()` and `\s` match ECMAScript `WhiteSpace` and
/// `LineTerminator` (including `U+FEFF` and `U+00A0`, excluding `U+0085`).
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// JavaScript RegExp `\w` (without `/u` or `/i`) is strictly ASCII `[A-Za-z0-9_]`.
fn is_js_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn js_word_boundary_before(text: &str, at: usize) -> bool {
    at == 0
        || text
            .get(..at)
            .and_then(|prefix| prefix.chars().next_back())
            .is_none_or(|c| !is_js_word_char(c))
}

fn trim_js(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

fn trim_start_js(s: &str) -> &str {
    s.trim_start_matches(is_js_whitespace)
}

fn trim_end_js(s: &str) -> &str {
    s.trim_end_matches(is_js_whitespace)
}

fn contains_open_tag(lower: &str, tag: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = lower.get(from..).and_then(|s| s.find(tag)) {
        let at = from + rel;
        let after = lower.get(at + tag.len()..).and_then(|s| s.chars().next());
        if after.is_some_and(|c| is_js_whitespace(c) || c == '>') {
            return true;
        }
        from = at + tag.len();
    }
    false
}

fn starts_with_svg(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("<svg") else {
        return false;
    };
    rest.chars()
        .next()
        .is_some_and(|c| is_js_whitespace(c) || c == '>')
}

fn has_html_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<!doctype html")
        || contains_open_tag(&lower, "<html")
        || contains_open_tag(&lower, "<body")
}

fn contains_export_default(text: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = text.get(from..).and_then(|s| s.find("export")) {
        let at = from + rel;
        let after_export = text.get(at + "export".len()..).unwrap_or_default();
        let rest = trim_start_js(after_export);
        if rest.len() < after_export.len()
            && let Some(after_default) = rest.strip_prefix("default")
            && after_default
                .chars()
                .next()
                .is_none_or(|c| !is_js_word_char(c))
        {
            return true;
        }
        from = at + "export".len();
    }
    false
}

fn contains_plot_call(text: &str) -> bool {
    text.match_indices("savefig(")
        .any(|(at, _)| js_word_boundary_before(text, at))
        || text
            .match_indices("plt.show(")
            .any(|(at, _)| js_word_boundary_before(text, at))
}

fn contains_console_call(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(rel) = text.get(from..).and_then(|s| s.find("console.")) {
        let at = from + rel;
        let mut i = at + 8;
        let name_start = i;
        while bytes
            .get(i)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            i += 1;
        }
        if i > name_start && bytes.get(i) == Some(&b'(') && js_word_boundary_before(text, at) {
            return true;
        }
        from = at + 8;
    }
    false
}

/// ECMAScript RegExp `LineTerminator` characters matched by `^`/`$` in multiline mode (`/m`).
fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn has_markdown_heading(text: &str) -> bool {
    text.split(is_js_line_terminator).any(|line| {
        let rest = line
            .strip_prefix("### ")
            .or_else(|| line.strip_prefix("## "))
            .or_else(|| line.strip_prefix("# "));
        rest.and_then(|s| s.chars().next())
            .is_some_and(|c| !is_js_whitespace(c))
    })
}

fn contains_py_open_write(text: &str) -> bool {
    text.match_indices("open(").any(|(at, _)| {
        if !js_word_boundary_before(text, at) {
            return false;
        }
        let after = text.get(at.saturating_add(5)..).unwrap_or_default();
        let args = match after.find(')') {
            Some(end) => after.get(..end).unwrap_or_default(),
            None => after,
        };
        args.as_bytes()
            .windows(3)
            .any(|w| matches!(w, [b'"' | b'\'', b'w' | b'a', b'"' | b'\'']))
    })
}

fn contains_py_output(text: &str) -> bool {
    text.match_indices("print(")
        .any(|(at, _)| js_word_boundary_before(text, at))
        || text.contains(".to_csv(")
        || contains_py_open_write(text)
}

fn contains_write_file_call(text: &str) -> bool {
    text.match_indices("writeFile(")
        .any(|(at, _)| js_word_boundary_before(text, at))
        || text
            .match_indices("writeFileSync(")
            .any(|(at, _)| js_word_boundary_before(text, at))
}

fn contains_js_output(text: &str) -> bool {
    contains_console_call(text) || contains_write_file_call(text)
}

fn contains_browser_globals(text: &str) -> bool {
    text.match_indices("document.")
        .any(|(at, _)| js_word_boundary_before(text, at))
        || text
            .match_indices("window.")
            .any(|(at, _)| js_word_boundary_before(text, at))
}

fn deck_with_slides(body: &str) -> bool {
    if !is_deck(body) {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("slides")
                .and_then(serde_json::Value::as_array)
                .cloned()
        })
        .is_some_and(|slides| !slides.is_empty())
}

/// The Prism a fenced block makes, or `None` when it is only a snippet. The rules match the web
/// `fenceArtifactKind` in `artifacts.ts`.
#[must_use]
pub fn fence_artifact_kind(lang: &str, body: &str) -> Option<(PrismKind, Option<CodeLanguage>)> {
    let l = trim_js(lang).to_ascii_lowercase();
    let text = trim_js(body);
    if text.is_empty() {
        return None;
    }
    if l == "mermaid" {
        return Some((PrismKind::Mermaid, None));
    }
    if l == "svg" || ((l == "xml" || l == "html") && starts_with_svg(text)) {
        return Some((PrismKind::Svg, None));
    }
    if l == "html" && has_html_marker(text) {
        return Some((PrismKind::Html, None));
    }
    if matches!(l.as_str(), "tsx" | "jsx" | "react") && contains_export_default(text) {
        return Some((PrismKind::React, None));
    }
    if l == "json" && deck_with_slides(text) {
        return Some((PrismKind::Deck, None));
    }
    let lines = text.split('\n').count();
    if matches!(l.as_str(), "markdown" | "md") {
        return (lines >= SCRIPT_LINES && has_markdown_heading(text))
            .then_some((PrismKind::Markdown, None));
    }
    let language = normalize_language(&l);
    let substantial = lines >= SCRIPT_LINES;
    // A short script still earns a card when running it shows something.
    let short_script = lines >= SHORT_SCRIPT_LINES;
    if language == Some(CodeLanguage::Python) {
        let shows = contains_plot_call(text) || (short_script && contains_py_output(text));
        return (substantial || shows).then_some((PrismKind::Code, Some(CodeLanguage::Python)));
    }
    if let Some(language) = language
        && (substantial || short_script)
        && contains_js_output(text)
    {
        if contains_browser_globals(text) {
            return None;
        }
        return Some((PrismKind::Code, Some(language)));
    }
    None
}

/// Builds the `ParsedArtifact` for a fence the person or an explicit create intent opened.
#[must_use]
pub fn fence_artifact(
    kind: PrismKind,
    language: Option<CodeLanguage>,
    title: &str,
    body: &str,
    ordinal: i32,
) -> ParsedArtifact {
    let language_named = language.is_some();
    let language = if kind == PrismKind::Code {
        Some(language.unwrap_or_else(|| infer_language(body)))
    } else {
        None
    };
    ParsedArtifact {
        slug: format!("fence-{}-{}", kind_slug(kind), ordinal + 1),
        named_slug: None,
        kind,
        title: trim_js(title).to_owned(),
        body: body.to_owned(),
        language,
        language_named,
        incomplete: false,
        saveable: !trim_js(body).is_empty(),
        unnamed: true,
        ordinal,
        from_fence: true,
    }
}

fn fence_open(line: &str) -> Option<(String, String)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < 3 && bytes.get(i) == Some(&b' ') {
        i += 1;
    }
    let marker = bytes.get(i).copied()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let start = i;
    while bytes.get(i) == Some(&marker) {
        i += 1;
    }
    if i - start < 3 {
        return None;
    }
    let run = line.get(start..i)?.to_owned();
    while bytes.get(i).is_some_and(|b| *b == b' ' || *b == b'\t') {
        i += 1;
    }
    let lang_start = i;
    while bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'+' | b'-'))
    {
        i += 1;
    }
    let lang = line.get(lang_start..i)?.to_owned();
    Some((run, lang))
}

fn html_title(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let start = lower.find("<title>")?;
    let content_start = start + "<title>".len();
    let rest = lower.get(content_start..)?;
    let end_rel = rest.find("</title>")?;
    let raw = body.get(content_start..content_start + end_rel)?;
    if raw.is_empty() || raw.contains('<') || raw.chars().count() > 80 {
        return None;
    }
    let title = trim_js(raw);
    (!title.is_empty()).then(|| title.to_owned())
}

fn markdown_heading_title(body: &str) -> Option<String> {
    for line in body.split(is_js_line_terminator) {
        let Some(rest) = line
            .strip_prefix("### ")
            .or_else(|| line.strip_prefix("## "))
            .or_else(|| line.strip_prefix("# "))
        else {
            continue;
        };
        if rest.is_empty() || rest.chars().count() > 80 {
            continue;
        }
        let title = trim_js(rest);
        return (!title.is_empty()).then(|| title.to_owned());
    }
    None
}

fn fence_title(kind: PrismKind, language: Option<CodeLanguage>, body: &str) -> String {
    if kind == PrismKind::Markdown
        && let Some(heading) = markdown_heading_title(body)
    {
        return heading;
    }
    if let Some(title) = html_title(body) {
        return title;
    }
    match language {
        Some(CodeLanguage::Python) => "Python Script".to_owned(),
        Some(CodeLanguage::Javascript) => "JavaScript Script".to_owned(),
        Some(CodeLanguage::Typescript) => "TypeScript Script".to_owned(),
        None => default_title(kind).to_owned(),
    }
}

/// Every qualifying closed fenced block in a finished answer, in order, with web-matching
/// ordinals.
#[must_use]
pub fn fenced_artifacts(content: &str) -> Vec<ParsedArtifact> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out: Vec<ParsedArtifact> = Vec::new();
    let mut ordinal = 0_i32;
    let mut i = 0;
    while i < lines.len() {
        let Some((marker, lang)) = fence_open(lines.get(i).copied().unwrap_or_default()) else {
            i += 1;
            continue;
        };
        let mut body: Vec<&str> = Vec::new();
        let mut j = i + 1;
        while j < lines.len()
            && !trim_start_js(lines.get(j).copied().unwrap_or_default())
                .starts_with(marker.as_str())
        {
            body.push(lines.get(j).copied().unwrap_or_default());
            j += 1;
        }
        let closed = j < lines.len();
        let source = trim_end_js(&body.join("\n")).to_owned();
        if closed && let Some((kind, language)) = fence_artifact_kind(&lang, &source) {
            let title = fence_title(kind, language, &source);
            out.push(fence_artifact(kind, language, &title, &source, ordinal));
            ordinal += 1;
        }
        i = if closed { j + 1 } else { j };
    }
    out
}

/// When a finished answer has no artifact tag and exactly one fenced block of a supported kind,
/// that block is the Prism an explicit create intent asked for. Two or more candidates yield none.
#[must_use]
pub fn single_fenced_artifact(content: &str) -> Option<ParsedArtifact> {
    let mut found = fenced_artifacts(content);
    if found.len() == 1 { found.pop() } else { None }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{fenced_artifacts, kind_slug};

    #[test]
    fn fence_fixture_cases_match_the_web_parser() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/artifact-tags.json");
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!raw.is_empty(), "fixture missing at {path:?}");
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let cases = doc
            .get("fence_cases")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!cases.is_empty(), "fence_cases must not be empty");
        for case in &cases {
            let name = case.get("name").and_then(Value::as_str).unwrap_or("?");
            let content = case
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let expected = case
                .get("artifacts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let actual = fenced_artifacts(content);
            assert_eq!(actual.len(), expected.len(), "fence case {name}: count");
            for (got, want) in actual.iter().zip(expected.iter()) {
                assert_eq!(
                    kind_slug(got.kind),
                    want.get("kind").and_then(Value::as_str).unwrap_or_default(),
                    "fence case {name} kind"
                );
                assert_eq!(
                    got.language.map(|l| l.as_str()),
                    want.get("language").and_then(Value::as_str),
                    "fence case {name} language"
                );
                assert_eq!(
                    i64::from(got.ordinal),
                    want.get("ordinal").and_then(Value::as_i64).unwrap_or(-1),
                    "fence case {name} ordinal"
                );
                if let Some(title) = want.get("title").and_then(Value::as_str) {
                    assert_eq!(got.title, title, "fence case {name} title");
                }
            }
        }
    }
}
