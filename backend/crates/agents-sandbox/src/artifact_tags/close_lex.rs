//! Identifier and statement recognition for the closing-tag scanners in `close.rs` and for
//! runtime inference. Mirrors web `artifactCloseLex.ts`.

use super::byte_at;
use super::skip_ws_and_comments_fwd;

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

fn backtick_run(bytes: &[u8], at: usize) -> usize {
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

/// The end of the line when `at` starts the closing fence of a `wrapper`-long backtick wrapper.
pub(super) fn wrapper_close_end(bytes: &[u8], at: usize, wrapper: usize) -> Option<usize> {
    let n = backtick_run(bytes, at);
    if n < wrapper || !fence_indent_ok(bytes, at) {
        return None;
    }
    let rest = bytes.get(at + n..).unwrap_or_default();
    let eol = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
    rest.get(..eol)
        .is_some_and(|r| r.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r')))
        .then_some(at + n + eol)
}

/// Tracks backtick spans on one comment line so a span opened before a candidate close is closed
/// by the matching run right after it, never by a run in the prose below.
#[derive(Default)]
pub(super) struct CommentSpans {
    open: Option<usize>,
}

impl CommentSpans {
    /// Feeds the run at `at`; returns its length.
    pub(super) fn feed(&mut self, bytes: &[u8], at: usize) -> usize {
        let n = backtick_run(bytes, at);
        match self.open {
            Some(m) if m == n => self.open = None,
            None => self.open = Some(n),
            Some(_) => {}
        }
        n
    }

    /// Where lookahead starts after a candidate ending at `end`: past the run that closes the
    /// span the candidate sits in, if one follows directly.
    pub(super) fn after_candidate(&self, bytes: &[u8], end: usize) -> usize {
        match self.open {
            Some(n) if backtick_run(bytes, end) == n => end + n,
            _ => end,
        }
    }
}
