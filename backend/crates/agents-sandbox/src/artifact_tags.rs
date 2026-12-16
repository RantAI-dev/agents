//! Pure `<rantai-artifact>` tag parsing for a finished answer, ported from the web parser.
//!
//! No I/O: the same cases in `tests/fixtures/artifact-tags.json` run against the TypeScript
//! parser in the browser, the server, and the nightly eval, so a tag means one thing in all.
//! The closing-tag scanner's language rule is documented in `artifact_tags/close.rs`; the web
//! parser must mirror it.

use std::collections::HashMap;

use agents_prism::PrismKind;

use crate::CodeLanguage;

const NAME: &str = "<rantai-artifact";
const CLOSE: &str = "</rantai-artifact>";

mod close;
mod fences;

pub use fences::{fence_artifact, fence_artifact_kind, single_fenced_artifact};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagSpan {
    pub start: usize,
    pub end: usize,
    pub attrs: String,
    pub body: String,
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedArtifact {
    /// Slugified tag id, or a generated `kind-N` when the tag named none.
    pub slug: String,
    pub named_slug: Option<String>,
    pub kind: PrismKind,
    pub title: String,
    pub body: String,
    pub language: Option<CodeLanguage>,
    /// The language was named (attribute, kind or fence), not inferred from the source.
    pub language_named: bool,
    pub incomplete: bool,
    /// Closed and non-empty: an empty closed tag stays in the list and ordinal count for old
    /// stored answers, but never saves.
    pub saveable: bool,
    pub unnamed: bool,
    pub ordinal: i32,
    pub from_fence: bool,
}

fn byte_at(bytes: &[u8], index: usize) -> Option<u8> {
    bytes.get(index).copied()
}

fn str_slice(text: &str, range: std::ops::Range<usize>) -> &str {
    text.get(range).unwrap_or_default()
}

fn partial_suffix_len(text: &str, token: &str) -> usize {
    let text_chars: Vec<(usize, char)> = text.char_indices().collect();
    let max_n = text_chars
        .len()
        .min(token.chars().count().saturating_sub(1));
    for n in (1..=max_n).rev() {
        let start = text_chars.len() - n;
        let Some(&(byte, _)) = text_chars.get(start) else {
            continue;
        };
        let suffix = str_slice(text, byte..text.len());
        if token.starts_with(&suffix.to_lowercase()) {
            return suffix.len();
        }
    }
    0
}

/// A fence line for the tag scanner: up to three spaces, then a run of backticks or tildes.
fn fence_line(line: &str) -> Option<(String, String)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < 3 && byte_at(bytes, i) == Some(b' ') {
        i += 1;
    }
    let marker = byte_at(bytes, i)?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let start = i;
    while byte_at(bytes, i) == Some(marker) {
        i += 1;
    }
    if i - start < 3 {
        return None;
    }
    Some((
        str_slice(line, start..i).to_owned(),
        str_slice(line, i..line.len()).to_owned(),
    ))
}

/// The first backtick run on `line` outside every span, as (offset, length).
fn first_open_run(line: &str, spans: &[(usize, usize)]) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    // Spans come in order, so one pointer keeps this linear in the line.
    let mut spans = spans.iter().peekable();
    let mut i = 0;
    while i < bytes.len() {
        if byte_at(bytes, i) != Some(b'`') {
            i += 1;
            continue;
        }
        let n = bytes
            .get(i..)
            .map_or(0, |r| r.iter().take_while(|&&b| b == b'`').count());
        while spans.next_if(|&&(_, b)| b <= i).is_some() {}
        if !spans.peek().is_some_and(|&&(a, _)| a < i + n) {
            return Some((i, n));
        }
        i += n;
    }
    None
}

/// Where the next backtick run of exactly `n` starts after `from`, within the paragraph: a blank
/// line or a fence line ends the search (CommonMark code spans).
fn span_close_after(content: &str, from: usize, n: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut k = from;
    while k < bytes.len() {
        match byte_at(bytes, k) {
            Some(b'`') => {
                let m = bytes
                    .get(k..)
                    .map_or(0, |r| r.iter().take_while(|&&b| b == b'`').count());
                if m == n {
                    return Some(k);
                }
                k += m;
            }
            Some(b'\n') => {
                let rest = str_slice(content, k + 1..content.len());
                let line = rest.split('\n').next().unwrap_or_default();
                if line.trim().is_empty() || fence_line(line).is_some() {
                    return None;
                }
                k += 1;
            }
            _ => k += 1,
        }
    }
    None
}

/// Code spans on one line, mirroring /(`+)(?!`).*?[^`]\1(?!`)/g without a regex engine.
fn code_spans(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if byte_at(bytes, i) != Some(b'`') {
            i += 1;
            continue;
        }
        let run_start = i;
        while byte_at(bytes, i) == Some(b'`') {
            i += 1;
        }
        let run_len = i - run_start;
        let content_start = i;
        let mut found = None;
        let mut j = content_start;
        while j < bytes.len() {
            if byte_at(bytes, j) == Some(b'`') {
                let close_start = j;
                let mut k = j;
                while byte_at(bytes, k) == Some(b'`') {
                    k += 1;
                }
                if k - close_start == run_len
                    && close_start > content_start
                    && byte_at(bytes, close_start - 1) != Some(b'`')
                {
                    found = Some((run_start, k));
                    break;
                }
                j = k;
            } else {
                j += 1;
            }
        }
        match found {
            Some(span) => {
                i = span.1;
                spans.push(span);
            }
            None => {
                // No match from here: the regex engine advances one char and may match a later run.
                i = run_start + 1;
            }
        }
    }
    spans
}

fn is_blockquote_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < 3 && byte_at(bytes, i) == Some(b' ') {
        i += 1;
    }
    byte_at(bytes, i) == Some(b'>')
}

fn is_indented_code_line(line: &str) -> bool {
    line.starts_with('\t') || line.starts_with("    ")
}

fn previous_line_is_blank(content: &str, line_start: usize) -> bool {
    if line_start == 0 {
        return true;
    }
    let before = str_slice(content, 0..line_start.saturating_sub(1));
    let prev_start = before.rfind('\n').map_or(0, |i| i + 1);
    str_slice(before, prev_start..before.len())
        .trim()
        .is_empty()
}

fn find_open_tag(content: &str, from: usize) -> Option<usize> {
    let mut fence: Option<String> = None;
    let mut in_indented_code = false;
    let mut prev_blank = previous_line_is_blank(content, from);
    let mut at = from;
    while at < content.len() {
        let stop = str_slice(content, at..content.len())
            .find('\n')
            .map_or(content.len(), |rel| at + rel);
        let line = str_slice(content, at..stop);
        let line_start = at == 0 || str_slice(content, 0..at).ends_with('\n');
        let mark = if line_start { fence_line(line) } else { None };
        if let Some(current) = &fence {
            if let Some((run, rest)) = &mark
                && run.starts_with(current.as_str())
                && rest.trim().is_empty()
            {
                fence = None;
            }
        } else if let Some((run, _rest)) = mark {
            fence = Some(run);
            in_indented_code = false;
        } else if line_start && is_blockquote_line(line) {
            in_indented_code = false;
        } else if line_start && is_indented_code_line(line) && (prev_blank || in_indented_code) {
            // Four spaces or a tab after a blank line is a Markdown indented code block.
            in_indented_code = true;
        } else {
            if line_start && !line.trim().is_empty() {
                in_indented_code = false;
            }
            let spans = code_spans(line);
            // A run left open on its line can close later in the paragraph; the tags between are
            // examples, and the search resumes after the closing run.
            let cross = first_open_run(line, &spans)
                .and_then(|(p, n)| span_close_after(content, stop, n).map(|c| (at + p, c + n)));
            // With its line break, so a name alone on its line counts.
            let hay_end = cross.map_or((stop + 1).min(content.len()), |(p, _)| p);
            let hay = str_slice(content, at..hay_end);
            let mut search = 0;
            while let Some(rel) =
                find_ascii_case_insensitive(str_slice(hay, search..hay.len()), NAME)
            {
                let idx = search + rel;
                let after = hay.get(idx + NAME.len()..).and_then(|s| s.chars().next());
                let boundary =
                    matches!(after, Some(c) if c.is_whitespace() || c == '/' || c == '>');
                if boundary && !spans.iter().any(|&(a, b)| idx > a && idx < b) {
                    return Some(at + idx);
                }
                search = idx + 1;
            }
            if let Some((_, resume)) = cross {
                prev_blank = false;
                at = resume;
                continue;
            }
        }
        prev_blank = line.trim().is_empty();
        at = stop + 1;
    }
    None
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hay = haystack.as_bytes();
    let need = needle.as_bytes();
    if need.is_empty() || hay.len() < need.len() {
        return None;
    }
    let mut i = 0;
    while i + need.len() <= hay.len() {
        if hay
            .get(i..i + need.len())
            .is_some_and(|part| part.eq_ignore_ascii_case(need))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn open_tag_end(content: &str, from: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut quote = 0_u8;
    let mut i = from;
    while i < bytes.len() {
        let Some(c) = byte_at(bytes, i) else {
            break;
        };
        if quote != 0 {
            if c == quote || c == b'\n' {
                quote = 0;
            }
        } else if c == b'>' {
            return Some(i);
        } else if c == b'"' || c == b'\'' {
            // A quote opens a value only just after `=` (whitespace allowed between); the web
            // regex looks back at most 4 chars, beyond which fixtures never separate them.
            let mut j = i;
            while j > from && byte_at(bytes, j - 1).is_some_and(|b| b.is_ascii_whitespace()) {
                j -= 1;
            }
            if j > from && byte_at(bytes, j - 1) == Some(b'=') {
                quote = c;
            }
        }
        i += 1;
    }
    None
}

/// The next tag at or after `from`, or `None` when only prose is left.
pub fn next_tag(content: &str, from: usize) -> Option<TagSpan> {
    let start = find_open_tag(content, from)?;
    let head = start + NAME.len();
    let Some(tag_end) = open_tag_end(content, head) else {
        return Some(TagSpan {
            start,
            end: content.len(),
            attrs: str_slice(content, head..content.len()).to_owned(),
            body: String::new(),
            closed: false,
        });
    };
    let attrs = str_slice(content, head..tag_end).to_owned();
    if attrs.ends_with('/') {
        return Some(TagSpan {
            start,
            end: tag_end + 1,
            attrs,
            body: String::new(),
            closed: true,
        });
    }
    let scan = close::CloseScan::for_attrs(&attrs, content, tag_end + 1);
    match close::find_close(content, tag_end + 1, scan) {
        Some((close_start, close_end)) => Some(TagSpan {
            start,
            end: close_end,
            attrs,
            body: str_slice(content, tag_end + 1..close_start).to_owned(),
            closed: true,
        }),
        None => {
            let rest = str_slice(content, tag_end + 1..content.len());
            let cut = rest.len() - partial_suffix_len(rest, CLOSE);
            Some(TagSpan {
                start,
                end: content.len(),
                attrs,
                body: str_slice(rest, 0..cut).to_owned(),
                closed: false,
            })
        }
    }
}

fn decode_entities(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn parse_attributes(raw: &str) -> HashMap<String, String> {
    let bytes = raw.as_bytes();
    let mut out: HashMap<String, String> = HashMap::new();
    let mut i = 0;
    while i < bytes.len() {
        while byte_at(bytes, i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        if !byte_at(bytes, i).is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b':') {
            i += 1;
            continue;
        }
        while byte_at(bytes, i)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        {
            i += 1;
        }
        let name = str_slice(raw, name_start..i).to_lowercase();
        while byte_at(bytes, i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        if byte_at(bytes, i) != Some(b'=') {
            continue;
        }
        i += 1;
        while byte_at(bytes, i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        let quote_byte = byte_at(bytes, i);
        let value = if matches!(quote_byte, Some(b'"') | Some(b'\'')) {
            let quote = quote_byte.unwrap_or_default();
            i += 1;
            let value_start = i;
            while byte_at(bytes, i).is_some_and(|b| b != quote) {
                i += 1;
            }
            let v = str_slice(raw, value_start..i);
            if i < bytes.len() {
                i += 1;
            }
            v.to_owned()
        } else {
            let value_start = i;
            while byte_at(bytes, i)
                .is_some_and(|b| !b.is_ascii_whitespace() && b != b'"' && b != b'\'' && b != b'>')
            {
                i += 1;
            }
            str_slice(raw, value_start..i).to_owned()
        };
        out.insert(name, decode_entities(&value));
    }
    out
}

/// FNV-1a 64-bit: a tiny dependency-free stable digest for keeping truncated slugs distinct.
fn short_hash(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

pub fn slugify(value: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in value.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            last_dash = ch == '-';
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 64 {
        return chars.into_iter().collect();
    }
    let digest = short_hash(value);
    let prefix: String = chars
        .into_iter()
        .take(64 - digest.len() - 1)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned();
    format!("{prefix}-{digest}")
}

fn fence_match(line: &str) -> Option<(String, String)> {
    // /^\s*(`{3,}|~{3,})\s*(.*)$/ from the web `unwrapFence`.
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let run_len = trimmed.chars().take_while(|c| *c == marker).count();
    if run_len < 3 {
        return None;
    }
    let rest = str_slice(trimmed, run_len * marker.len_utf8()..trimmed.len());
    Some((
        str_slice(trimmed, 0..run_len * marker.len_utf8()).to_owned(),
        rest.trim_start().to_owned(),
    ))
}

/// Models often wrap the whole body in a fence; a document that merely starts with one keeps it.
pub fn unwrap_fence(body: &str) -> String {
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut text = normalized.as_str();
    loop {
        let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
        let after = str_slice(text, lead..text.len());
        if let Some(stripped) = after.strip_prefix('\n') {
            text = stripped;
        } else {
            break;
        }
    }
    let text = text.trim_end();
    let lines: Vec<&str> = text.split('\n').collect();
    if fence_match(lines.first().copied().unwrap_or_default()).is_none() {
        return text.to_owned();
    }
    let mut depth: i32 = 0;
    for (i, line) in lines.iter().enumerate() {
        let Some((_run, info)) = fence_match(line) else {
            continue;
        };
        depth += if i == 0 || !info.is_empty() { 1 } else { -1 };
        if depth == 0 {
            return if i == lines.len() - 1 {
                lines.get(1..lines.len() - 1).unwrap_or_default().join("\n")
            } else {
                text.to_owned()
            };
        }
    }
    // An opening fence with no matching close is source, not a wrapper to strip.
    text.to_owned()
}

fn normalize_language(value: &str) -> Option<CodeLanguage> {
    match value.trim().to_ascii_lowercase().as_str() {
        "python" | "py" => Some(CodeLanguage::Python),
        "javascript" | "js" | "mjs" => Some(CodeLanguage::Javascript),
        "typescript" | "ts" => Some(CodeLanguage::Typescript),
        _ => None,
    }
}

fn word_at(text: &str, index: usize) -> bool {
    // `\b` before the word at `index`: previous char absent or non-word.
    index == 0
        || !str_slice(text, 0..index)
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn js_module(body: &str) -> bool {
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("import") {
            let ok = rest.starts_with([' ', '\t', '"', '\'', '{', '*'])
                || rest.starts_with("type ")
                || rest
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$');
            if ok {
                return true;
            }
        }
        if let Some(rest) = t.strip_prefix("export")
            && rest.starts_with(|c: char| c.is_whitespace())
        {
            return true;
        }
    }
    body.match_indices("require(")
        .any(|(i, _)| word_at(body, i))
}

fn pythonish(body: &str) -> bool {
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("import")
            && rest
                .trim_start()
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
        {
            return true;
        }
        if t.starts_with("from ") && t.contains(" import") {
            return true;
        }
        if t.starts_with("def ") || t.starts_with("async def ") {
            return true;
        }
    }
    body.match_indices("print(").any(|(i, _)| word_at(body, i))
}

fn has_types(body: &str) -> bool {
    for needle in [
        ": string",
        ":string",
        ": number",
        ":number",
        ": boolean",
        ":boolean",
    ] {
        if body.contains(needle) {
            return true;
        }
    }
    for line in body.lines() {
        let t = line.trim_start();
        if close::starts_ts_decl(t, 0) {
            return true;
        }
    }
    false
}

/// The runtime of a script that names none. Only for old sources: new ones carry their language.
pub fn infer_language(body: &str) -> CodeLanguage {
    let module = js_module(body);
    if !module && pythonish(body) {
        return CodeLanguage::Python;
    }
    if has_types(body) {
        return CodeLanguage::Typescript;
    }
    let jsy = body
        .lines()
        .any(|line| close::starts_js_line(line.trim_start(), 0))
        || body.contains("console.");
    if module || jsy {
        return CodeLanguage::Javascript;
    }
    CodeLanguage::Python
}

fn is_deck(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.get("title").is_some_and(|t| t.is_string())
        && obj
            .get("slides")
            .and_then(|s| s.as_array())
            .is_some_and(|slides| slides.iter().all(|s| s.is_object()))
}

fn is_mermaid(body: &str) -> bool {
    let mut rest = body.trim_start();
    while let Some(after) = rest.strip_prefix("%%") {
        match after.find('\n') {
            Some(nl) => rest = str_slice(after, nl + 1..after.len()).trim_start(),
            None => return false,
        }
    }
    [
        "graph",
        "flowchart",
        "sequenceDiagram",
        "classDiagram",
        "stateDiagram",
        "erDiagram",
        "gantt",
        "pie",
        "mindmap",
        "timeline",
        "journey",
    ]
    .iter()
    .any(|kw| {
        rest.starts_with(kw)
            && !str_slice(rest, kw.len()..rest.len())
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

fn kind_of(named: &str, body: &str, language: Option<&str>) -> PrismKind {
    match named {
        "react" | "tsx" | "jsx" => return PrismKind::React,
        "html" => return PrismKind::Html,
        "svg" => return PrismKind::Svg,
        "mermaid" => return PrismKind::Mermaid,
        "deck" | "slides" | "presentation" => return PrismKind::Deck,
        "markdown" | "md" | "document" => return PrismKind::Markdown,
        "code" | "python" | "py" | "javascript" | "js" | "typescript" | "ts" => {
            return PrismKind::Code;
        }
        _ => {}
    }
    let trimmed = body.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<svg") {
        return PrismKind::Svg;
    }
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return PrismKind::Html;
    }
    if is_deck(body) {
        return PrismKind::Deck;
    }
    if is_mermaid(body) {
        return PrismKind::Mermaid;
    }
    if body
        .lines()
        .any(|line| line.trim_start().starts_with("export default"))
    {
        return PrismKind::React;
    }
    if language.is_some_and(|lang| normalize_language(lang).is_some()) {
        PrismKind::Code
    } else {
        PrismKind::Markdown
    }
}

pub fn default_title(kind: PrismKind) -> &'static str {
    match kind {
        PrismKind::React => "React App",
        PrismKind::Html => "HTML Page",
        PrismKind::Svg => "SVG Graphic",
        PrismKind::Mermaid => "Mermaid Diagram",
        PrismKind::Deck => "Slide Deck",
        PrismKind::Markdown => "Document",
        PrismKind::Code => "Code",
    }
}

fn fence_language(raw_body: &str) -> Option<String> {
    // /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/ on the raw body.
    let t = raw_body.trim_start();
    let marker = t.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let run = t.chars().take_while(|c| *c == marker).count();
    if run < 3 {
        return None;
    }
    let rest = str_slice(t, run * marker.len_utf8()..t.len()).trim_start();
    let lang: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '+' || *c == '-')
        .collect();
    (!lang.is_empty()).then_some(lang)
}

fn artifact_from_tag(span: &TagSpan, ordinal: i32) -> ParsedArtifact {
    let attrs = parse_attributes(&span.attrs);
    let body = unwrap_fence(&span.body);
    let fence_lang = fence_language(&span.body);
    let named = attrs
        .get("kind")
        .or_else(|| attrs.get("type"))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let kind = kind_of(
        &named,
        &body,
        attrs
            .get("language")
            .or(fence_lang.as_ref())
            .map(String::as_str),
    );
    let named_language = attrs
        .get("language")
        .and_then(|s| normalize_language(s))
        .or_else(|| normalize_language(&named))
        .or_else(|| fence_lang.as_deref().and_then(normalize_language));
    let language = if kind == PrismKind::Code {
        Some(named_language.unwrap_or_else(|| infer_language(&body)))
    } else {
        None
    };
    let id_slug = slugify(attrs.get("id").map(String::as_str).unwrap_or_default());
    let unnamed = id_slug.is_empty();
    let title = attrs
        .get("title")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_title(kind).to_owned());
    let incomplete = !span.closed;
    let empty = body.trim().is_empty();
    ParsedArtifact {
        slug: if unnamed {
            format!("{}-{}", kind_slug(kind), ordinal + 1)
        } else {
            id_slug.clone()
        },
        named_slug: (!unnamed).then_some(id_slug),
        kind,
        title,
        body,
        language,
        language_named: named_language.is_some(),
        incomplete,
        saveable: !incomplete && !empty,
        unnamed,
        ordinal,
        from_fence: false,
    }
}

pub const fn kind_slug(kind: PrismKind) -> &'static str {
    match kind {
        PrismKind::Html => "html",
        PrismKind::React => "react",
        PrismKind::Markdown => "markdown",
        PrismKind::Mermaid => "mermaid",
        PrismKind::Svg => "svg",
        PrismKind::Deck => "deck",
        PrismKind::Code => "code",
    }
}

/// Every tag artifact in a finished answer, in order. An answer cut off before a closing tag
/// yields that artifact marked incomplete; callers that persist must skip incomplete ones.
pub fn parse_answer_artifacts(content: &str) -> Vec<ParsedArtifact> {
    let mut out = Vec::new();
    let mut pos = 0;
    let mut ordinal: i32 = 0;
    while let Some(tag) = next_tag(content, pos) {
        out.push(artifact_from_tag(&tag, ordinal));
        ordinal += 1;
        pos = tag.end;
        if tag.end >= content.len() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn a_blockquoted_tag_is_an_example_not_an_artifact() {
        let quoted =
            "> <rantai-artifact id=\"q\" kind=\"html\" title=\"Q\"><p>x</p></rantai-artifact>";
        assert!(parse_answer_artifacts(quoted).is_empty());
        // Control: the same tag outside a blockquote parses.
        let real = "<rantai-artifact id=\"q\" kind=\"html\" title=\"Q\"><p>x</p></rantai-artifact>";
        let parsed = parse_answer_artifacts(real);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.first().map(|a| a.slug.as_str()), Some("q"));
    }

    #[test]
    fn an_indented_code_block_tag_is_an_example_not_an_artifact() {
        for indented in [
            "Text\n\n    <rantai-artifact id=\"i\" kind=\"html\" title=\"I\"><p>x</p></rantai-artifact>",
            "Text\n\n\t<rantai-artifact id=\"i\" kind=\"html\" title=\"I\"><p>x</p></rantai-artifact>",
        ] {
            assert!(
                parse_answer_artifacts(indented).is_empty(),
                "indented tag must not parse: {indented:?}"
            );
        }
        // Control: an unindented tag after a blank line still parses.
        let real = "Text\n\n<rantai-artifact id=\"i\" kind=\"html\" title=\"I\"><p>x</p></rantai-artifact>";
        assert_eq!(parse_answer_artifacts(real).len(), 1);
    }

    #[test]
    fn a_literal_close_tag_inside_a_js_string_does_not_truncate() {
        let content = "<rantai-artifact id=\"s\" kind=\"code\" language=\"javascript\" title=\"S\">\nconst marker = \"</rantai-artifact>\";\nconsole.log(marker);\n</rantai-artifact>";
        let parsed = parse_answer_artifacts(content);
        assert_eq!(parsed.len(), 1);
        let artifact = parsed.first();
        assert_eq!(
            artifact.map(|a| a.body.as_str()),
            Some("const marker = \"</rantai-artifact>\";\nconsole.log(marker);")
        );
        assert_eq!(artifact.map(|a| a.incomplete), Some(false));
        // Control: the same source without the literal close parses unchanged.
        let ordinary = "<rantai-artifact id=\"s\" kind=\"code\" language=\"javascript\" title=\"S\">\nconsole.log(1);\n</rantai-artifact>";
        let parsed = parse_answer_artifacts(ordinary);
        assert_eq!(
            parsed.first().map(|a| a.body.as_str()),
            Some("console.log(1);")
        );
        assert_eq!(parsed.first().map(|a| a.incomplete), Some(false));
    }

    #[test]
    fn an_unbalanced_backtick_does_not_swallow_the_real_close() {
        let content = "<rantai-artifact id=\"r\" kind=\"react\" title=\"R\">\nexport default function App() {\n  return <p>Press ` to open</p>;\n}\n</rantai-artifact>\nDone.";
        let parsed = parse_answer_artifacts(content);
        assert_eq!(parsed.first().map(|a| a.incomplete), Some(false));
        assert_eq!(parsed.first().map(|a| a.saveable), Some(true));
    }

    #[test]
    fn a_literal_close_tag_inside_an_html_comment_does_not_truncate() {
        let content = "<rantai-artifact id=\"p\" kind=\"html\" title=\"P\">\n<!-- </rantai-artifact> -->\n<p>ok</p>\n</rantai-artifact>";
        let parsed = parse_answer_artifacts(content);
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed.first().map(|a| a.body.as_str()),
            Some("<!-- </rantai-artifact> -->\n<p>ok</p>")
        );
        assert_eq!(parsed.first().map(|a| a.incomplete), Some(false));
        // Control: an ordinary HTML artifact still closes at its real tag.
        let ordinary =
            "<rantai-artifact id=\"p\" kind=\"html\" title=\"P\"><p>ok</p></rantai-artifact>";
        assert_eq!(
            parse_answer_artifacts(ordinary)
                .first()
                .map(|a| a.body.as_str()),
            Some("<p>ok</p>")
        );
    }

    #[test]
    fn an_unmatched_opening_fence_is_never_stripped() {
        let raw = "```js\nconst x = 1;";
        assert_eq!(unwrap_fence(raw), raw);
        let artifact = "<rantai-artifact id=\"m\" kind=\"markdown\" title=\"M\">\n```js\nconst x = 1;\n</rantai-artifact>";
        assert_eq!(
            parse_answer_artifacts(artifact)
                .first()
                .map(|a| a.body.as_str()),
            Some("```js\nconst x = 1;")
        );
        // Control: a matching outer fence is still unwrapped.
        let wrapped = "```markdown\n# Notes\nKeep me.\n```";
        assert_eq!(unwrap_fence(wrapped), "# Notes\nKeep me.");
    }

    #[test]
    fn an_empty_closed_tag_is_marked_non_saveable_without_renumbering_later_tags() {
        let content = "<rantai-artifact id=\"empty\" kind=\"html\" title=\"Empty\">  \n</rantai-artifact>\n<rantai-artifact id=\"real\" kind=\"html\" title=\"Real\"><p>real</p></rantai-artifact>";
        let parsed = parse_answer_artifacts(content);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed.first().map(|a| a.saveable), Some(false));
        assert_eq!(parsed.first().map(|a| a.ordinal), Some(0));
        assert_eq!(parsed.get(1).map(|a| a.saveable), Some(true));
        assert_eq!(parsed.get(1).map(|a| a.ordinal), Some(1));
        assert_eq!(parsed.get(1).map(|a| a.slug.as_str()), Some("real"));
        // Control: a single non-empty tag starts at ordinal 0 and is saveable.
        let single = "<rantai-artifact id=\"real\" kind=\"html\" title=\"Real\"><p>real</p></rantai-artifact>";
        let parsed = parse_answer_artifacts(single);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.first().map(|a| a.saveable), Some(true));
        assert_eq!(parsed.first().map(|a| a.ordinal), Some(0));
    }

    #[test]
    fn fence_classification_mirrors_the_web_and_finds_a_single_candidate() {
        assert_eq!(
            fence_artifact_kind("html", "<!doctype html><html></html>")
                .map(|(k, l)| (kind_slug(k), l)),
            Some(("html", None))
        );
        assert_eq!(
            fence_artifact_kind("python", "plt.plot([1])\nplt.savefig('a.png')")
                .map(|(k, l)| (kind_slug(k), l.map(CodeLanguage::as_str))),
            Some(("code", Some("python")))
        );
        assert_eq!(fence_artifact_kind("python", "print(1)"), None);
        assert_eq!(
            fence_artifact_kind("tsx", "export default function App() {}")
                .map(|(k, _)| kind_slug(k)),
            Some("react")
        );
        assert_eq!(
            fence_artifact_kind("json", "{\"title\":\"T\",\"slides\":[{\"heading\":\"H\"}]}")
                .map(|(k, _)| kind_slug(k)),
            Some("deck")
        );
        assert_eq!(
            fence_artifact_kind("json", "{\"title\":\"T\",\"slides\":[]}"),
            None
        );

        let one =
            "Here:\n\n```html\n<!doctype html><html><head><title>Demo</title></head></html>\n```\n";
        let artifact = single_fenced_artifact(one);
        assert_eq!(artifact.as_ref().map(|a| a.kind), Some(PrismKind::Html));
        assert_eq!(artifact.as_ref().map(|a| a.title.as_str()), Some("Demo"));
        assert_eq!(artifact.as_ref().map(|a| a.ordinal), Some(0));
        assert_eq!(artifact.as_ref().map(|a| a.from_fence), Some(true));

        let two = "```html\n<!doctype html><html>one</html>\n```\n```mermaid\ngraph TD; A-->B\n```";
        assert!(single_fenced_artifact(two).is_none());
        // Control: two fences where only one is a supported candidate still finds the one.
        let mixed = "```text\nhello\n```\n```mermaid\ngraph TD; A-->B\n```";
        assert_eq!(
            single_fenced_artifact(mixed).map(|a| a.kind),
            Some(PrismKind::Mermaid)
        );
    }

    #[test]
    fn long_ids_keep_distinct_slugs_within_the_cap() {
        let prefix = "a".repeat(64);
        let first = format!("{prefix}111111");
        let second = format!("{prefix}222222");
        let slug_first = slugify(&first);
        let slug_second = slugify(&second);
        assert!(slug_first.chars().count() <= 64, "{slug_first}");
        assert!(slug_second.chars().count() <= 64, "{slug_second}");
        assert_ne!(slug_first, slug_second);
        // Short ids are unchanged.
        assert_eq!(slugify("Chart One"), "chart-one");
    }

    #[test]
    fn fixture_cases_match_the_web_parser() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/artifact-tags.json");
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!raw.is_empty(), "fixture missing at {path:?}");
        let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
        let cases = doc
            .get("cases")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!cases.is_empty());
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
            let actual = parse_answer_artifacts(content);
            assert_eq!(actual.len(), expected.len(), "case {name}: count");
            for (got, want) in actual.iter().zip(expected.iter()) {
                assert_eq!(
                    got.slug,
                    want.get("slug").and_then(Value::as_str).unwrap_or_default(),
                    "case {name} slug"
                );
                assert_eq!(
                    kind_slug(got.kind),
                    want.get("kind").and_then(Value::as_str).unwrap_or_default(),
                    "case {name} kind"
                );
                assert_eq!(
                    got.title,
                    want.get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    "case {name} title"
                );
                assert_eq!(
                    got.body,
                    want.get("body").and_then(Value::as_str).unwrap_or_default(),
                    "case {name} body"
                );
                let want_lang = want.get("language").and_then(Value::as_str);
                assert_eq!(
                    got.language.map(|l| l.as_str()),
                    want_lang,
                    "case {name} language"
                );
                assert_eq!(
                    got.incomplete,
                    want.get("incomplete")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    "case {name} incomplete"
                );
                assert_eq!(
                    got.unnamed,
                    want.get("unnamed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    "case {name} unnamed"
                );
            }
        }
    }
}
