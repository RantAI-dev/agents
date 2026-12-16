//! Line-comment lookahead: does a genuine close occur before the next real opener?

use super::super::markdown::{self, is_blank_line};
use super::super::{byte_at, str_slice};
use super::close_lex::{
    CommentLang, comment_text_has_close, is_word_apostrophe, line_end, line_spans, starts_js_line,
    starts_source_line,
};
use super::{
    close_at, has_floor_div_rhs, is_js_private_ident, open_at, skip_js_token, skip_line_string,
    skip_triple_quoted,
};

fn line_before_is_blank(content: &str, newline_pos: usize) -> bool {
    let before = str_slice(content, 0..newline_pos);
    let start = before.rfind('\n').map_or(0, |p| p + 1);
    str_slice(before, start..before.len())
        .chars()
        .all(|c| matches!(c, ' ' | '\t' | '\r'))
}

pub(super) fn has_later_close_before_open(
    content: &str,
    after_pos: usize,
    lang: CommentLang,
    mut wrapper: Option<(u8, usize)>,
) -> bool {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = after_pos;
    let mut scratch = Vec::new();
    let mut line_is_js = false;
    let mut code_line = false;
    let mut at_line_start = false;
    let mut prev_is_floor_lhs = false;
    let mut in_indented_code = false;
    let mut source_example = false;
    while i < len {
        if close_at(content, i).is_some() {
            return true;
        }
        if open_at(bytes, i) {
            return false;
        }
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'\n' {
            let prev_blank = line_before_is_blank(content, i);
            line_is_js = false;
            at_line_start = true;
            prev_is_floor_lhs = false;
            i += 1;
            code_line = starts_source_line(content, i);
            if i < len {
                let nl = line_end(bytes, i);
                let line = str_slice(content, i..nl);
                let blank = is_blank_line(line);
                // A quoted opener in continuing source must not become prose between stream chunks.
                if code_line
                    || ["#", "//", "class "]
                        .iter()
                        .any(|prefix| line.trim_start().starts_with(prefix))
                {
                    source_example |= line
                        .match_indices(['\'', '"'])
                        .any(|(pos, _)| open_at(bytes, i + pos + 1));
                }
                if !blank
                    && markdown::is_indented_code_line(line)
                    && (prev_blank || in_indented_code)
                    && !code_line
                {
                    in_indented_code = true;
                    i = nl;
                    continue;
                }
                if !blank {
                    in_indented_code = false;
                }
            }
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

        if matches!(b, b'`' | b'~')
            && let Some((marker, w)) = wrapper
            && marker == b
            && let Some(next) = super::wrapper_close_end(content, i, marker, w)
        {
            wrapper = None;
            i = next;
            continue;
        }
        if b == b'~' && wrapper.is_none() && !(code_line || line_is_js) {
            if let Some(next) = markdown::skip_fence(content, i, len) {
                i = next;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'<'
            && !(code_line || line_is_js)
            && bytes.get(i..i.saturating_add(4)) == Some(b"<!--")
            && let Some(next) = markdown::html_comment_end(content, i)
        {
            i = next;
            continue;
        }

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
            i = markdown::skip_backtick_run(content, i, len);
        } else if b == b'`' {
            let template = code_line || line_is_js;
            if !template && super::backtick_run(bytes, i) >= 2 {
                // Prose runs of two or more backticks are Markdown examples.
                i = markdown::skip_backtick_run(content, i, len);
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
    source_example
}
