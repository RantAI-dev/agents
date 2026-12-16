//! HTML and `<script>` raw-text closing-tag scanner for `<rantai-artifact>`.

use super::super::markdown;
use super::{byte_at, close_at, skip_js_token};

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
        if let Some((next, closed)) = skip_js_token(bytes, i, protected) {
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

pub(super) fn find_close_html(
    content: &str,
    from: usize,
    protected: &mut Vec<(usize, usize)>,
    markdown: bool,
) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = from;
    // The body can begin with a fence immediately after the header.
    let body = content.get(from..)?;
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
        if markdown && matches!(b, b'`' | b'~') {
            let at = i - from;
            let next = if b == b'`' {
                Some(markdown::skip_backtick_run(body, at, at))
            } else {
                markdown::skip_fence(body, at, at)
            };
            // An unmatched wrapper leaves the true close available to recovery.
            if next == Some(at) {
                return None;
            }
            if let Some(end) = next {
                protected.push((i, from + end));
                i = from + end;
            } else {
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
