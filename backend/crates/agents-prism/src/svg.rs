//! Source diagnostics for SVG Prism bodies: well-formed XML with exactly one `<svg>` root.
//!
//! Moved from `agents-server` so the nightly eval (`agents-eval`) and the server's
//! post-save validation run the same checks instead of copies.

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
                2 + tail
                    .find(|c: char| {
                        !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
                    })
                    .unwrap_or(tail.len())
            });
            let name = rest
                .get(2..name_end)
                .unwrap_or_default()
                .to_ascii_lowercase();
            match rest.get(name_end..).and_then(|tail| tail.find('>')) {
                Some(tag_end) => {
                    let popped = stack.pop();
                    if popped.as_deref() != Some(name.as_str()) {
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
                1 + tail
                    .find(|c: char| {
                        !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
                    })
                    .unwrap_or(tail.len())
            });
            let name = rest
                .get(1..name_end)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if name.is_empty() {
                diagnostics.push("malformed tag".to_owned());
                break;
            }
            // Find the closing `>` honoring quoted attribute values, and note a trailing `/`.
            let mut quote = 0_u8;
            let mut tag_end: Option<usize> = None;
            let mut self_closing = false;
            for (offset, byte) in rest.bytes().enumerate().skip(name_end) {
                if quote != 0 {
                    if byte == quote {
                        quote = 0;
                    }
                } else if byte == b'"' || byte == b'\'' {
                    quote = byte;
                } else if byte == b'>' {
                    let before = rest.get(..offset).unwrap_or_default().trim_end();
                    self_closing = before.ends_with('/');
                    tag_end = Some(offset);
                    break;
                }
            }
            let Some(tag_end) = tag_end else {
                diagnostics.push(format!("unterminated tag <{name}>"));
                break;
            };
            if has_bare_ampersand(rest.get(..tag_end).unwrap_or_default()) {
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
                stack.push(name);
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
    diagnostics
}
