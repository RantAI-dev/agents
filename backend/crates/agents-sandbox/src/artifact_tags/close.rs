//! Closing-tag recognition inside an artifact body, by the artifact's own language.

use super::{
    CLOSE, byte_at, fence_language, find_ascii_case_insensitive, parse_attributes, str_slice,
};

/// How a closing tag is recognized inside an artifact body. The web parser mirrors this rule:
///
/// - With a known language, skip `</rantai-artifact ...>` inside a string or comment of that
///   language: JS/TS/React and Python strings with backslash escapes plus their comments, and
///   HTML/SVG/Markdown `<!-- ... -->` comments and quoted attributes.
/// - When the language cannot be told, keep the old heuristic: prefer the first candidate whose
///   next character is not `"`, `'`, `` ` `` or `\`, else the first candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseScan {
    Js,
    Python,
    Json,
    Html,
    Heuristic,
}

impl CloseScan {
    pub(super) fn for_attrs(attrs: &str, content: &str, body_start: usize) -> Self {
        let parsed = parse_attributes(attrs);
        let named = parsed
            .get("kind")
            .or_else(|| parsed.get("type"))
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let declared = parsed
            .get("language")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let fence_lang = fence_language(str_slice(content, body_start..content.len()))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let language = [declared.as_str(), fence_lang.as_str()]
            .into_iter()
            .find(|lang| !lang.is_empty());
        role_from_name(&named)
            .or_else(|| language.and_then(role_from_language))
            .unwrap_or(Self::Heuristic)
    }
}

fn role_from_language(language: &str) -> Option<CloseScan> {
    match language {
        "python" | "py" => Some(CloseScan::Python),
        "javascript" | "js" | "mjs" | "typescript" | "ts" | "tsx" | "jsx" => Some(CloseScan::Js),
        "json" => Some(CloseScan::Json),
        "html" | "svg" | "markdown" | "md" => Some(CloseScan::Html),
        _ => None,
    }
}

fn role_from_name(named: &str) -> Option<CloseScan> {
    match named {
        "react" | "tsx" | "jsx" | "javascript" | "js" | "typescript" | "ts" => Some(CloseScan::Js),
        "python" | "py" => Some(CloseScan::Python),
        "deck" | "slides" | "presentation" | "json" => Some(CloseScan::Json),
        "html" | "svg" | "markdown" | "md" | "document" => Some(CloseScan::Html),
        _ => None,
    }
}

fn close_at(content: &str, at: usize) -> Option<usize> {
    let close_name = str_slice(CLOSE, 0..CLOSE.len() - 1);
    let bytes = content.as_bytes();
    let end_name = at.checked_add(close_name.len())?;
    if !bytes
        .get(at..end_name)
        .is_some_and(|part| part.eq_ignore_ascii_case(close_name.as_bytes()))
    {
        return None;
    }
    let mut k = end_name;
    while matches!(byte_at(bytes, k), Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0C)) {
        k += 1;
    }
    (byte_at(bytes, k) == Some(b'>')).then_some(k + 1)
}

/// Advances past a JS string, template literal, or comment starting at `from`, returning
/// `(next_pos, closed)` or `None` if `from` does not begin one.
fn skip_js_token(bytes: &[u8], from: usize) -> Option<(usize, bool)> {
    let len = bytes.len();
    let b = bytes.get(from).copied()?;
    match b {
        b'"' | b'\'' => {
            let quote = b;
            let mut i = from.saturating_add(1);
            let mut closed = false;
            while i < len {
                let c = bytes.get(i).copied().unwrap_or(0);
                if c == b'\\' {
                    i = i.saturating_add(2);
                    continue;
                }
                i = i.saturating_add(1);
                if c == quote {
                    closed = true;
                    break;
                }
                if c == b'\n' {
                    break;
                }
            }
            Some((i, closed))
        }
        b'`' => {
            let mut i = from.saturating_add(1);
            let mut closed = false;
            while i < len {
                let c = bytes.get(i).copied().unwrap_or(0);
                if c == b'\\' {
                    i = i.saturating_add(2);
                    continue;
                }
                i = i.saturating_add(1);
                if c == b'`' {
                    closed = true;
                    break;
                }
            }
            Some((i, closed))
        }
        b'/' if byte_at(bytes, from.saturating_add(1)) == Some(b'/') => {
            let mut i = from.saturating_add(2);
            while i < len && byte_at(bytes, i) != Some(b'\n') {
                i += 1;
            }
            Some((i, true))
        }
        b'/' if byte_at(bytes, from.saturating_add(1)) == Some(b'*') => {
            let mut i = from.saturating_add(2);
            let mut closed = false;
            while i < len {
                if byte_at(bytes, i) == Some(b'*')
                    && byte_at(bytes, i.saturating_add(1)) == Some(b'/')
                {
                    i = i.saturating_add(2);
                    closed = true;
                    break;
                }
                i += 1;
            }
            Some((i, closed))
        }
        _ => None,
    }
}

fn find_close_js(
    content: &str,
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    while i < len {
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        if let Some((next, closed)) = skip_js_token(bytes, i) {
            if closed {
                protected.push((i, next));
            }
            i = next;
        } else {
            i += 1;
        }
    }
    None
}

fn find_close_python(
    content: &str,
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    while i < len {
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'#' {
            let start = i;
            while i < len && byte_at(bytes, i) != Some(b'\n') {
                i += 1;
            }
            protected.push((start, i));
        } else if b == b'\'' || b == b'"' {
            let start = i;
            let quote = b;
            let mut closed = false;
            if byte_at(bytes, i + 1) == Some(quote) && byte_at(bytes, i + 2) == Some(quote) {
                i = i.saturating_add(3);
                while i < len {
                    let c = bytes.get(i).copied().unwrap_or(0);
                    if c == b'\\' {
                        i = i.saturating_add(2);
                        continue;
                    }
                    if byte_at(bytes, i) == Some(quote)
                        && byte_at(bytes, i + 1) == Some(quote)
                        && byte_at(bytes, i + 2) == Some(quote)
                    {
                        i = i.saturating_add(3);
                        closed = true;
                        break;
                    }
                    i += 1;
                }
            } else {
                i = i.saturating_add(1);
                while i < len {
                    let c = bytes.get(i).copied().unwrap_or(0);
                    if c == b'\\' {
                        i = i.saturating_add(2);
                        continue;
                    }
                    i = i.saturating_add(1);
                    if c == quote {
                        closed = true;
                        break;
                    }
                    if c == b'\n' {
                        break;
                    }
                }
            }
            if closed {
                protected.push((start, i));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn find_close_json(
    content: &str,
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    while i < len {
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        if byte_at(bytes, i) == Some(b'"') {
            let start = i;
            i = i.saturating_add(1);
            let mut closed = false;
            while i < len {
                let c = bytes.get(i).copied().unwrap_or(0);
                if c == b'\\' {
                    i = i.saturating_add(2);
                    continue;
                }
                i = i.saturating_add(1);
                if c == b'"' {
                    closed = true;
                    break;
                }
                if c == b'\n' {
                    break;
                }
            }
            if closed {
                protected.push((start, i));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn is_script_open(bytes: &[u8], at: usize) -> bool {
    let end = at.saturating_add(7);
    bytes
        .get(at..end)
        .is_some_and(|part| part.eq_ignore_ascii_case(b"<script"))
        && matches!(
            byte_at(bytes, end),
            Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0C | b'>' | b'/')
        )
}

fn script_close_at(bytes: &[u8], at: usize) -> Option<usize> {
    let end_name = at.checked_add(8)?;
    if !bytes
        .get(at..end_name)
        .is_some_and(|part| part.eq_ignore_ascii_case(b"</script"))
    {
        return None;
    }
    let mut k = end_name;
    while matches!(byte_at(bytes, k), Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0C)) {
        k += 1;
    }
    (byte_at(bytes, k) == Some(b'>')).then_some(k + 1)
}

fn in_protected(pos: usize, protected: &[(usize, usize)]) -> bool {
    protected
        .iter()
        .any(|&(start, end)| pos >= start && pos < end)
}

fn skip_script_body(bytes: &[u8], from: usize, protected: &mut Vec<(usize, usize)>) -> usize {
    let len = bytes.len();
    let mut i = from;
    while i < len {
        if let Some(end) = script_close_at(bytes, i) {
            protected.push((from, end));
            return end;
        }
        if byte_at(bytes, i) == Some(b'/') && byte_at(bytes, i.saturating_add(1)) == Some(b'/') {
            // Inside `<script>`, `</script>` ends the element even inside a `//` line comment.
            let start = i;
            i = i.saturating_add(2);
            while i < len && byte_at(bytes, i) != Some(b'\n') {
                if let Some(end) = script_close_at(bytes, i) {
                    protected.push((from, end));
                    return end;
                }
                i += 1;
            }
            protected.push((start, i));
            continue;
        }
        if let Some((next, closed)) = skip_js_token(bytes, i) {
            if closed {
                protected.push((i, next));
            }
            i = next;
        } else {
            i += 1;
        }
    }
    len
}

fn find_close_html(
    content: &str,
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    let mut in_tag = false;
    let mut opening_script = false;
    let mut prev_tag_byte = 0_u8;
    let mut quote = 0_u8;
    let mut quote_start = 0_usize;
    while i < len {
        let b = bytes.get(i).copied().unwrap_or(0);
        if quote != 0 {
            if b == quote {
                protected.push((quote_start, i + 1));
                quote = 0;
            }
            prev_tag_byte = b;
            i += 1;
            continue;
        }
        if in_tag {
            if b == b'"' || b == b'\'' {
                quote = b;
                quote_start = i;
                prev_tag_byte = b;
                i += 1;
            } else if b == b'>' {
                in_tag = false;
                let enter_script = opening_script && prev_tag_byte != b'/';
                opening_script = false;
                prev_tag_byte = 0;
                i += 1;
                if enter_script {
                    i = skip_script_body(bytes, i, protected);
                }
            } else {
                if !b.is_ascii_whitespace() {
                    prev_tag_byte = b;
                }
                i += 1;
            }
            continue;
        }
        if b == b'<' && bytes.get(i..i.saturating_add(4)) == Some(b"<!--") {
            let start = i;
            i = i.saturating_add(4);
            while i < len {
                if bytes.get(i..i.saturating_add(3)) == Some(b"-->") {
                    i = i.saturating_add(3);
                    protected.push((start, i));
                    break;
                }
                i += 1;
            }
            continue;
        }
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        if b == b'<'
            && bytes.get(i.saturating_add(1)).is_some_and(|next| {
                next.is_ascii_alphabetic() || matches!(*next, b'/' | b'!' | b'?')
            })
        {
            in_tag = true;
            opening_script = is_script_open(bytes, i);
            prev_tag_byte = b'<';
        }
        i += 1;
    }
    None
}

fn find_close_heuristic(
    content: &str,
    from: usize,
    protected: &[(usize, usize)],
) -> Option<(usize, usize)> {
    let mut first: Option<(usize, usize)> = None;
    let mut search = from;
    let close_name = str_slice(CLOSE, 0..CLOSE.len() - 1);
    while let Some(rel) =
        find_ascii_case_insensitive(str_slice(content, search..content.len()), close_name)
    {
        let start = search + rel;
        let Some(end) = close_at(content, start) else {
            search = start + 1;
            continue;
        };
        if in_protected(start, protected) {
            search = end;
            continue;
        }
        if first.is_none() {
            first = Some((start, end));
        }
        let next = content.get(end..).and_then(|s| s.chars().next());
        let meant = !matches!(next, Some(c) if matches!(c, '"' | '\'' | '`' | '\\'));
        if meant {
            return Some((start, end));
        }
        search = end;
    }
    first
}

/// A language scan that finds nothing (an unbalanced quote or comment swallowed the real close)
/// falls back to the heuristic, so a closed tag is never read as cut off.
pub(super) fn find_close(content: &str, from: usize, scan: CloseScan) -> Option<(usize, usize)> {
    let mut protected = Vec::new();
    let scanned = match scan {
        CloseScan::Js => find_close_js(content, from, &mut protected),
        CloseScan::Python => find_close_python(content, from, &mut protected),
        CloseScan::Json => find_close_json(content, from, &mut protected),
        CloseScan::Html => find_close_html(content, from, &mut protected),
        CloseScan::Heuristic => None,
    };
    scanned.or_else(|| find_close_heuristic(content, from, &protected))
}
