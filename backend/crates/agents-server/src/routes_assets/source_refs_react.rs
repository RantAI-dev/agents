//! React/TSX asset-reference scanner: literal JSX `<img src="...">`, CSS `url(...)` in
//! style attributes and named Lucide imports from the reviewed built-in allowlist.

use super::catalog;
use super::source_refs::{
    ScanResult, classify_literal, find_tag_end, is_space, push_error, push_unique, scan_css,
};

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

fn skip_js_comment(source: &str, at: usize) -> Option<usize> {
    if source.get(at..).is_some_and(|s| s.starts_with("//")) {
        return Some(
            source
                .get(at.saturating_add(2)..)
                .and_then(|rest| rest.find('\n'))
                .map_or(source.len(), |found| {
                    at.saturating_add(2).saturating_add(found).saturating_add(1)
                }),
        );
    }
    if source.get(at..).is_some_and(|s| s.starts_with("/*")) {
        return Some(
            source
                .get(at.saturating_add(2)..)
                .and_then(|rest| rest.find("*/"))
                .map_or(source.len(), |found| {
                    at.saturating_add(2).saturating_add(found).saturating_add(2)
                }),
        );
    }
    None
}

fn skip_js_string(source: &str, at: usize, quote: u8) -> usize {
    let mut p = at.saturating_add(1);
    while let Some(byte) = source.as_bytes().get(p).copied() {
        if byte == b'\\' {
            p = p.saturating_add(2);
            continue;
        }
        p += 1;
        if byte == quote {
            return p;
        }
    }
    source.len()
}

fn skip_template(source: &str, at: usize) -> usize {
    let mut p = at.saturating_add(1);
    while let Some(byte) = source.as_bytes().get(p).copied() {
        if byte == b'\\' {
            p = p.saturating_add(2);
            continue;
        }
        p += 1;
        if byte == b'`' {
            return p;
        }
    }
    source.len()
}

fn skip_braces(source: &str, at: usize) -> usize {
    // `at` points at `{`; returns index just after the matching `}`.
    let mut depth = 0usize;
    let mut p = at;
    while p < source.len() {
        if let Some(after) = skip_js_comment(source, p) {
            p = after;
            continue;
        }
        let Some(byte) = source.as_bytes().get(p).copied() else {
            break;
        };
        match byte {
            b'"' | b'\'' => p = skip_js_string(source, p, byte),
            b'`' => p = skip_template(source, p),
            b'{' => {
                depth += 1;
                p += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                p += 1;
                if depth == 0 {
                    return p;
                }
            }
            _ => p += 1,
        }
    }
    source.len()
}

fn jsx_quoted_value(source: &str, at: usize) -> Option<(usize, usize, usize)> {
    let quote = source.as_bytes().get(at).copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let start = at.saturating_add(1);
    let mut p = start;
    while let Some(byte) = source.as_bytes().get(p).copied() {
        if byte == b'\n' || byte == quote {
            break;
        }
        p += 1;
    }
    Some((start, p, p.saturating_add(1)))
}

fn react_attr(scan: &mut ScanResult, tag: &str, attr: &str, value: &str, start: usize, end: usize) {
    let lower = attr.to_ascii_lowercase();
    if lower == "style" {
        scan_css(value, start, scan);
        return;
    }
    if tag != "img" {
        return;
    }
    if lower == "src" {
        match classify_literal(value, start, end, false) {
            Ok(Some(found)) => scan.refs.push(found),
            Ok(None) => {}
            Err(error) => push_error(scan, error),
        }
    } else if lower == "srcset" && (value.contains("asset:") || value.contains("icon:")) {
        push_error(
            scan,
            "srcset asset references are not supported; use img src",
        );
    }
}

fn scan_react_tag_into(body: &str, start: usize, scan: &mut ScanResult) -> usize {
    let mut at = start.saturating_add(1);
    if body.as_bytes().get(at).copied() == Some(b'/') {
        return find_tag_end(body, at).map_or(body.len(), |end| end.saturating_add(1));
    }
    let name_start = at;
    while let Some(byte) = body.as_bytes().get(at).copied() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':' | b'.' | b'_') {
            at += 1;
        } else {
            break;
        }
    }
    if at == name_start {
        return start.saturating_add(1);
    }
    let tag = body.get(name_start..at).unwrap_or("").to_ascii_lowercase();
    loop {
        while let Some(byte) = body.as_bytes().get(at).copied() {
            if is_space(byte) {
                at += 1;
            } else {
                break;
            }
        }
        let Some(byte) = body.as_bytes().get(at).copied() else {
            return body.len();
        };
        if byte == b'>' {
            return at.saturating_add(1);
        }
        if byte == b'/' {
            at += 1;
            continue;
        }
        if byte == b'{' {
            let end = skip_braces(body, at);
            at = end;
            continue;
        }
        let attr_start = at;
        while let Some(b) = body.as_bytes().get(at).copied() {
            if is_space(b) || matches!(b, b'=' | b'>' | b'/' | b'{') {
                break;
            }
            at += 1;
        }
        if at == attr_start {
            at += 1;
            continue;
        }
        let attr = body.get(attr_start..at).unwrap_or("").to_owned();
        while body.as_bytes().get(at).copied().is_some_and(is_space) {
            at += 1;
        }
        if body.as_bytes().get(at).copied() != Some(b'=') {
            continue;
        }
        at += 1;
        while body.as_bytes().get(at).copied().is_some_and(is_space) {
            at += 1;
        }
        let Some(value_start_byte) = body.as_bytes().get(at).copied() else {
            return body.len();
        };
        if let Some((start_v, end_v, after)) = jsx_quoted_value(body, at) {
            if tag == "img" || attr.eq_ignore_ascii_case("style") {
                let value = body.get(start_v..end_v).unwrap_or("");
                react_attr(scan, &tag, &attr, value, start_v, end_v);
            }
            at = after;
        } else if value_start_byte == b'{' {
            let end = skip_braces(body, at);
            let expr = body
                .get(at.saturating_add(1)..end.saturating_sub(1))
                .unwrap_or("");
            if tag == "img" && attr.eq_ignore_ascii_case("src") {
                push_error(scan, "Dynamic asset expressions are not allowed in img src");
            } else if attr.eq_ignore_ascii_case("style")
                && (expr.contains("asset:") || expr.contains("icon:"))
            {
                push_error(
                    scan,
                    "Dynamic asset expressions are not allowed in CSS styles",
                );
            }
            at = end;
        } else {
            let token_start = at;
            while let Some(b) = body.as_bytes().get(at).copied() {
                if is_space(b) || matches!(b, b'>' | b'/') {
                    break;
                }
                at += 1;
            }
            if tag == "img" && attr.eq_ignore_ascii_case("src") {
                let value = body.get(token_start..at).unwrap_or("");
                push_error(
                    scan,
                    format!("Asset src must be a quoted literal handle: {value}"),
                );
            }
        }
    }
}

fn scan_react_markup(body: &str, scan: &mut ScanResult) {
    let mut at = 0usize;
    while at < body.len() {
        if let Some(after) = skip_js_comment(body, at) {
            at = after;
            continue;
        }
        let Some(byte) = body.as_bytes().get(at).copied() else {
            break;
        };
        if byte == b'"' || byte == b'\'' {
            at = skip_js_string(body, at, byte);
            continue;
        }
        if byte == b'`' {
            at = skip_template(body, at);
            continue;
        }
        if byte == b'<' {
            let next = body.as_bytes().get(at.saturating_add(1)).copied();
            let plausible = next.is_some_and(|b| b.is_ascii_alphabetic())
                || (next == Some(b'/')
                    && body
                        .as_bytes()
                        .get(at.saturating_add(2))
                        .copied()
                        .is_some_and(|b| b.is_ascii_alphabetic()));
            if plausible {
                let ev = scan_react_tag_into(body, at, scan);
                at = ev.max(at.saturating_add(1));
                continue;
            }
        }
        let Some(ch) = body.get(at..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        at = at.saturating_add(ch.len_utf8());
    }
}

fn read_js_string(source: &str, at: usize) -> Option<(String, usize)> {
    let quote = source.as_bytes().get(at).copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let mut out = String::new();
    let mut p = at.saturating_add(1);
    while let Some(byte) = source.as_bytes().get(p).copied() {
        if byte == b'\\' {
            if let Some(escaped) = source.as_bytes().get(p.saturating_add(1)).copied() {
                out.push(escaped as char);
                p += 2;
                continue;
            }
            break;
        }
        if byte == quote {
            return Some((out, p.saturating_add(1)));
        }
        if !byte.is_ascii() {
            let ch = source.get(p..)?.chars().next()?;
            out.push(ch);
            p = p.saturating_add(ch.len_utf8());
            continue;
        }
        out.push(byte as char);
        p += 1;
    }
    None
}

fn ident_at(source: &str, at: usize) -> Option<(String, usize)> {
    let first = source.as_bytes().get(at).copied()?;
    if !is_ident_start(first) {
        return None;
    }
    let mut end = at;
    while source
        .as_bytes()
        .get(end)
        .copied()
        .is_some_and(is_ident_byte)
    {
        end += 1;
    }
    Some((source.get(at..end)?.to_owned(), end))
}

fn skip_ws_comments(source: &str, mut at: usize) -> usize {
    loop {
        let before = at;
        while source.as_bytes().get(at).copied().is_some_and(is_space) {
            at += 1;
        }
        if let Some(after) = skip_js_comment(source, at) {
            at = after;
        }
        if at == before {
            return at;
        }
    }
}

fn validate_import_clause(clause: &str, module: &str, scan: &mut ScanResult) {
    match module {
        "lucide-react" => {
            let trimmed = clause.trim();
            let Some(inner) = trimmed
                .strip_prefix('{')
                .and_then(|value| value.strip_suffix('}'))
            else {
                push_error(
                    scan,
                    "lucide-react imports must be named imports from the built-in allowlist",
                );
                return;
            };
            for item in inner.split(',') {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                let parts: Vec<&str> = item.split_whitespace().collect();
                if parts.first() == Some(&"type") || parts.len() > 3 {
                    push_error(scan, "Unsupported lucide-react import form");
                    continue;
                }
                let source_name = parts.first().copied().unwrap_or("");
                if source_name.is_empty() || !source_name.chars().all(is_ident_byte_char) {
                    push_error(scan, "Unsupported lucide-react import name");
                    continue;
                }
                if let Some(entry) = catalog::lookup_by_import_name(source_name) {
                    push_unique(&mut scan.imported_icons, entry.key.clone());
                } else {
                    push_error(
                        scan,
                        format!(
                            "lucide-react icon is not in the built-in allowlist: {source_name}"
                        ),
                    );
                }
            }
        }
        "react" | "react-dom" | "react-dom/client" | "recharts" => {}
        other => push_error(
            scan,
            format!("Unsupported import module in React source: {other}"),
        ),
    }
}

fn is_ident_byte_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
}

fn parse_import(source: &str, import_at: usize, scan: &mut ScanResult) -> usize {
    let after_kw = import_at.saturating_add("import".len());
    let mut at = skip_ws_comments(source, after_kw);
    if source.as_bytes().get(at).copied() == Some(b'(') {
        push_error(scan, "Dynamic import() is not allowed in React source");
        return at.saturating_add(1);
    }
    if source
        .as_bytes()
        .get(at)
        .copied()
        .is_some_and(|b| b == b'"' || b == b'\'')
    {
        let Some((module, after)) = read_js_string(source, at) else {
            return source.len();
        };
        validate_import_clause("", &module, scan);
        return after;
    }
    let clause_start = at;
    let mut from_at: Option<usize> = None;
    let mut brace_depth = 0usize;
    while at < source.len() {
        if let Some(after) = skip_js_comment(source, at) {
            at = after;
            continue;
        }
        let Some(byte) = source.as_bytes().get(at).copied() else {
            break;
        };
        match byte {
            b'"' | b'\'' => at = skip_js_string(source, at, byte),
            b'`' => at = skip_template(source, at),
            b'{' => {
                brace_depth += 1;
                at += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                at += 1;
            }
            b';' if brace_depth == 0 => break,
            _ if brace_depth == 0 && is_ident_start(byte) => {
                if let Some((word, end)) = ident_at(source, at) {
                    if word == "from" {
                        from_at = Some(at);
                        at = end;
                        break;
                    }
                    at = end;
                } else {
                    at += 1;
                }
            }
            _ => {
                let Some(ch) = source.get(at..).and_then(|rest| rest.chars().next()) else {
                    break;
                };
                at = at.saturating_add(ch.len_utf8());
            }
        }
    }
    let Some(from_at) = from_at else {
        // Not a complete import statement; leave the rest for normal scanning.
        return after_kw;
    };
    let clause = source.get(clause_start..from_at).unwrap_or("");
    let module_start = skip_ws_comments(source, at);
    let Some((module, after_module)) = read_js_string(source, module_start) else {
        push_error(scan, "Import is missing a module string");
        return at;
    };
    validate_import_clause(clause, &module, scan);
    after_module
}

fn banned_call(name: &str) -> Option<&'static str> {
    match name {
        "fetch" => Some("Network fetch() is not allowed in React source"),
        "import" => Some("Dynamic import() is not allowed in React source"),
        "require" => Some("require() is not allowed in React source"),
        "XMLHttpRequest" | "WebSocket" | "EventSource" => {
            Some("Network clients are not allowed in React source")
        }
        _ => None,
    }
}

fn scan_react_code(body: &str, scan: &mut ScanResult) {
    let mut at = 0usize;
    while at < body.len() {
        if let Some(after) = skip_js_comment(body, at) {
            at = after;
            continue;
        }
        let Some(byte) = body.as_bytes().get(at).copied() else {
            break;
        };
        if byte == b'"' || byte == b'\'' {
            at = skip_js_string(body, at, byte);
            continue;
        }
        if byte == b'`' {
            at = skip_template(body, at);
            continue;
        }
        if is_ident_start(byte) {
            let Some((word, end)) = ident_at(body, at) else {
                at += 1;
                continue;
            };
            if word == "import" {
                let next = skip_ws_comments(body, end);
                if body.as_bytes().get(next).copied() == Some(b'(') {
                    push_error(scan, "Dynamic import() is not allowed in React source");
                    at = next.saturating_add(1);
                    continue;
                }
                at = parse_import(body, at, scan);
                continue;
            }
            if let Some(message) = banned_call(&word) {
                let next = skip_ws_comments(body, end);
                if body.as_bytes().get(next).copied() == Some(b'(') {
                    push_error(scan, message);
                }
            }
            at = end;
            continue;
        }
        let Some(ch) = body.get(at..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        at = at.saturating_add(ch.len_utf8());
    }
}

pub(crate) fn scan_react(body: &str) -> ScanResult {
    let mut scan = ScanResult::default();
    scan_react_markup(body, &mut scan);
    scan_react_code(body, &mut scan);
    scan
}
