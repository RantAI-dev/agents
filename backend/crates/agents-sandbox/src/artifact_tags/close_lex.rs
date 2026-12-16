//! Identifier and statement recognition for the closing-tag scanners in `close.rs` and for
//! runtime inference. Mirrors web `artifactCloseLex.ts`.

use super::skip_ws_and_comments_fwd;
use super::{byte_at, close_at, open_at};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommentLang {
    Js,
    Python,
    Code,
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '_' | '$')
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

fn is_python_string_prefix(bytes: &[u8], quote_at: usize) -> bool {
    for len in [2usize, 1] {
        let Some(start) = quote_at.checked_sub(len) else {
            continue;
        };
        let prefix = bytes
            .get(start..quote_at)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let valid = matches!(
            prefix.as_slice(),
            [b'r' | b'b' | b'u' | b'f'] | [b'r', b'b'] | [b'b', b'r'] | [b'f', b'r'] | [b'r', b'f']
        );
        let prev_is_word = start > 0
            && byte_at(bytes, start - 1)
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80);
        if valid && !prev_is_word {
            return true;
        }
    }
    false
}

pub(super) fn is_word_apostrophe(content: &str, at: usize, lang: CommentLang) -> bool {
    if at == 0 {
        return false;
    }
    let Some(prev) = content.get(..at).and_then(|s| s.chars().next_back()) else {
        return false;
    };
    if !prev.is_alphanumeric() {
        return false;
    }
    if lang != CommentLang::Js && is_python_string_prefix(content.as_bytes(), at) {
        return false;
    }
    !follows_expr_keyword(content, at)
}

/// Keywords a string may directly follow (`return'x'`); a quote after them opens a string.
const EXPR_KEYWORDS: &[&str] = &[
    "return",
    "typeof",
    "case",
    "in",
    "of",
    "yield",
    "await",
    "void",
    "delete",
    "throw",
    "else",
    "do",
    "instanceof",
    "new",
    "and",
    "or",
    "not",
    "if",
    "elif",
    "is",
];

fn follows_expr_keyword(content: &str, at: usize) -> bool {
    let Some(before) = content.get(..at) else {
        return false;
    };
    let start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident_continue(c))
        .last()
        .map_or(at, |(i, _)| i);
    before
        .get(start..)
        .is_some_and(|w| EXPR_KEYWORDS.contains(&w))
}

fn read_ident_end(content: &str, from: usize) -> usize {
    let mut k = from;
    if let Some(rest) = content.get(from..) {
        for ch in rest.chars() {
            if is_ident_continue(ch) {
                k += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    k
}

pub(crate) fn starts_ts_decl(content: &str, at: usize) -> bool {
    let bytes = content.as_bytes();
    let mut start = at;
    let end = read_ident_end(content, start);
    if content.get(start..end) == Some("export") {
        let next_pos = skip_ws_and_comments_fwd(bytes, end);
        if next_pos > end {
            start = next_pos;
        }
    }
    let word_end = read_ident_end(content, start);
    let word = content.get(start..word_end).unwrap_or_default();
    let next_pos = skip_ws_and_comments_fwd(bytes, word_end);
    if next_pos == word_end {
        return false;
    }
    let next_ch = content.get(next_pos..).and_then(|s| s.chars().next());
    match word {
        "interface" => next_ch.is_some_and(is_ident_start),
        "type" if next_ch.is_some_and(is_ident_start) => {
            let ident_end = read_ident_end(content, next_pos);
            let after_ident = skip_ws_and_comments_fwd(bytes, ident_end);
            matches!(byte_at(bytes, after_ident), Some(b'=' | b'<'))
        }
        _ => false,
    }
}

pub(crate) fn starts_js_line(content: &str, at: usize) -> bool {
    let bytes = content.as_bytes();
    let word_end = read_ident_end(content, at);
    if word_end == at {
        return false;
    }
    let word = content.get(at..word_end).unwrap_or_default();
    let next_pos = skip_ws_and_comments_fwd(bytes, word_end);
    let has_sep = next_pos > word_end;
    let next_ch = content.get(next_pos..).and_then(|s| s.chars().next());
    match word {
        "switch" => next_ch == Some('('),
        "const" | "let" | "var" | "function" | "export" | "interface" if has_sep => {
            next_ch.is_some_and(|c| is_ident_start(c) || matches!(c, '{' | '['))
        }
        "throw" if has_sep || matches!(next_ch, Some('(' | '[' | '{' | '"' | '\'' | '`')) => {
            if matches!(next_ch, Some('+' | '-')) {
                byte_at(bytes, next_pos.saturating_add(1)) != Some(b'=')
            } else {
                next_ch.is_some_and(|c| {
                    is_ident_start(c)
                        || c.is_ascii_digit()
                        || matches!(c, '{' | '[' | '(' | '"' | '\'' | '`' | '!' | '~')
                })
            }
        }
        "type" if has_sep && next_ch.is_some_and(is_ident_start) => {
            let ident_end = read_ident_end(content, next_pos);
            let after_ident = skip_ws_and_comments_fwd(bytes, ident_end);
            matches!(byte_at(bytes, after_ident), Some(b'=' | b'<'))
        }
        _ => false,
    }
}

pub(super) fn backtick_run(bytes: &[u8], at: usize) -> usize {
    bytes
        .get(at..)
        .map_or(0, |rest| rest.iter().take_while(|&&b| b == b'`').count())
}

/// Skips the Markdown backtick run at `at` the CommonMark way: three or more at a line start open
/// a fence that ends at a closing fence (or the end); fewer open a code span that ends at the next
/// run of the same length within the paragraph. An unmatched run is literal text.
pub(super) fn skip_md_backticks(bytes: &[u8], at: usize) -> usize {
    let len = bytes.len();
    let n = backtick_run(bytes, at);
    let after = at + n;
    if n >= 3 && fence_indent_ok(bytes, at) {
        let mut k = after;
        while let Some(nl) = bytes
            .get(k..)
            .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
        {
            let mut j = k + nl + 1;
            let spaces = bytes
                .get(j..)
                .map_or(0, |r| r.iter().take_while(|&&b| b == b' ').count());
            j += spaces;
            let m = backtick_run(bytes, j);
            let eol = bytes
                .get(j + m..)
                .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
                .map_or(len, |p| j + m + p);
            let rest_blank = bytes
                .get(j + m..eol)
                .is_some_and(|r| r.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r')));
            if spaces <= 3 && m >= n && rest_blank {
                return eol;
            }
            k = j;
        }
        return len;
    }
    let mut k = after;
    while k < len {
        match byte_at(bytes, k) {
            Some(b'`') => {
                let m = backtick_run(bytes, k);
                if m == n {
                    return k + m;
                }
                k += m;
            }
            Some(b'\n') => {
                let blank = bytes
                    .get(k + 1..)
                    .map(|rest| rest.iter().find(|&&b| !matches!(b, b' ' | b'\t' | b'\r')))
                    .is_none_or(|next| matches!(next, None | Some(b'\n')));
                if blank {
                    break;
                }
                k += 1;
            }
            _ => k += 1,
        }
    }
    after
}

/// True when `at` starts a physical line after at most three spaces. Looks back at most four bytes,
/// so a line of many backtick runs stays linear.
fn fence_indent_ok(bytes: &[u8], at: usize) -> bool {
    for back in 1..=4 {
        match at.checked_sub(back).and_then(|k| byte_at(bytes, k)) {
            None | Some(b'\n') => return true,
            Some(b' ') if back < 4 => {}
            _ => return false,
        }
    }
    false
}

/// The position and length of the backtick fence that wraps a body starting at `from`, if any.
pub(super) fn wrapper_fence(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    let start = from
        + bytes.get(from..).map_or(0, |r| {
            r.iter().take_while(|b| b.is_ascii_whitespace()).count()
        });
    let n = backtick_run(bytes, start);
    (n >= 3).then_some((start, n))
}

/// Where the body resumes when `at` starts the closing fence of a `wrapper`-long backtick
/// wrapper: the end of its line, or a closing tag right after it on the same line.
pub(super) fn wrapper_close_end(content: &str, at: usize, wrapper: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let n = backtick_run(bytes, at);
    if n < wrapper || !fence_indent_ok(bytes, at) {
        return None;
    }
    let mut k = at + n;
    while matches!(byte_at(bytes, k), Some(b' ' | b'\t' | b'\r')) {
        k += 1;
    }
    (matches!(byte_at(bytes, k), None | Some(b'\n')) || close_at(content, k).is_some()).then_some(k)
}

pub(super) fn line_spans(bytes: &[u8], from: usize, eol: usize) -> Vec<(usize, usize)> {
    paired_runs(bytes, from, eol, |_| false)
}

pub(crate) fn prose_spans(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    paired_runs(bytes, 0, bytes.len(), |at| {
        super::super::backslash_escaped(bytes, at)
    })
}

/// Backtick code spans on the line `[from, eol)`, as `(start, end)` pairs: each run pairs with the
/// next run of the same length, and an unpaired run is literal. Linear in the line.
fn paired_runs(
    bytes: &[u8],
    from: usize,
    eol: usize,
    escaped: impl Fn(usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut k = from;
    while k < eol {
        if byte_at(bytes, k) == Some(b'`') {
            let n = backtick_run(bytes, k).min(eol - k);
            runs.push((k, n));
            k += n;
        } else {
            k += 1;
        }
    }
    let mut next_same = vec![None; runs.len()];
    let mut last = std::collections::HashMap::new();
    for (idx, &(_, n)) in runs.iter().enumerate().rev() {
        if let Some(slot) = next_same.get_mut(idx) {
            *slot = last.get(&n).copied();
        }
        last.insert(n, idx);
    }
    let mut spans = Vec::new();
    let mut r = 0;
    while let Some(&(start, _)) = runs.get(r) {
        // Backslashes only escape opening runs. Inside a span they are literal.
        if escaped(start) {
            r += 1;
            continue;
        }
        match next_same.get(r).copied().flatten() {
            Some(j) => {
                let (close, m) = runs.get(j).copied().unwrap_or((start, 0));
                spans.push((start, close + m));
                r = j + 1;
            }
            None => r += 1,
        }
    }
    spans
}

/// The end of the line starting the search at `from`.
pub(super) fn line_end(bytes: &[u8], from: usize) -> usize {
    bytes
        .get(from..)
        .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
        .map_or(bytes.len(), |p| from + p)
}

/// Inspect only the statement prefix. A console call inside a prose example is not evidence.
pub(super) fn starts_source_line(content: &str, line_start: usize) -> bool {
    let line = content
        .get(line_start..)
        .unwrap_or_default()
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_start();
    if starts_js_line(line, 0) {
        return true;
    }
    if !line.chars().next().is_some_and(is_ident_start) {
        return false;
    }
    let end = read_ident_end(line, 0);
    let tail = line.get(end..).unwrap_or_default().trim_start();
    line.get(..end) == Some("return")
        || tail.starts_with(['=', '('])
        || tail
            .strip_prefix('.')
            .and_then(|s| s.chars().next())
            .is_some_and(is_ident_start)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SuffixBoundary {
    Close,
    Open,
}

fn skip_suffix_token(
    content: &str,
    bytes: &[u8],
    at: usize,
    eol: usize,
    lang: CommentLang,
) -> Option<usize> {
    match byte_at(bytes, at)? {
        b'\'' | b'"' => {
            let b = byte_at(bytes, at)?;
            if b == b'\'' && is_word_apostrophe(content, at, lang) {
                return None;
            }
            if lang != CommentLang::Js
                && byte_at(bytes, at + 1) == Some(b)
                && byte_at(bytes, at + 2) == Some(b)
            {
                let (next, closed) = super::skip_triple_quoted(bytes.get(..eol)?, at, b);
                return (closed && next <= eol).then_some(next);
            }
            let (next, closed) = super::skip_line_string(bytes, at, b);
            (closed && next <= eol).then_some(next)
        }
        b'/' if lang != CommentLang::Python && byte_at(bytes, at + 1) == Some(b'*') => {
            let (next, closed) = super::skip_js_non_template_token(bytes.get(..eol)?, at)?;
            (closed && next <= eol).then_some(next)
        }
        _ => None,
    }
}

/// Classifies the first exposed boundary on the rest of a comment line after a candidate close.
pub(super) fn suffix_boundary(
    content: &str,
    from: usize,
    eol: usize,
    lang: CommentLang,
    spans: &[(usize, usize)],
) -> Option<SuffixBoundary> {
    let bytes = content.as_bytes();
    let mut i = from;
    let mut q = spans
        .iter()
        .position(|&(_, end)| end > from)
        .unwrap_or(spans.len());
    while i < eol {
        while spans.get(q).is_some_and(|&(_, end)| end <= i) {
            q += 1;
        }
        if let Some(&(start, end)) = spans.get(q)
            && i >= start
            && i < end
        {
            i = end.max(i + 1);
            continue;
        }
        if super::close_at(content, i).is_some() {
            return Some(SuffixBoundary::Close);
        }
        if super::open_at(bytes, i) {
            // A marker surrounded by comment prose can precede the next statement in the same program.
            if let Some((_, tail)) = content.get(i..eol)?.split_once('>')
                && tail.starts_with([' ', '\t'])
                && tail
                    .trim_start_matches([' ', '\t'])
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '_')
                && !tail.contains('<')
                && !starts_source_line(tail, 0)
                && starts_source_line(content, eol + 1)
            {
                return None;
            }
            return Some(SuffixBoundary::Open);
        }
        i = skip_suffix_token(content, bytes, i, eol, lang).unwrap_or(i + 1);
    }
    None
}

/// Scans comment text from `from` to the end of its line. A tag inside a backtick span is an
/// example; an opener is never a boundary and shields the next close on the line (a whole
/// example). Returns true at any other close, or false at the end of the line.
pub(super) fn comment_text_has_close(content: &str, from: usize, spans: &[(usize, usize)]) -> bool {
    let bytes = content.as_bytes();
    let eol = line_end(bytes, from);
    let mut spans = spans.iter().skip_while(|&&(_, e)| e <= from).peekable();
    let mut opener = false;
    let mut k = from;
    while k < eol {
        if let Some(&&(s, e)) = spans.peek()
            && k >= s
        {
            k = e.max(k + 1);
            spans.next();
            continue;
        }
        if let Some(end) = close_at(content, k) {
            if !opener {
                return true;
            }
            opener = false;
            k = end;
        } else {
            opener |= open_at(bytes, k);
            k += 1;
        }
    }
    false
}
