//! Closing-tag recognition inside an artifact body, by the artifact's own language.

#[path = "close_html.rs"]
mod close_html;
#[path = "close_lex.rs"]
mod close_lex;

use close_lex::{
    CommentLang, SuffixBoundary, backtick_run, comment_text_has_close, is_word_apostrophe,
    line_end, line_spans, skip_md_backticks, starts_source_line, suffix_boundary,
    wrapper_close_end, wrapper_fence,
};
pub(super) use close_lex::{prose_spans, starts_js_line, starts_ts_decl};

use super::{
    CLOSE, NAME, byte_at, fence_language, find_ascii_case_insensitive, parse_attributes, str_slice,
};

/// How a closing tag is recognized inside an artifact body (mirrors web `artifactClose.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseScan {
    Js,
    Jsx,
    Python,
    Json,
    Html,
    Code,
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
            .or_else(|| (named == "code").then_some(Self::Code))
            .unwrap_or(Self::Heuristic)
    }
}

fn role_from_language(language: &str) -> Option<CloseScan> {
    match language {
        "python" | "py" => Some(CloseScan::Python),
        "javascript" | "js" | "mjs" | "typescript" | "ts" => Some(CloseScan::Js),
        "tsx" | "jsx" => Some(CloseScan::Jsx),
        "json" => Some(CloseScan::Json),
        "html" | "svg" | "markdown" | "md" => Some(CloseScan::Html),
        _ => None,
    }
}

fn role_from_name(named: &str) -> Option<CloseScan> {
    match named {
        "react" | "tsx" | "jsx" => Some(CloseScan::Jsx),
        "javascript" | "js" | "typescript" | "ts" => Some(CloseScan::Js),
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

fn open_at(bytes: &[u8], at: usize) -> bool {
    let end = at.saturating_add(NAME.len());
    bytes
        .get(at..end)
        .is_some_and(|part| part.eq_ignore_ascii_case(NAME.as_bytes()))
        && matches!(
            byte_at(bytes, end),
            Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0C | b'>')
        )
}

/// Returns true when another closing tag appears after `after_pos` before any next opening tag,
/// respecting language-specific comments, quoted strings, and word-internal apostrophes.
/// `wrapper` is the length of a still-open backtick fence wrapping a Python body; its closing
/// line ends the wrapper rather than opening a new prose fence.
fn has_later_close_before_open(
    content: &str,
    after_pos: usize,
    lang: CommentLang,
    mut wrapper: Option<usize>,
) -> bool {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = after_pos;
    let mut scratch = Vec::new();
    let mut line_is_js = false;
    let mut code_line = false;
    let mut at_line_start = false;
    let mut prev_is_floor_lhs = false;
    while i < len {
        if close_at(content, i).is_some() {
            return true;
        }
        if open_at(bytes, i) {
            return false;
        }
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'\n' {
            line_is_js = false;
            at_line_start = true;
            prev_is_floor_lhs = false;
            i += 1;
            code_line = lang != CommentLang::Python && starts_source_line(content, i);
            continue;
        }
        if matches!(b, b' ' | b'\t') {
            i += 1;
            continue;
        }
        let was_line_start = at_line_start;
        let was_floor_lhs = prev_is_floor_lhs;
        at_line_start = false;
        prev_is_floor_lhs = false;

        let is_slash_comment = b == b'/'
            && byte_at(bytes, i.saturating_add(1)) == Some(b'/')
            && match lang {
                CommentLang::Js => true,
                CommentLang::Python => false,
                CommentLang::Code => {
                    !(!line_is_js && was_floor_lhs && has_floor_div_rhs(bytes, i.saturating_add(2)))
                }
            };
        let is_hash_comment = b == b'#'
            && match lang {
                CommentLang::Js => false,
                CommentLang::Python => true,
                CommentLang::Code => !is_js_private_ident(bytes, i),
            };

        if is_slash_comment || is_hash_comment {
            let eol = line_end(bytes, i);
            if comment_text_has_close(content, i, &line_spans(bytes, i, eol)) {
                return true;
            }
            i = eol;
        } else if b == b'/'
            && byte_at(bytes, i.saturating_add(1)) == Some(b'/')
            && lang == CommentLang::Code
        {
            i = i.saturating_add(2);
        } else if b == b'\'' && is_word_apostrophe(content, i, lang) {
            i += 1;
        } else if lang != CommentLang::Js
            && (b == b'"' || b == b'\'')
            && byte_at(bytes, i.saturating_add(1)) == Some(b)
            && byte_at(bytes, i.saturating_add(2)) == Some(b)
        {
            let (next, closed) = skip_triple_quoted(bytes, i, b);
            i = if closed { next } else { i + 1 };
        } else if lang == CommentLang::Python && (b == b'"' || b == b'\'') {
            let (next, closed) = skip_line_string(bytes, i, b);
            i = if closed { next } else { i + 1 };
        } else if lang == CommentLang::Python && b == b'`' {
            match wrapper.and_then(|w| wrapper_close_end(content, i, w)) {
                Some(eol) => {
                    wrapper = None;
                    i = eol;
                }
                None => i = skip_md_backticks(bytes, i),
            }
        } else if b == b'`' {
            let template = code_line || line_is_js;
            if !template && backtick_run(bytes, i) >= 2 {
                // Prose runs of two or more backticks are Markdown examples.
                i = skip_md_backticks(bytes, i);
            } else if let Some((next, closed)) = skip_js_token(bytes, i, &mut scratch) {
                i = if closed { next } else { i + 1 };
            } else {
                i += 1;
            }
        } else if lang != CommentLang::Python
            && let Some((next, closed)) = skip_js_token(bytes, i, &mut scratch)
        {
            i = if closed { next } else { i + 1 };
        } else {
            if lang == CommentLang::Code {
                if was_line_start && starts_js_line(content, i) {
                    line_is_js = true;
                }
                if b == b'=' && byte_at(bytes, i.saturating_add(1)) == Some(b'>') {
                    line_is_js = true;
                    i = i.saturating_add(2);
                    continue;
                }
                if matches!(b, b'=' | b'!')
                    && byte_at(bytes, i.saturating_add(1)) == Some(b'=')
                    && byte_at(bytes, i.saturating_add(2)) == Some(b'=')
                {
                    line_is_js = true;
                    i = i.saturating_add(3);
                    continue;
                }
                prev_is_floor_lhs = b.is_ascii_alphanumeric() || matches!(b, b'_' | b')' | b']');
            }
            i += 1;
        }
    }
    false
}

/// Scans a line comment body starting at `from` until `\n` or EOF.
/// Returns `Ok((start, end))` if a genuine closing tag (no later close before the next open)
/// appears on the same line, or `Err(next_pos)` at the end of the line. A candidate inside a
/// backtick span of the comment is an example and never a boundary.
fn scan_line_comment(
    content: &str,
    from: usize,
    lang: CommentLang,
    wrapper: Option<usize>,
    protected: &mut Vec<(usize, usize)>,
) -> Result<(usize, usize), usize> {
    let bytes = content.as_bytes();
    let eol = line_end(bytes, from);
    let spans = line_spans(bytes, from, eol);
    // Code spans in a comment are finished literals: recovery must not take a quoted close.
    protected.extend(spans.iter().copied());
    let mut quoted = spans.iter().peekable();
    let mut k = from;
    while k < eol {
        if let Some(&&(s, e)) = quoted.peek()
            && k >= s
        {
            k = e.max(k + 1);
            quoted.next();
            continue;
        }
        if let Some(end) = close_at(content, k) {
            let later = match suffix_boundary(content, end, eol, lang, &spans) {
                Some(SuffixBoundary::Close) => true,
                Some(SuffixBoundary::Open) => false,
                None => has_later_close_before_open(content, eol, lang, wrapper),
            };
            if !later {
                return Ok((k, end));
            }
            k = end;
            continue;
        }
        k += 1;
    }
    Err(eol)
}

fn skip_ws_and_comments_fwd(bytes: &[u8], mut k: usize) -> usize {
    loop {
        while matches!(byte_at(bytes, k), Some(b' ' | b'\t')) {
            k += 1;
        }
        if byte_at(bytes, k) == Some(b'/')
            && byte_at(bytes, k.saturating_add(1)) == Some(b'*')
            && let Some((next, true)) = skip_js_non_template_token(bytes, k)
        {
            k = next;
            continue;
        }
        return k;
    }
}

fn has_floor_div_rhs(bytes: &[u8], from: usize) -> bool {
    let mut next = from;
    while matches!(byte_at(bytes, next), Some(b' ' | b'\t')) {
        next += 1;
    }
    byte_at(bytes, next).is_some_and(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'(' | b'-' | b'+' | b'~' | b'=')
    })
}

fn is_js_private_ident(bytes: &[u8], at: usize) -> bool {
    if at > 0 && byte_at(bytes, at - 1) == Some(b'.') {
        return true;
    }
    if !byte_at(bytes, at.saturating_add(1))
        .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
    {
        return false;
    }
    let mut k = at.saturating_add(2);
    while byte_at(bytes, k).is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$')) {
        k += 1;
    }
    k = skip_ws_and_comments_fwd(bytes, k);
    matches!(
        byte_at(bytes, k),
        Some(b'=' | b';' | b'(' | b'}' | b',' | b')' | b':' | b'?' | b'.' | b'[')
    ) || (bytes.get(k..k.saturating_add(2)) == Some(b"in")
        && byte_at(bytes, k.saturating_add(2)).is_some_and(|b| b.is_ascii_whitespace()))
}

fn skip_triple_quoted(bytes: &[u8], from: usize, quote: u8) -> (usize, bool) {
    let len = bytes.len();
    let mut i = from.saturating_add(3);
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
            return (i.saturating_add(3), true);
        }
        i += 1;
    }
    (i.min(len), false)
}

fn skip_ts_type_args(
    bytes: &[u8],
    from: usize,
    mut protected: Option<&mut Vec<(usize, usize)>>,
) -> Option<usize> {
    if byte_at(bytes, from) != Some(b'<') {
        return None;
    }
    let len = bytes.len();
    let mut k = from;
    let mut depth: usize = 0;
    while k < len {
        let c = bytes.get(k).copied().unwrap_or(0);
        if c == b'"' || c == b'\'' {
            let Some((next, true)) = skip_js_non_template_token(bytes, k) else {
                return None;
            };
            if let Some(spans) = protected.as_deref_mut() {
                spans.push((k, next));
            }
            k = next;
        } else if c == b'<' {
            depth = depth.saturating_add(1);
            k += 1;
        } else if c == b'>' {
            if k > from && byte_at(bytes, k - 1) == Some(b'=') {
                k += 1;
                continue;
            }
            depth = depth.saturating_sub(1);
            k += 1;
            if depth == 0 {
                return Some(k);
            }
        } else {
            k += 1;
        }
    }
    None
}

/// Skips a one-line quoted string starting at the quote in `from`; a newline ends it unclosed.
fn skip_line_string(bytes: &[u8], from: usize, quote: u8) -> (usize, bool) {
    let len = bytes.len();
    let mut i = from.saturating_add(1);
    while i < len {
        let c = bytes.get(i).copied().unwrap_or(0);
        if c == b'\\' {
            i = i.saturating_add(2);
            continue;
        }
        i = i.saturating_add(1);
        if c == quote || c == b'\n' {
            return (i.min(len), c == quote);
        }
    }
    (i.min(len), false)
}

/// Advances past a JS single/double-quoted string or comment starting at `from`, returning
/// `(next_pos, closed)` or `None` if `from` does not begin one.
fn skip_js_non_template_token(bytes: &[u8], from: usize) -> Option<(usize, bool)> {
    let len = bytes.len();
    let b = bytes.get(from).copied()?;
    match b {
        b'"' | b'\'' => Some(skip_line_string(bytes, from, b)),
        b'/' if byte_at(bytes, from.saturating_add(1)) == Some(b'/') => {
            let mut i = from.saturating_add(2);
            while i < len && byte_at(bytes, i) != Some(b'\n') {
                i += 1;
            }
            // Line comments are skipped in the structured pass without adding to `protected`,
            // so a real closing tag on the same line (when no later close exists) is not swallowed.
            Some((i, false))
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

/// Scans a JS template literal starting at `` ` `` (`from`), tracking nested `${ ... }`
/// interpolations, braces, strings, comments, and nested template literals.
/// Balanced nested literals are recorded into `protected` even if the outer template is unfinished.
fn skip_js_template(
    bytes: &[u8],
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> (usize, bool) {
    let len = bytes.len();
    let mut i = from.saturating_add(1);
    let mut in_template = true;
    let mut brace_depths: Vec<usize> = Vec::new();
    let mut template_starts: Vec<usize> = vec![from];
    while i < len {
        let c = bytes.get(i).copied().unwrap_or(0);
        if in_template {
            if c == b'\\' {
                i = i.saturating_add(2);
                continue;
            }
            if c == b'`' {
                i = i.saturating_add(1);
                let start = template_starts.pop().unwrap_or(from);
                if brace_depths.is_empty() {
                    return (i, true);
                }
                protected.push((start, i));
                in_template = false;
                continue;
            }
            if c == b'$' && byte_at(bytes, i.saturating_add(1)) == Some(b'{') {
                brace_depths.push(1);
                in_template = false;
                i = i.saturating_add(2);
                continue;
            }
            i = i.saturating_add(1);
        } else if c == b'{' {
            if let Some(top) = brace_depths.last_mut() {
                *top = top.saturating_add(1);
            }
            i = i.saturating_add(1);
        } else if c == b'}' {
            i = i.saturating_add(1);
            if let Some(top) = brace_depths.last_mut() {
                *top = top.saturating_sub(1);
                if *top == 0 {
                    brace_depths.pop();
                    in_template = true;
                }
            }
        } else if c == b'`' {
            template_starts.push(i);
            in_template = true;
            i = i.saturating_add(1);
        } else if let Some((next, closed)) = skip_js_non_template_token(bytes, i) {
            if closed {
                protected.push((i, next));
            }
            i = next;
        } else {
            i = i.saturating_add(1);
        }
    }
    (len, false)
}

/// Advances past a JS string, template literal, or comment starting at `from`, returning
/// `(next_pos, closed)` or `None` if `from` does not begin one.
fn skip_js_token(
    bytes: &[u8],
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, bool)> {
    if byte_at(bytes, from) == Some(b'`') {
        Some(skip_js_template(bytes, from, protected))
    } else {
        skip_js_non_template_token(bytes, from)
    }
}

const JSX_PREFIX_KW: &[&[u8]] = &[
    b"return", b"yield", b"await", b"throw", b"case", b"else", b"default", b"typeof", b"void",
    b"delete", b"in", b"of",
];

/// Returns true when `<` at `at` begins a JSX opening tag (or fragment `<>`) rather than a
/// comparison operator or TypeScript generic parameter list.
fn is_jsx_open_start(bytes: &[u8], at: usize, prev_blocks_jsx: bool) -> bool {
    let Some(next) = byte_at(bytes, at.saturating_add(1)) else {
        return false;
    };
    if prev_blocks_jsx {
        return false;
    }
    if next == b'>' {
        return true;
    }
    if !(next.is_ascii_alphabetic() || matches!(next, b'_' | b'$')) {
        return false;
    }
    let mut k = at.saturating_add(2);
    while byte_at(bytes, k)
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.' | b':' | b'-'))
    {
        k += 1;
    }
    let t = skip_ws_and_comments_fwd(bytes, k);
    if byte_at(bytes, t) == Some(b'<') {
        let Some(after_args) = skip_ts_type_args(bytes, t, None) else {
            return false;
        };
        k = after_args;
    }
    match byte_at(bytes, k) {
        Some(b'>' | b'/') => true,
        Some(b) if b.is_ascii_whitespace() => {
            let mut m = k;
            while byte_at(bytes, m).is_some_and(|c| c.is_ascii_whitespace()) {
                m += 1;
            }
            if bytes.get(m..m.saturating_add(7)) == Some(b"extends")
                && byte_at(bytes, m.saturating_add(7)).is_some_and(|c| c.is_ascii_whitespace())
            {
                return false;
            }
            byte_at(bytes, m).is_some_and(|c| {
                c.is_ascii_alphabetic() || matches!(c, b'>' | b'/' | b'_' | b'$' | b'{')
            })
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ExprState {
    blocks_jsx: bool,
    was_dot: bool,
}

#[derive(Debug, Clone, Copy)]
enum JsxFrame {
    Tag,
    Text,
    Expr(usize, ExprState),
}

fn set_expr(stack: &mut [JsxFrame], top: &mut ExprState, blocks_jsx: bool, was_dot: bool) {
    let target = match stack.last_mut() {
        Some(JsxFrame::Expr(_, state)) => state,
        _ => top,
    };
    *target = ExprState {
        blocks_jsx,
        was_dot,
    };
}

fn find_close_js(
    content: &str,
    from: usize,
    jsx: bool,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    let mut stack: Vec<JsxFrame> = Vec::new();
    let mut top_expr = ExprState::default();
    while i < len {
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        let b = bytes.get(i).copied().unwrap_or(0);
        match stack.last().copied() {
            None | Some(JsxFrame::Expr(..)) => {
                let expr = match stack.last() {
                    Some(JsxFrame::Expr(_, state)) => *state,
                    _ => top_expr,
                };
                if b == b'/' && byte_at(bytes, i.saturating_add(1)) == Some(b'/') {
                    match scan_line_comment(
                        content,
                        i.saturating_add(2),
                        CommentLang::Js,
                        None,
                        protected,
                    ) {
                        Ok(found) => return Some(found),
                        Err(next) => i = next,
                    }
                } else if let Some((next, closed)) = skip_js_token(bytes, i, protected) {
                    if closed {
                        protected.push((i, next));
                    }
                    if b != b'/' {
                        set_expr(&mut stack, &mut top_expr, true, false);
                    }
                    i = next;
                } else if b.is_ascii_whitespace() {
                    i += 1;
                } else if b == b'{' || b == b'}' {
                    if b == b'{' {
                        if let Some(JsxFrame::Expr(depth, _)) = stack.last_mut() {
                            *depth = depth.saturating_add(1);
                        }
                    } else if let Some(JsxFrame::Expr(depth, _)) = stack.last_mut() {
                        *depth = depth.saturating_sub(1);
                        if *depth == 0 {
                            stack.pop();
                            i += 1;
                            continue;
                        }
                    }
                    set_expr(&mut stack, &mut top_expr, false, false);
                    i += 1;
                } else if jsx && b == b'<' && is_jsx_open_start(bytes, i, expr.blocks_jsx) {
                    let frag = byte_at(bytes, i.saturating_add(1)) == Some(b'>');
                    stack.push(if frag { JsxFrame::Text } else { JsxFrame::Tag });
                    i = i.saturating_add(if frag { 2 } else { 1 });
                } else if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') {
                    let start = i;
                    i += 1;
                    while byte_at(bytes, i)
                        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
                    {
                        i += 1;
                    }
                    let blocks = expr.was_dot
                        || !bytes
                            .get(start..i)
                            .is_some_and(|w| JSX_PREFIX_KW.contains(&w));
                    set_expr(&mut stack, &mut top_expr, blocks, false);
                } else if bytes.get(i..i.saturating_add(3)) == Some(b"...") {
                    set_expr(&mut stack, &mut top_expr, false, false);
                    i += 3;
                } else {
                    let was_dot = b == b'.';
                    let blocks = was_dot || b.is_ascii_digit() || matches!(b, b')' | b']');
                    set_expr(&mut stack, &mut top_expr, blocks, was_dot);
                    i += 1;
                }
            }
            Some(JsxFrame::Tag) => {
                if b == b'"' || b == b'\'' {
                    let start = i;
                    i += 1;
                    while i < len && bytes.get(i).copied() != Some(b) {
                        i += 1;
                    }
                    if i < len {
                        i += 1;
                        protected.push((start, i));
                    }
                } else if b == b'{' {
                    stack.push(JsxFrame::Expr(1, ExprState::default()));
                    i += 1;
                } else if b == b'/' && byte_at(bytes, i.saturating_add(1)) == Some(b'>') {
                    stack.pop();
                    i = i.saturating_add(2);
                } else if b == b'<' {
                    i = skip_ts_type_args(bytes, i, Some(protected)).unwrap_or(i + 1);
                } else if b == b'>' {
                    if let Some(top) = stack.last_mut() {
                        *top = JsxFrame::Text;
                    }
                    i += 1;
                } else if b == b'/' && byte_at(bytes, i.saturating_add(1)) == Some(b'/') {
                    match scan_line_comment(
                        content,
                        i.saturating_add(2),
                        CommentLang::Js,
                        None,
                        protected,
                    ) {
                        Ok(found) => return Some(found),
                        Err(next) => i = next,
                    }
                } else if b == b'/'
                    && byte_at(bytes, i.saturating_add(1)) == Some(b'*')
                    && let Some((next, closed)) = skip_js_non_template_token(bytes, i)
                {
                    if closed {
                        protected.push((i, next));
                    }
                    i = next;
                } else {
                    i += 1;
                }
            }
            Some(JsxFrame::Text) => {
                if b == b'{' {
                    stack.push(JsxFrame::Expr(1, ExprState::default()));
                    i += 1;
                } else if b == b'<' && byte_at(bytes, i.saturating_add(1)) == Some(b'/') {
                    let mut k = i.saturating_add(2);
                    while k < len && !matches!(byte_at(bytes, k), Some(b'>' | b'<')) {
                        k += 1;
                    }
                    if byte_at(bytes, k) == Some(b'>') {
                        stack.pop();
                        i = k.saturating_add(1);
                    } else {
                        i += 1;
                    }
                } else if b == b'<' && is_jsx_open_start(bytes, i, false) {
                    let frag = byte_at(bytes, i.saturating_add(1)) == Some(b'>');
                    stack.push(if frag { JsxFrame::Text } else { JsxFrame::Tag });
                    i = i.saturating_add(if frag { 2 } else { 1 });
                } else {
                    i += 1;
                }
            }
        }
    }
    None
}

fn find_close_code(
    content: &str,
    from: usize,
    protected: &mut Vec<(usize, usize)>,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    let mut line_is_js = false;
    let mut at_line_start = true;
    let mut prev_is_floor_lhs = false;
    while i < len {
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'\n' {
            line_is_js = false;
            at_line_start = true;
            prev_is_floor_lhs = false;
            i += 1;
            continue;
        }
        if matches!(b, b' ' | b'\t') {
            i += 1;
            continue;
        }
        let was_line_start = at_line_start;
        let was_floor_lhs = prev_is_floor_lhs;
        at_line_start = false;
        prev_is_floor_lhs = false;
        if b == b'#' {
            if is_js_private_ident(bytes, i) {
                i += 1;
            } else {
                match scan_line_comment(
                    content,
                    i.saturating_add(1),
                    CommentLang::Code,
                    None,
                    protected,
                ) {
                    Ok(found) => return Some(found),
                    Err(next) => i = next,
                }
            }
        } else if b == b'/' && byte_at(bytes, i.saturating_add(1)) == Some(b'/') {
            if !line_is_js && was_floor_lhs && has_floor_div_rhs(bytes, i.saturating_add(2)) {
                i = i.saturating_add(2);
            } else {
                match scan_line_comment(
                    content,
                    i.saturating_add(2),
                    CommentLang::Code,
                    None,
                    protected,
                ) {
                    Ok(found) => return Some(found),
                    Err(next) => i = next,
                }
            }
        } else if (b == b'"' || b == b'\'')
            && byte_at(bytes, i + 1) == Some(b)
            && byte_at(bytes, i + 2) == Some(b)
        {
            let (next, closed) = skip_triple_quoted(bytes, i, b);
            if closed {
                protected.push((i, next));
            }
            i = next;
        } else if let Some((next, closed)) = skip_js_token(bytes, i, protected) {
            if closed {
                protected.push((i, next));
            }
            i = next;
        } else {
            if was_line_start && starts_js_line(content, i) {
                line_is_js = true;
            }
            if b == b'=' && byte_at(bytes, i.saturating_add(1)) == Some(b'>') {
                line_is_js = true;
                i = i.saturating_add(2);
            } else if matches!(b, b'=' | b'!')
                && byte_at(bytes, i.saturating_add(1)) == Some(b'=')
                && byte_at(bytes, i.saturating_add(2)) == Some(b'=')
            {
                line_is_js = true;
                i = i.saturating_add(3);
            } else {
                prev_is_floor_lhs = b.is_ascii_alphanumeric() || matches!(b, b'_' | b')' | b']');
                i += 1;
            }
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
    let (wrapper_at, mut wrapper) =
        wrapper_fence(bytes, from).map_or((0, None), |(at, n)| (at, Some(n)));
    let mut i = from;
    while i < len {
        if let Some(end) = close_at(content, i) {
            return Some((i, end));
        }
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'`' {
            match wrapper.filter(|_| i > wrapper_at) {
                Some(w) if let Some(next) = wrapper_close_end(content, i, w) => {
                    wrapper = None;
                    i = next;
                }
                // One step per run keeps long delimiter runs linear.
                _ => i += backtick_run(bytes, i).max(1),
            }
        } else if b == b'#' {
            let start = i;
            match scan_line_comment(
                content,
                i.saturating_add(1),
                CommentLang::Python,
                wrapper,
                protected,
            ) {
                Ok(found) => return Some(found),
                Err(next) => {
                    protected.push((start, next));
                    i = next;
                }
            }
        } else if b == b'\'' || b == b'"' {
            let (next, closed) =
                if byte_at(bytes, i + 1) == Some(b) && byte_at(bytes, i + 2) == Some(b) {
                    skip_triple_quoted(bytes, i, b)
                } else {
                    skip_js_non_template_token(bytes, i).unwrap_or((i + 1, false))
                };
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
        if byte_at(bytes, i) == Some(b'"')
            && let Some((next, closed)) = skip_js_non_template_token(bytes, i)
        {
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

fn in_protected(pos: usize, protected: &[(usize, usize)]) -> bool {
    protected
        .iter()
        .any(|&(start, end)| pos >= start && pos < end)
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
        CloseScan::Js => find_close_js(content, from, false, &mut protected),
        CloseScan::Jsx => find_close_js(content, from, true, &mut protected),
        CloseScan::Python => find_close_python(content, from, &mut protected),
        CloseScan::Json => find_close_json(content, from, &mut protected),
        CloseScan::Html => close_html::find_close_html(content, from, &mut protected),
        CloseScan::Code => find_close_code(content, from, &mut protected),
        CloseScan::Heuristic => None,
    };
    scanned.or_else(|| find_close_heuristic(content, from, &protected))
}
