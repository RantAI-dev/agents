//! Outer discovery of an eligible opening tag in an answer, skipping prose examples.

use super::markdown::{
    backslash_escaped, first_open_run, html_comment_end, is_blockquote_line, is_heading_line,
    is_indented_code_line, span_close_after,
};
use super::{NAME, byte_at, str_slice};

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn previous_char(content: &str, at: usize) -> Option<char> {
    str_slice(content, 0..at).chars().next_back()
}

fn next_char(content: &str, at: usize) -> Option<char> {
    str_slice(content, at..content.len()).chars().next()
}

/// In prose a single quote after a letter or number is an apostrophe, not an opening quote.
fn opens_quote(content: &str, at: usize, quote: u8) -> bool {
    quote != b'\'' || !previous_char(content, at).is_some_and(is_word_char)
}

/// Within a single-quoted example, apostrophes in contractions do not close the example.
fn is_quote_end(content: &str, at: usize, quote: u8) -> bool {
    if quote != b'\'' {
        return true;
    }
    !(previous_char(content, at).is_some_and(is_word_char)
        && next_char(content, at + 1).is_some_and(is_word_char))
}

fn find_quote_end(content: &str, from: usize, quote: u8) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut k = from + 1;
    while k < bytes.len() {
        if byte_at(bytes, k) == Some(b'\n')
            && content
                .get(k + 1..)?
                .trim_start_matches([' ', '\t', '\r'])
                .starts_with('\n')
        {
            return None;
        }
        // Attribute quotes are not closing delimiters for surrounding prose.
        if byte_at(bytes, k) == Some(b'<') && opener_at(content, k) {
            k = super::open_tag_end(content, k + NAME.len())? + 1;
            continue;
        }
        if byte_at(bytes, k) == Some(quote)
            && !backslash_escaped(bytes, k)
            && is_quote_end(content, k, quote)
        {
            return Some(k + 1);
        }
        k += 1;
    }
    None
}

fn opener_at(content: &str, at: usize) -> bool {
    content
        .get(at..at.saturating_add(NAME.len()))
        .is_some_and(|part| part.eq_ignore_ascii_case(NAME))
        && str_slice(content, at.saturating_add(NAME.len())..content.len())
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() || c == '/' || c == '>')
}

fn is_fence_close(current: &str, run: &str, rest: &str) -> bool {
    run.starts_with(current) && rest.trim().is_empty()
}

pub(super) fn find_open_tag(content: &str, from: usize) -> Option<usize> {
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
        let mark = if line_start {
            super::markdown::fence_line(line)
        } else {
            None
        };
        if let Some(current) = &fence {
            if let Some((run, rest)) = &mark
                && is_fence_close(current, run, rest)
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
            let spans = super::close::prose_spans(line);
            // A run left open on its line can close later in the paragraph; the tags between are
            // examples, and the search resumes after the closing run.
            let cross = first_open_run(line, &spans)
                .filter(|_| !line_start || !is_heading_line(line))
                .and_then(|(p, n)| span_close_after(content, stop, n).map(|c| (at + p, c + n)));
            let hay_end = cross.map_or((stop + 1).min(content.len()), |(p, _)| p);
            let mut span_q = 0;
            let mut k = at;
            let mut jump: Option<usize> = None;
            while k < hay_end {
                while spans.get(span_q).is_some_and(|&(_, end)| at + end <= k) {
                    span_q += 1;
                }
                if let Some(&(start, end)) = spans.get(span_q)
                    && k >= at + start
                    && k < at + end
                {
                    k = at + end;
                    continue;
                }
                match byte_at(content.as_bytes(), k) {
                    Some(quote @ (b'"' | b'\'')) => {
                        if !backslash_escaped(content.as_bytes(), k)
                            && opens_quote(content, k, quote)
                            && let Some(end) = find_quote_end(content, k, quote)
                        {
                            if end <= hay_end {
                                k = end;
                                continue;
                            }
                            let end = if let Some((_, resume)) = cross
                                && end > cross.map_or(end, |(open, _)| open)
                            {
                                end.max(resume)
                            } else {
                                end
                            };
                            jump = Some(end);
                            break;
                        }
                        k += 1;
                    }
                    Some(b'<') => {
                        if let Some(end) = html_comment_end(content, k) {
                            if end >= content.len() {
                                return None;
                            }
                            if end <= hay_end {
                                k = end;
                                continue;
                            }
                            let end = if let Some((_, resume)) = cross
                                && end > cross.map_or(end, |(open, _)| open)
                            {
                                end.max(resume)
                            } else {
                                end
                            };
                            jump = Some(end);
                            break;
                        }
                        if opener_at(content, k) {
                            return Some(k);
                        }
                        k += 1;
                    }
                    _ => k += 1,
                }
            }
            if let Some(target) = jump {
                prev_blank = false;
                in_indented_code = false;
                at = target.max(at + 1);
                continue;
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
