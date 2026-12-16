//! Markdown boundaries shared by outer discovery, body protection and lookahead.

use super::byte_at;
use super::close::close_at;

pub(super) fn is_blank_line(line: &str) -> bool {
    line.trim_matches([' ', '\t', '\r']).is_empty()
}

pub(super) fn is_blockquote_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < 3 && byte_at(bytes, i) == Some(b' ') {
        i += 1;
    }
    byte_at(bytes, i) == Some(b'>')
}

pub(super) fn is_indented_code_line(line: &str) -> bool {
    line.starts_with('\t') || line.starts_with("    ")
}

pub(super) fn is_heading_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < 3 && byte_at(bytes, i) == Some(b' ') {
        i += 1;
    }
    let mut hashes = 0;
    while byte_at(bytes, i) == Some(b'#') {
        hashes += 1;
        i += 1;
    }
    (1..=6).contains(&hashes) && matches!(byte_at(bytes, i), None | Some(b' ' | b'\t' | b'\r'))
}

pub(super) fn starts_list_item(line: &str) -> bool {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let text = line.trim_start_matches(' ');
    if line.len() - text.len() > 3 {
        return false;
    }
    ["-", "+", "*", "1.", "1)"].iter().any(|mark| {
        text.strip_prefix(mark)
            .is_some_and(|rest| rest.starts_with([' ', '\t']) && !rest.trim().is_empty())
    })
}

/// A fence line for the tag scanner: up to three spaces, then a run of backticks or tildes.
pub(super) fn fence_line(line: &str) -> Option<(String, String)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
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
    if marker == b'`'
        && bytes
            .get(i..)
            .is_some_and(|rest| rest.iter().take_while(|&&b| b != b'\n').any(|&b| b == b'`'))
    {
        return None;
    }
    Some((line.get(start..i)?.to_owned(), line.get(i..)?.to_owned()))
}

/// True when `at` starts a physical line after at most three spaces. Looks back at most four.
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

fn marker_run(bytes: &[u8], at: usize, marker: u8) -> usize {
    bytes
        .get(at..)
        .map_or(0, |rest| rest.iter().take_while(|&&b| b == marker).count())
}

/// When `at` starts a Markdown fence (with its marker), the line position after its closing
/// fence (or the end of input for an unclosed fence). Closing fences may end before an artifact
/// close tag, since the tag boundary is not part of the Markdown body.
pub(super) fn skip_fence(content: &str, at: usize, unclosed: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let marker = byte_at(bytes, at)?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    if !fence_indent_ok(bytes, at) {
        return None;
    }
    let n = marker_run(bytes, at, marker);
    if n < 3 {
        return None;
    }
    let len = bytes.len();
    let opening_end = bytes
        .get(at + n..)
        .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
        .map_or(len, |p| at + n + p);
    if marker == b'`'
        && bytes
            .get(at + n..opening_end)
            .is_some_and(|rest| rest.contains(&b'`'))
    {
        return None;
    }
    if opening_end >= len {
        return Some(unclosed);
    }
    let mut line_pos = opening_end + 1;
    while line_pos < len {
        let line_end = bytes
            .get(line_pos..)
            .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
            .map_or(len, |p| line_pos + p);
        let mut k = line_pos;
        let mut spaces = 0;
        while spaces < 3 && byte_at(bytes, k) == Some(b' ') {
            k += 1;
            spaces += 1;
        }
        if byte_at(bytes, k) == Some(marker) {
            let m = marker_run(bytes, k, marker);
            if m >= n {
                let mut r = k + m;
                while matches!(byte_at(bytes, r), Some(b' ' | b'\t' | b'\r')) {
                    r += 1;
                }
                if r == line_end || close_at(content, r).is_some() {
                    return Some(r);
                }
            }
        }
        if line_end >= len {
            break;
        }
        line_pos = line_end + 1;
    }
    Some(unclosed)
}

/// Where the next backtick run of exactly `n` starts at or after `from` (CommonMark code span).
/// Returns `None` at a blank line, fence, heading, list item or blockquote boundary.
pub(super) fn span_close_after(content: &str, from: usize, n: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut k = from;
    while k < bytes.len() {
        match byte_at(bytes, k) {
            Some(b'`') => {
                let m = marker_run(bytes, k, b'`');
                if m == n {
                    return Some(k);
                }
                k += m;
            }
            Some(b'\n') => {
                let line_start = k + 1;
                let line_end = bytes
                    .get(line_start..)
                    .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
                    .map_or(bytes.len(), |p| line_start + p);
                let line = content.get(line_start..line_end).unwrap_or_default();
                if is_blank_line(line)
                    || fence_line(line).is_some()
                    || is_heading_line(line)
                    || starts_list_item(line)
                    || is_blockquote_line(line)
                {
                    return None;
                }
                k += 1;
            }
            _ => k += 1,
        }
    }
    None
}

/// Skip a backtick run as Markdown: a fence shields through its closing fence (or end), a code
/// span through its matching run, and an unmatched run is literal text after its opening run.
pub(super) fn skip_backtick_run(content: &str, at: usize, unclosed: usize) -> usize {
    let n = marker_run(content.as_bytes(), at, b'`');
    if n == 0 {
        return at;
    }
    if let Some(end) = skip_fence(content, at, unclosed) {
        return end;
    }
    span_close_after(content, at + n, n).map_or(at + n, |close| close + n)
}

/// The end of an HTML comment starting at `at`, or to the end of input when unclosed.
pub(super) fn html_comment_end(content: &str, at: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    if bytes.get(at..at.saturating_add(4)) != Some(b"<!--") {
        return None;
    }
    Some(
        bytes
            .get(at + 4..)
            .and_then(|rest| rest.windows(3).position(|w| w == b"-->"))
            .map_or(bytes.len(), |p| at + 4 + p + 3),
    )
}

/// The first backtick run on `line` outside every span, as (offset, length).
pub(super) fn first_open_run(line: &str, spans: &[(usize, usize)]) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut spans = spans.iter().peekable();
    let mut i = 0;
    while i < bytes.len() {
        if byte_at(bytes, i) != Some(b'`') {
            i += 1;
            continue;
        }
        let n = marker_run(bytes, i, b'`');
        if backslash_escaped(bytes, i) {
            i += n;
            continue;
        }
        while spans.next_if(|&&(_, b)| b <= i).is_some() {}
        if !spans.peek().is_some_and(|&&(a, _)| a < i + n) {
            return Some((i, n));
        }
        i += n;
    }
    None
}

pub(super) fn backslash_escaped(bytes: &[u8], at: usize) -> bool {
    let mut count = 0;
    let mut k = at;
    while k > 0 && byte_at(bytes, k - 1) == Some(b'\\') {
        count += 1;
        k -= 1;
    }
    count % 2 == 1
}
