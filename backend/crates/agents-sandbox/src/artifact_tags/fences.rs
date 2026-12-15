//! Fence classification and the explicit-create fallback. Mirrors the web `fenceArtifactKind`
//! and `splitFences` rules so a fenced answer means the same Prism on both sides.

use agents_prism::PrismKind;

use super::{
    ParsedArtifact, default_title, infer_language, is_deck, kind_slug, normalize_language, word_at,
};
use crate::CodeLanguage;

const SCRIPT_LINES: usize = 15;

fn contains_open_tag(lower: &str, tag: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = lower.get(from..).and_then(|s| s.find(tag)) {
        let at = from + rel;
        let after = lower.get(at + tag.len()..).and_then(|s| s.chars().next());
        if after.is_some_and(|c| c.is_whitespace() || c == '>') {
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
        .is_some_and(|c| c.is_whitespace() || c == '>')
}

fn has_html_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<!doctype html")
        || contains_open_tag(&lower, "<html")
        || contains_open_tag(&lower, "<body")
}

fn contains_export_default(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(rel) = text.get(from..).and_then(|s| s.find("export")) {
        let at = from + rel;
        let mut i = at + 6;
        let ws_start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if i > ws_start
            && text
                .get(i..)
                .is_some_and(|rest| rest.starts_with("default"))
        {
            let end = i + 7;
            let boundary = text
                .get(end..)
                .and_then(|s| s.chars().next())
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            if boundary {
                return true;
            }
        }
        from = at + 6;
    }
    false
}

fn contains_plot_call(text: &str) -> bool {
    text.match_indices("savefig(")
        .any(|(at, _)| word_at(text, at))
        || text
            .match_indices("plt.show(")
            .any(|(at, _)| word_at(text, at))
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
        if i > name_start && bytes.get(i) == Some(&b'(') && word_at(text, at) {
            return true;
        }
        from = at + 8;
    }
    false
}

fn contains_browser_globals(text: &str) -> bool {
    text.match_indices("document.")
        .any(|(at, _)| word_at(text, at))
        || text
            .match_indices("window.")
            .any(|(at, _)| word_at(text, at))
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
    let l = lang.trim().to_ascii_lowercase();
    let text = body.trim();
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
    let language = normalize_language(&l);
    let substantial = text.split('\n').count() >= SCRIPT_LINES;
    if language == Some(CodeLanguage::Python) && (substantial || contains_plot_call(text)) {
        return Some((PrismKind::Code, Some(CodeLanguage::Python)));
    }
    if let Some(language) = language
        && language != CodeLanguage::Python
        && substantial
        && contains_console_call(text)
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
        title: title.trim().to_owned(),
        body: body.to_owned(),
        language,
        language_named,
        incomplete: false,
        saveable: !body.trim().is_empty(),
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
    let title = raw.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

fn fence_title(kind: PrismKind, language: Option<CodeLanguage>, body: &str) -> String {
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

/// When a finished answer has no artifact tag and exactly one fenced block of a supported kind,
/// that block is the Prism an explicit create intent asked for. Two or more candidates yield none.
#[must_use]
pub fn single_fenced_artifact(content: &str) -> Option<ParsedArtifact> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut found: Option<ParsedArtifact> = None;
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
            && !lines
                .get(j)
                .copied()
                .unwrap_or_default()
                .trim_start()
                .starts_with(marker.as_str())
        {
            body.push(lines.get(j).copied().unwrap_or_default());
            j += 1;
        }
        let closed = j < lines.len();
        let source = body.join("\n").trim_end().to_owned();
        if closed && let Some((kind, language)) = fence_artifact_kind(&lang, &source) {
            if found.is_some() {
                return None;
            }
            let title = fence_title(kind, language, &source);
            found = Some(fence_artifact(kind, language, &title, &source, ordinal));
            ordinal += 1;
        }
        i = if closed { j + 1 } else { j };
    }
    found
}
