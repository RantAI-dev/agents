//! Runtime inference for code artifacts that name no language. Mirrors web `artifactInference.ts`.

use super::close::{starts_js_line, starts_ts_decl};
use crate::CodeLanguage;

fn is_js_ident_start(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '_' | '$')
}

fn is_js_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

fn is_module_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.')
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn read_ident(text: &str, from: usize) -> usize {
    let mut k = from;
    for ch in text.get(from..).unwrap_or_default().chars() {
        if !is_js_ident_continue(ch) {
            break;
        }
        k += ch.len_utf8();
    }
    k
}

fn starts_ident(text: &str) -> bool {
    text.chars().next().is_some_and(is_js_ident_start)
}

fn require_from_clause(text: &str) -> bool {
    let rest = text.trim_start();
    let Some(after) = rest.strip_prefix("from") else {
        return false;
    };
    if after.chars().next().is_some_and(is_js_ident_continue) {
        return false;
    }
    let quote = after.trim_start().chars().next();
    matches!(quote, Some('"' | '\''))
}

fn parse_named_import(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('{') else {
        return false;
    };
    let Some(close) = rest.find(['{', '}', ';']) else {
        return false;
    };
    rest.as_bytes().get(close) == Some(&b'}')
        && require_from_clause(rest.get(close + 1..).unwrap_or_default())
}

fn parse_namespace_import(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('*') else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(after_as) = rest.strip_prefix("as") else {
        return false;
    };
    if after_as.chars().next().is_some_and(is_js_ident_continue) {
        return false;
    }
    let rest = after_as.trim_start();
    if !starts_ident(rest) {
        return false;
    }
    let end = read_ident(rest, 0);
    require_from_clause(rest.get(end..).unwrap_or_default())
}

fn parse_default_import(text: &str) -> bool {
    if !starts_ident(text) {
        return false;
    }
    let end = read_ident(text, 0);
    let tail = text.get(end..).unwrap_or_default().trim_start();
    if let Some(after_comma) = tail.strip_prefix(',') {
        let tail = after_comma.trim_start();
        if tail.starts_with('{') {
            return parse_named_import(tail);
        }
        if tail.starts_with('*') {
            return parse_namespace_import(tail);
        }
        return false;
    }
    require_from_clause(tail)
}

fn is_js_import_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("import") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !(first.is_whitespace() || matches!(first, '{' | '*' | '"' | '\'')) {
        return false;
    }
    let mut rest = rest.trim_start();
    if rest.is_empty() {
        return false;
    }
    if rest.starts_with('"') || rest.starts_with('\'') {
        return true;
    }
    let mut stripped_type = false;
    if let Some(after_type) = rest.strip_prefix("type")
        && let Some(next) = after_type.chars().next()
        && (next.is_whitespace() || matches!(next, '{' | '*'))
    {
        let after = if next.is_whitespace() {
            after_type.trim_start()
        } else {
            after_type
        };
        if !after.is_empty() {
            rest = after;
            stripped_type = true;
        }
    }
    if stripped_type && require_from_clause(rest) {
        return true;
    }
    if rest.starts_with('{') {
        return parse_named_import(rest);
    }
    if rest.starts_with('*') {
        return parse_namespace_import(rest);
    }
    if starts_ident(rest) {
        return parse_default_import(rest);
    }
    false
}

fn has_word_boundary_call(body: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = body.get(from..).and_then(|s| s.find(needle)) {
        let at = from + rel;
        let prev = body.get(..at).and_then(|s| s.chars().next_back());
        if prev.is_none_or(|c| !is_word_char(c)) {
            return true;
        }
        from = at + 1;
    }
    false
}

fn js_module(body: &str) -> bool {
    // Imports may continue across line breaks after a binding, comma or from.
    let mut offset = 0;
    for line in body.split('\n') {
        let t = line.trim_start();
        let start = offset + line.len() - t.len();
        offset += line.len() + 1;
        if t.starts_with("import") && is_js_import_line(body.get(start..).unwrap_or_default()) {
            return true;
        }
        if let Some(rest) = t.strip_prefix("export")
            && rest.chars().next().is_some_and(char::is_whitespace)
        {
            return true;
        }
    }
    has_word_boundary_call(body, "require(")
}

fn starts_python_name(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
}

fn read_python_name(text: &str) -> usize {
    let mut k = 0;
    for ch in text.chars() {
        if !(ch.is_alphanumeric() || ch == '_') {
            break;
        }
        k += ch.len_utf8();
    }
    k
}

fn has_def_call(rest: &str) -> bool {
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !first.is_whitespace() {
        return false;
    }
    let body = rest.trim_start();
    if !starts_python_name(body) {
        return false;
    }
    let end = read_python_name(body);
    body.get(end..).is_some_and(|after| after.starts_with('('))
}

fn has_def(t: &str) -> bool {
    if let Some(rest) = t.strip_prefix("def")
        && has_def_call(rest)
    {
        return true;
    }
    let Some(rest) = t.strip_prefix("async") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !first.is_whitespace() {
        return false;
    }
    let after_async = rest.trim_start();
    after_async.strip_prefix("def").is_some_and(has_def_call)
}

fn pythonish(body: &str) -> bool {
    for line in body.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("import")
            && rest.chars().next().is_some_and(char::is_whitespace)
        {
            let module = rest.trim_start();
            if module.chars().next().is_some_and(is_module_char) {
                return true;
            }
        }
        if let Some(rest) = t.strip_prefix("from")
            && rest.chars().next().is_some_and(char::is_whitespace)
        {
            let module = rest.trim_start();
            let consumed: usize = module
                .chars()
                .take_while(|c| is_module_char(*c))
                .map(char::len_utf8)
                .sum();
            if consumed > 0 {
                let tail = module.get(consumed..).unwrap_or_default();
                if tail.chars().next().is_some_and(char::is_whitespace) {
                    let imp = tail.trim_start();
                    if let Some(after) = imp.strip_prefix("import")
                        && after
                            .chars()
                            .next()
                            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                    {
                        return true;
                    }
                }
            }
        }
        if has_def(t) {
            return true;
        }
    }
    has_word_boundary_call(body, "print(")
}

fn has_type_annotation(body: &str) -> bool {
    for (idx, _) in body.match_indices(':') {
        let rest = body.get(idx + 1..).unwrap_or_default().trim_start();
        for keyword in ["string", "number", "boolean"] {
            if let Some(after) = rest.strip_prefix(keyword)
                && !after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return true;
            }
        }
    }
    false
}

fn has_types(body: &str) -> bool {
    if has_type_annotation(body) {
        return true;
    }
    body.lines()
        .any(|line| starts_ts_decl(line.trim_start(), 0))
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
        .any(|line| starts_js_line(line.trim_start(), 0))
        || body.contains("console.");
    if module || jsy {
        return CodeLanguage::Javascript;
    }
    CodeLanguage::Python
}
