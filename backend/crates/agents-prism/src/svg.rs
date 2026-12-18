//! Source diagnostics for SVG Prism bodies: well-formed XML with exactly one `<svg>` root.
//!
//! Moved from `agents-server` so the nightly eval (`agents-eval`) and the server's
//! post-save validation run the same checks instead of copies.

use std::collections::HashSet;

/// Diagnostics cap, matching the server's stored-diagnostics cap.
const MAX_DIAGNOSTICS: usize = 5;

/// A `&` that starts no XML entity stops a browser from showing the SVG as an image.
fn has_bare_ampersand(text: &str) -> bool {
    text.split('&').skip(1).any(|after| {
        let Some((name, _)) = after.split_once(';') else {
            return true;
        };
        let code = name.strip_prefix('#').is_some_and(|code| {
            code.strip_prefix('x').map_or_else(
                || !code.is_empty() && code.bytes().all(|b| b.is_ascii_digit()),
                |hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            )
        });
        !code && !matches!(name, "amp" | "lt" | "gt" | "quot" | "apos")
    })
}

const BARE_AMPERSAND: &str = "an & on its own breaks the image; write &amp; instead";

const ALLOWED_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "path",
    "circle",
    "ellipse",
    "rect",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "defs",
    "lineargradient",
    "radialgradient",
    "stop",
    "clippath",
    "mask",
    "title",
    "desc",
    "style",
];

fn forbidden_attribute_value(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.contains("data:")
        || lower.contains("javascript:")
        || lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("file:")
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')
}

fn parse_attributes(attr_text: &str, diagnostics: &mut Vec<String>) {
    let mut at = 0_usize;
    let mut seen: HashSet<String> = HashSet::new();
    while at < attr_text.len() {
        let rest = attr_text.get(at..).unwrap_or_default();
        let trimmed = rest.trim_start();
        at = at.saturating_add(rest.len().saturating_sub(trimmed.len()));
        let rest = attr_text.get(at..).unwrap_or_default();
        if rest.is_empty() {
            break;
        }
        let name_end = rest.find(|c: char| !is_name_char(c)).unwrap_or(rest.len());
        let name = rest.get(..name_end).unwrap_or_default();
        if name.is_empty() {
            diagnostics.push("malformed attribute".to_owned());
            break;
        }
        at = at.saturating_add(name_end);
        let after_name = attr_text.get(at..).unwrap_or_default();
        let trimmed_name = after_name.trim_start();
        at = at.saturating_add(after_name.len().saturating_sub(trimmed_name.len()));
        let after_name = attr_text.get(at..).unwrap_or_default();
        let Some(after_eq) = after_name.strip_prefix('=') else {
            diagnostics.push(format!("attribute {name} must have a quoted value"));
            break;
        };
        let trimmed_eq = after_eq.trim_start();
        at = at
            .saturating_add(1)
            .saturating_add(after_eq.len().saturating_sub(trimmed_eq.len()));
        let value_rest = attr_text.get(at..).unwrap_or_default();
        let Some(quote) = value_rest
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\''))
        else {
            diagnostics.push(format!("attribute {name} must have a quoted value"));
            break;
        };
        let quote_len = quote.len_utf8();
        let value_start = at.saturating_add(quote_len);
        let value_tail = attr_text.get(value_start..).unwrap_or_default();
        let Some(close_at) = value_tail.find(quote) else {
            diagnostics.push(format!("unterminated attribute value for {name}"));
            break;
        };
        let value = value_tail.get(..close_at).unwrap_or_default();
        if value.contains('<') {
            diagnostics.push(format!("attribute {name} contains an unescaped <"));
        }
        let lower_name = name.to_ascii_lowercase();
        if lower_name.starts_with("on") {
            diagnostics.push(format!("event attribute {name} is not allowed"));
        }
        if lower_name == "href" || lower_name == "xlink:href" {
            diagnostics.push(format!("embedded link attribute {name} is not allowed"));
        }
        if lower_name == "xmlns" || lower_name.starts_with("xmlns:") {
            if !matches!(
                value.trim(),
                "http://www.w3.org/2000/svg" | "http://www.w3.org/1999/xlink"
            ) {
                diagnostics.push(format!("unexpected namespace in attribute {name}"));
            }
        } else if forbidden_attribute_value(value) {
            diagnostics.push(format!("external or embedded resource in attribute {name}"));
        }
        if !seen.insert(name.to_owned()) {
            diagnostics.push(format!("duplicate attribute {name}"));
        }
        at = value_start
            .saturating_add(close_at)
            .saturating_add(quote_len);
        let after_value = attr_text.get(at..).unwrap_or_default();
        if !after_value.is_empty() && !after_value.starts_with(char::is_whitespace) {
            diagnostics.push("attributes must be separated by whitespace".to_owned());
            break;
        }
    }
}

/// Diagnostics for an SVG body: well-formed, with exactly one `<svg>` root element.
#[must_use]
pub fn svg_diagnostics(body: &str) -> Vec<String> {
    let mut diagnostics: Vec<String> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut roots = 0_usize;
    let mut rest = body;
    while !rest.is_empty() {
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            match after_comment.find("-->") {
                Some(end) => {
                    rest = after_comment
                        .get(end.saturating_add(3)..)
                        .unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated XML comment".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("<![CDATA[") {
            match rest.find("]]>") {
                Some(end) => {
                    rest = rest.get(end.saturating_add(3)..).unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated CDATA section".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("<?") {
            match rest.find("?>") {
                Some(end) => {
                    rest = rest.get(end.saturating_add(2)..).unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated processing instruction".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("<!") {
            match rest.get(2..).and_then(|tail| tail.find('>')) {
                Some(end) => {
                    rest = rest.get(end.saturating_add(3)..).unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated declaration".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("</") {
            let name_end = rest.get(2..).map_or(2, |tail| {
                2 + tail.find(|c: char| !is_name_char(c)).unwrap_or(tail.len())
            });
            let name = rest.get(2..name_end).unwrap_or_default();
            match rest.get(name_end..).and_then(|tail| tail.find('>')) {
                Some(tag_end) => {
                    let trailing = rest
                        .get(name_end..name_end.saturating_add(tag_end))
                        .unwrap_or_default();
                    if !trailing.trim().is_empty() {
                        diagnostics.push(format!("malformed closing tag </{name}>"));
                    }
                    let popped = stack.pop();
                    if popped.as_deref() != Some(name) {
                        diagnostics.push(format!("unexpected closing tag </{name}>"));
                    }
                    rest = rest
                        .get(name_end.saturating_add(tag_end).saturating_add(1)..)
                        .unwrap_or_default();
                }
                None => {
                    diagnostics.push(format!("unterminated closing tag </{name}>"));
                    break;
                }
            }
        } else if rest.starts_with('<') {
            let name_end = rest.get(1..).map_or(1, |tail| {
                1 + tail.find(|c: char| !is_name_char(c)).unwrap_or(tail.len())
            });
            let name = rest.get(1..name_end).unwrap_or_default();
            if name.is_empty() {
                diagnostics.push("malformed tag".to_owned());
                break;
            }
            if !ALLOWED_ELEMENTS.contains(&name.to_ascii_lowercase().as_str()) {
                diagnostics.push(format!(
                    "element <{name}> is not allowed; SVG supports shapes and paths only"
                ));
            }
            // Find the closing `>` honoring quoted attribute values, and note a trailing `/`.
            let mut quote = 0_u8;
            let mut tag_end: Option<usize> = None;
            for (offset, byte) in rest.bytes().enumerate().skip(name_end) {
                if quote != 0 {
                    if byte == quote {
                        quote = 0;
                    }
                } else if byte == b'"' || byte == b'\'' {
                    quote = byte;
                } else if byte == b'>' {
                    tag_end = Some(offset);
                    break;
                }
            }
            let Some(tag_end) = tag_end else {
                diagnostics.push(format!("unterminated tag <{name}>"));
                break;
            };
            let raw_tag = rest.get(..tag_end).unwrap_or_default();
            let before_close = raw_tag.trim_end();
            let self_closing = before_close.ends_with('/');
            let before_slash = if self_closing {
                before_close.strip_suffix('/').unwrap_or(before_close)
            } else {
                before_close
            };
            let attr_text = before_slash.get(name_end..).unwrap_or_default();
            parse_attributes(attr_text, &mut diagnostics);
            if has_bare_ampersand(raw_tag) {
                diagnostics.push(BARE_AMPERSAND.to_owned());
            }
            if stack.is_empty() {
                roots += 1;
                if roots == 1 && name != "svg" {
                    diagnostics.push(format!("root element is <{name}>, not <svg>"));
                }
                if roots > 1 {
                    diagnostics.push("more than one root element".to_owned());
                }
            }
            if !self_closing {
                stack.push(name.to_owned());
            }
            rest = rest.get(tag_end.saturating_add(1)..).unwrap_or_default();
        } else {
            let text_end = rest.find('<').unwrap_or(rest.len());
            let text = rest.get(..text_end).unwrap_or_default();
            if has_bare_ampersand(text) {
                diagnostics.push(BARE_AMPERSAND.to_owned());
            }
            if stack.is_empty() && !text.trim().is_empty() {
                diagnostics.push("text outside the root element".to_owned());
            }
            rest = rest.get(text_end..).unwrap_or_default();
        }
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            break;
        }
    }
    if let Some(unclosed) = stack.last() {
        diagnostics.push(format!("unclosed element <{unclosed}>"));
    }
    if roots == 0 {
        diagnostics.push("no root element".to_owned());
    }
    if body.trim().is_empty() {
        diagnostics.push("empty SVG".to_owned());
    }
    diagnostics.truncate(MAX_DIAGNOSTICS);
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::svg_diagnostics;

    #[test]
    fn matching_case_tags_and_quoted_unique_attributes_pass() {
        assert!(
            svg_diagnostics(
                "<svg viewBox=\"0 0 10 10\"><g id=\"a\"><rect width=\"10\"/></g></svg>"
            )
            .is_empty()
        );
        assert!(svg_diagnostics("<svg><text>hi</text></svg>").is_empty());
        assert!(svg_diagnostics("<svg><g data-x='1'><path d=\"M0 0\"/></g></svg>").is_empty());
    }

    #[test]
    fn mismatched_case_tags_are_rejected() {
        let diagnostics = svg_diagnostics("<svg><g></G></svg>");
        assert!(
            diagnostics
                .iter()
                .any(|d| d.contains("unexpected closing tag")),
            "{diagnostics:?}"
        );
        let upper_root = svg_diagnostics("<SVG><g></g></SVG>");
        assert!(
            upper_root.iter().any(|d| d.contains("root element")),
            "{upper_root:?}"
        );
    }

    #[test]
    fn unquoted_attributes_are_rejected() {
        let diagnostics = svg_diagnostics("<svg><rect width=10/></svg>");
        assert!(
            diagnostics.iter().any(|d| d.contains("quoted value")),
            "{diagnostics:?}"
        );
        let control = svg_diagnostics("<svg><rect width=\"10\"/></svg>");
        assert!(control.is_empty(), "{control:?}");
    }

    #[test]
    fn duplicate_attributes_are_rejected() {
        let diagnostics = svg_diagnostics("<svg><rect width=\"1\" width=\"2\"/></svg>");
        assert!(
            diagnostics
                .iter()
                .any(|d| d.contains("duplicate attribute width")),
            "{diagnostics:?}"
        );
        let control = svg_diagnostics("<svg><rect width=\"1\" height=\"2\"/></svg>");
        assert!(control.is_empty(), "{control:?}");
    }

    #[test]
    fn svg_rejects_raster_embedding_links_scripts_and_user_svg_content() {
        for fixture in [
            "<svg><image href=\"data:image/png;base64,AAAA\"/></svg>",
            "<svg><image href=\"https://evil.test/a.png\"/></svg>",
            "<svg><foreignObject><div>hi</div></foreignObject></svg>",
            "<svg><script>alert(1)</script></svg>",
            "<svg><use href=\"https://evil.test/icons.svg#x\"/></svg>",
            "<svg onload=\"alert(1)\"><rect width=\"1\" height=\"1\"/></svg>",
        ] {
            let diagnostics = svg_diagnostics(fixture);
            assert!(!diagnostics.is_empty(), "{fixture} should be rejected");
        }
        for allowed in [
            "<svg viewBox=\"0 0 24 24\"><path d=\"M2 12h20\"/></svg>",
            "<svg><circle cx=\"12\" cy=\"12\" r=\"4\"/><rect x=\"1\" y=\"1\" width=\"2\" height=\"2\"/></svg>",
            "<svg><defs><linearGradient id=\"g\"><stop offset=\"0\" stop-color=\"#000\"/></linearGradient></defs><rect fill=\"url(#g)\" width=\"10\" height=\"10\"/></svg>",
        ] {
            let diagnostics = svg_diagnostics(allowed);
            assert!(diagnostics.is_empty(), "{allowed}: {diagnostics:?}");
        }
    }
}
