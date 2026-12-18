//! Safe server-side rendering of a shared Markdown Prism as a document.
//!
//! Raw HTML in the source is escaped, never passed through. Link destinations are limited
//! to `http`, `https`, `mailto`, fragments and relative paths; image destinations to
//! `https` and raster `data:` URLs, and only where the serving page's CSP allows them.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::render::escape_html_text;

fn markdown_options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS
}

/// One Markdown image node's destination plus its byte span in the source when the image is
/// inline (`![alt](dest)`). Reference-style images carry `span = None` because their destination
/// lives in a link reference definition elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownImageRef {
    pub dest: String,
    pub span: Option<(usize, usize)>,
}

/// Extracts real Markdown image nodes in document order. Code spans, fenced/indented code and
/// literal text never produce image events, so handles there stay ordinary text.
#[must_use]
pub fn scan_image_destinations(source: &str) -> Vec<MarkdownImageRef> {
    let mut out = Vec::new();
    for (event, range) in Parser::new_ext(source, markdown_options()).into_offset_iter() {
        if let Event::Start(Tag::Image { dest_url, .. }) = event {
            out.push(MarkdownImageRef {
                dest: dest_url.into_string(),
                span: inline_dest_span(source, range),
            });
        }
    }
    out
}

/// Finds the destination token inside an inline image node's full source range, following the
/// CommonMark shape: `![alt](dest "title")`, with optional angle brackets around the destination.
fn inline_dest_span(source: &str, range: Range<usize>) -> Option<(usize, usize)> {
    let slice = source.get(range.clone())?;
    let trimmed = slice.trim_end();
    if !trimmed.ends_with(')') {
        return None;
    }
    let open = trimmed.rfind("](")?;
    let open_abs = range.start.saturating_add(open).saturating_add(2);
    let close_abs = range.start.saturating_add(trimmed.len()).saturating_sub(1);
    let bytes = source.as_bytes();
    let mut p = open_abs;
    while p < close_abs && bytes.get(p).is_some_and(u8::is_ascii_whitespace) {
        p += 1;
    }
    if bytes.get(p).copied() == Some(b'<') {
        let start = p.saturating_add(1);
        let mut end = start;
        while end < close_abs && bytes.get(end).copied() != Some(b'>') {
            end += if bytes.get(end).copied() == Some(b'\\') {
                2
            } else {
                1
            };
        }
        return (start <= end && end <= source.len()).then_some((start, end.min(close_abs)));
    }
    let start = p;
    let mut depth = 0usize;
    while p < close_abs {
        let byte = bytes.get(p).copied()?;
        if byte == b'\\' && p.saturating_add(1) < close_abs {
            p += 2;
            continue;
        }
        if byte == b'(' {
            depth += 1;
        } else if byte == b')' {
            if depth == 0 {
                break;
            }
            depth -= 1;
        } else if byte.is_ascii_whitespace() && depth == 0 {
            break;
        }
        p += 1;
    }
    (p > start).then_some((start, p))
}

/// Set like the app's own document view: a readable column, ruled tables, code on a surface.
const DOCUMENT_STYLE: &str = "<style>\
    .doc{max-width:72ch;margin:0 auto;padding:20px 0 48px;overflow-wrap:break-word}\
    .doc h1,.doc h2,.doc h3{line-height:1.25;margin:1.6em 0 .5em}\
    .doc h1{font-size:1.9em;margin-top:0}.doc h2{font-size:1.35em}.doc h3{font-size:1.1em}\
    .doc a{color:var(--ds-accent);text-underline-offset:2px}\
    .doc img{max-width:100%;height:auto}\
    .doc code{font:.88em var(--ds-font-mono);background:var(--ds-surface);border-radius:5px;padding:.1em .35em}\
    .doc pre{overflow:auto;background:var(--ds-surface);border:1px solid var(--ds-border);border-radius:var(--ds-radius);padding:14px 16px}\
    .doc pre code{background:none;padding:0}\
    .doc blockquote{margin:1.2em 0;padding:.8em 1.1em;background:var(--ds-accent-soft);border-radius:var(--ds-radius)}\
    .doc blockquote>:first-child{margin-top:0}.doc blockquote>:last-child{margin-bottom:0}\
    .doc table{display:block;max-width:100%;overflow:auto;border-collapse:collapse;margin:1.2em 0}\
    .doc th,.doc td{text-align:left;padding:8px 14px 8px 0;border-bottom:1px solid var(--ds-border)}\
    .doc hr{border:0;border-top:1px solid var(--ds-border);margin:2em 0}\
    .doc li:has(>input[type=checkbox]){list-style:none;margin-left:-1.4em}\
    </style>";

/// The whole document, styled from the page's theme variables.
#[must_use]
pub fn render_markdown_article(source: &str, page_csp: &str) -> String {
    render_markdown_article_with_resolved(source, page_csp, &[])
}

/// The whole document after server-side handle resolution. `resolved` lists the exact data URIs
/// the server produced for this version, including built-in SVG icons the ordinary URL policy
/// refuses for user-authored Markdown.
#[must_use]
pub fn render_markdown_article_with_resolved(
    source: &str,
    page_csp: &str,
    resolved: &[String],
) -> String {
    format!(
        "{DOCUMENT_STYLE}<article class=\"doc\">{}</article>",
        render_markdown_document_with_resolved(source, page_csp, resolved)
    )
}

/// Renders Markdown to a sanitized HTML fragment for a page served under `page_csp`.
#[must_use]
pub fn render_markdown_document(source: &str, page_csp: &str) -> String {
    render_markdown_document_with_resolved(source, page_csp, &[])
}

/// Renders Markdown with an allowlist of server-resolved destinations (spec §5: resolve before
/// URL policy enforcement).
#[must_use]
pub fn render_markdown_document_with_resolved(
    source: &str,
    page_csp: &str,
    resolved: &[String],
) -> String {
    let options = markdown_options();
    let mut out = String::with_capacity(source.len() + 64);
    let mut link_stack: Vec<bool> = Vec::new();
    let mut image_stack: Vec<ImageState> = Vec::new();
    let mut in_table_head = false;

    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => push_tag(&mut out, &mut image_stack, "<p>"),
                Tag::Heading { level, .. } => {
                    push_tag(&mut out, &mut image_stack, &format!("<h{}>", level as u8))
                }
                Tag::BlockQuote(_) => push_tag(&mut out, &mut image_stack, "<blockquote>"),
                Tag::CodeBlock(kind) => {
                    let class = match kind {
                        pulldown_cmark::CodeBlockKind::Fenced(info) => {
                            let lang = info.split_whitespace().next().unwrap_or("");
                            if lang.is_empty() {
                                String::new()
                            } else {
                                format!(" class=\"language-{}\"", escape_html_text(lang))
                            }
                        }
                        pulldown_cmark::CodeBlockKind::Indented => String::new(),
                    };
                    push_tag(&mut out, &mut image_stack, &format!("<pre><code{class}>"));
                }
                Tag::HtmlBlock => {}
                Tag::List(first) => {
                    let tag = match first {
                        Some(start) if start != 1 => format!("<ol start=\"{start}\">"),
                        Some(_) => "<ol>".to_owned(),
                        None => "<ul>".to_owned(),
                    };
                    push_tag(&mut out, &mut image_stack, &tag);
                }
                Tag::Item => push_tag(&mut out, &mut image_stack, "<li>"),
                Tag::FootnoteDefinition(_) => {}
                Tag::Table(_) => push_tag(&mut out, &mut image_stack, "<table>"),
                Tag::TableHead => {
                    in_table_head = true;
                    push_tag(&mut out, &mut image_stack, "<thead><tr>");
                }
                Tag::TableRow => {
                    if !in_table_head {
                        push_tag(&mut out, &mut image_stack, "<tr>");
                    }
                }
                Tag::TableCell => {
                    let tag = if in_table_head { "<th>" } else { "<td>" };
                    push_tag(&mut out, &mut image_stack, tag);
                }
                Tag::Emphasis => push_tag(&mut out, &mut image_stack, "<em>"),
                Tag::Strong => push_tag(&mut out, &mut image_stack, "<strong>"),
                Tag::Strikethrough => push_tag(&mut out, &mut image_stack, "<s>"),
                Tag::Link { dest_url, .. } => {
                    let allowed = link_allowed(&dest_url);
                    link_stack.push(allowed);
                    if allowed {
                        push_tag(
                            &mut out,
                            &mut image_stack,
                            &format!(
                                "<a href=\"{}\"{} rel=\"noopener noreferrer\">",
                                escape_html_text(&dest_url),
                                // The frame around a shared page may not leave it.
                                if scheme_of(&dest_url).is_some() {
                                    " target=\"_blank\""
                                } else {
                                    ""
                                }
                            ),
                        );
                    }
                }
                Tag::Image { dest_url, .. } => {
                    let allowed = image_allowed(&dest_url, page_csp, resolved);
                    image_stack.push(ImageState {
                        src: allowed.then(|| dest_url.to_string()),
                        alt: String::new(),
                    });
                }
                // Definition lists, super/subscript etc. are not enabled options; their
                // children still render as text if they ever appear.
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Paragraph => push_tag(&mut out, &mut image_stack, "</p>"),
                TagEnd::Heading(level) => {
                    push_tag(&mut out, &mut image_stack, &format!("</h{}>", level as u8))
                }
                TagEnd::Table => push_tag(&mut out, &mut image_stack, "</table>"),
                TagEnd::TableHead => {
                    in_table_head = false;
                    push_tag(&mut out, &mut image_stack, "</tr></thead>");
                }
                TagEnd::TableRow => {
                    if !in_table_head {
                        push_tag(&mut out, &mut image_stack, "</tr>");
                    }
                }
                TagEnd::TableCell => {
                    let tag = if in_table_head { "</th>" } else { "</td>" };
                    push_tag(&mut out, &mut image_stack, tag);
                }
                TagEnd::BlockQuote(_) => push_tag(&mut out, &mut image_stack, "</blockquote>"),
                TagEnd::CodeBlock => push_tag(&mut out, &mut image_stack, "</code></pre>"),
                TagEnd::HtmlBlock => {}
                TagEnd::List(ordered) => push_tag(
                    &mut out,
                    &mut image_stack,
                    if ordered { "</ol>" } else { "</ul>" },
                ),
                TagEnd::Item => push_tag(&mut out, &mut image_stack, "</li>"),
                TagEnd::FootnoteDefinition => {}
                TagEnd::Emphasis => push_tag(&mut out, &mut image_stack, "</em>"),
                TagEnd::Strong => push_tag(&mut out, &mut image_stack, "</strong>"),
                TagEnd::Strikethrough => push_tag(&mut out, &mut image_stack, "</s>"),
                TagEnd::Link => {
                    if link_stack.pop().unwrap_or(false) {
                        push_tag(&mut out, &mut image_stack, "</a>");
                    }
                }
                TagEnd::Image => {
                    if let Some(image) = image_stack.pop() {
                        match image.src {
                            Some(src) => push_tag(
                                &mut out,
                                &mut image_stack,
                                &format!(
                                    "<img src=\"{}\" alt=\"{}\">",
                                    escape_html_text(&src),
                                    escape_html_text(&image.alt)
                                ),
                            ),
                            None => {
                                let alt = escape_html_text(&image.alt);
                                push_tag(&mut out, &mut image_stack, &alt);
                            }
                        }
                    }
                }
                _ => {}
            },
            Event::Text(text) => push_text(&mut out, &mut image_stack, &text),
            Event::Code(code) => {
                if let Some(top) = image_stack.last_mut() {
                    top.alt.push_str(&code);
                } else {
                    out.push_str(&format!("<code>{}</code>", escape_html_text(&code)));
                }
            }
            // Raw HTML from the source is document text to us, never markup.
            Event::Html(raw) | Event::InlineHtml(raw) => {
                push_text(&mut out, &mut image_stack, &raw)
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                push_text(&mut out, &mut image_stack, &text)
            }
            Event::FootnoteReference(name) => {
                push_text(&mut out, &mut image_stack, &format!("[{name}]"))
            }
            Event::SoftBreak => push_text(&mut out, &mut image_stack, "\n"),
            Event::HardBreak => push_tag(&mut out, &mut image_stack, "<br>"),
            Event::Rule => push_tag(&mut out, &mut image_stack, "<hr>"),
            Event::TaskListMarker(checked) => {
                let input = if checked {
                    "<input type=\"checkbox\" disabled checked> "
                } else {
                    "<input type=\"checkbox\" disabled> "
                };
                push_tag(&mut out, &mut image_stack, input);
            }
        }
    }
    out
}

struct ImageState {
    src: Option<String>,
    alt: String,
}

fn push_tag(out: &mut String, images: &mut [ImageState], html: &str) {
    // Inside an image, only the alt words survive; tags that would shape them are dropped.
    if images.is_empty() {
        out.push_str(html);
    }
}

fn push_text(out: &mut String, images: &mut [ImageState], text: &str) {
    if let Some(top) = images.last_mut() {
        top.alt.push_str(text);
    } else {
        out.push_str(&escape_html_text(text));
    }
}

/// A link destination with a safe scheme, a fragment, or a relative path. Anything with an
/// explicit other scheme (`javascript:`, `data:`, …) or a protocol-relative host is refused.
fn link_allowed(url: &str) -> bool {
    let url = url.trim();
    if url.starts_with("//") {
        return false;
    }
    match scheme_of(url) {
        Some(scheme) => matches!(scheme.as_str(), "http" | "https" | "mailto"),
        None => true,
    }
}

/// An image destination the page may actually load: an `https` URL when the CSP permits
/// remote images, or a raster `data:` URL when it permits `data:`.
fn image_allowed(url: &str, page_csp: &str, resolved: &[String]) -> bool {
    let url = url.trim();
    if is_raster_data_url(url) {
        return csp_img_tokens(page_csp)
            .iter()
            .any(|t| t == "data:" || t == "*");
    }
    if resolved.iter().any(|uri| uri == url) && is_data_image_url(url) {
        return csp_img_tokens(page_csp)
            .iter()
            .any(|t| t == "data:" || t == "*");
    }
    if url.to_ascii_lowercase().starts_with("https://") {
        return csp_img_tokens(page_csp)
            .iter()
            .any(|t| t == "https:" || t == "*");
    }
    false
}

fn is_data_image_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("data:image/") && lower.contains(";base64,")
}

fn is_raster_data_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    [
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/gif;base64,",
        "data:image/webp;base64,",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn scheme_of(url: &str) -> Option<String> {
    let colon = url.find(':')?;
    let boundary = url.find(['/', '?', '#']).unwrap_or(usize::MAX);
    if colon > boundary {
        return None;
    }
    let scheme = &url[..colon];
    let valid = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then(|| scheme.to_ascii_lowercase())
}

fn csp_img_tokens(page_csp: &str) -> Vec<String> {
    let mut fallback: Vec<String> = Vec::new();
    for directive in page_csp.split(';') {
        let mut words = directive.split_whitespace();
        match words.next() {
            Some("img-src") => return words.map(ToOwned::to_owned).collect(),
            Some("default-src") => fallback = words.map(ToOwned::to_owned).collect(),
            _ => {}
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::{
        render_markdown_document, render_markdown_document_with_resolved, scan_image_destinations,
    };

    const CSP_ISOLATED: &str = "default-src 'none'; img-src data: blob:; connect-src 'none'";
    const CSP_WITH_HTTPS_IMAGES: &str =
        "default-src 'none'; img-src https: data:; connect-src 'none'";

    #[test]
    fn an_ordinary_document_renders_as_a_document() {
        let src = "# Title\n\nSome **bold** and [a link](https://example.com/x). Mail [us](mailto:a@b.co).\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n- [ ] pending\n\n```rust\nfn main() {}\n```\n";
        let html = render_markdown_document(src, CSP_ISOLATED);
        assert!(html.contains("<h1>Title</h1>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("<a href=\"https://example.com/x\""), "{html}");
        assert!(html.contains("<a href=\"mailto:a@b.co\""), "{html}");
        assert!(
            html.contains("<th>A</th>") && html.contains("<td>1</td>"),
            "{html}"
        );
        assert!(
            html.contains("checked") && html.contains("pending"),
            "{html}"
        );
        assert!(
            html.contains("<code class=\"language-rust\">fn main() {}"),
            "{html}"
        );
    }

    #[test]
    fn raw_html_is_escaped_never_passed_through() {
        let src = "Hello <script>alert(1)</script> and <img src=x onerror=alert(2)>.\n\n<div>block</div>\n";
        let html = render_markdown_document(src, CSP_ISOLATED);
        assert!(!html.contains("<script>alert"), "{html}");
        assert!(!html.contains("<img src=x"), "{html}");
        assert!(!html.contains("<div>block</div>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        // The ordinary document around it still renders.
        assert!(html.contains("Hello"), "{html}");
    }

    #[test]
    fn unsafe_link_schemes_are_unwrapped_but_safe_ones_stay() {
        let src = "[click](javascript:alert(1)) and [ok](https://example.com) and [rel](#part) and [cdn](//evil.example/x)\n";
        let html = render_markdown_document(src, CSP_ISOLATED);
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!html.contains("//evil.example"), "{html}");
        assert!(
            !html.contains(">click</a>") && html.contains("click"),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"https://example.com\" target=\"_blank\" rel=\"noopener noreferrer\">ok</a>"),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"#part\" rel=\"noopener noreferrer\">rel</a>"),
            "{html}"
        );
    }

    #[test]
    fn images_load_only_where_the_page_csp_allows_them() {
        let src = "![chart](https://example.com/chart.png) and ![inline](data:image/png;base64,iVBORw0KGgo=) and ![vector](data:image/svg+xml;base64,PHN2Zz4=) and ![plain](http://example.com/a.png)\n";
        let isolated = render_markdown_document(src, CSP_ISOLATED);
        assert!(!isolated.contains("example.com/chart.png"), "{isolated}");
        assert!(
            isolated.contains("data:image/png;base64,iVBORw0KGgo="),
            "{isolated}"
        );
        assert!(!isolated.contains("image/svg+xml"), "{isolated}");
        assert!(!isolated.contains("http://example.com/a.png"), "{isolated}");
        assert!(isolated.contains("chart"), "{isolated}");

        let remote_ok = render_markdown_document(src, CSP_WITH_HTTPS_IMAGES);
        assert!(
            remote_ok.contains("src=\"https://example.com/chart.png\""),
            "{remote_ok}"
        );
    }

    #[test]
    fn markdown_image_scan_ignores_code_and_literal_text_and_finds_spans() {
        let src = "# Doc\n\n![HR agent](asset:a2) and `![code](asset:a1)`\n\n```md\n![fence](asset:a1)\n```\n\n![ref][shot]\n\n[shot]: asset:a3\n";
        let found = scan_image_destinations(src);
        assert_eq!(found.len(), 2, "{found:?}");
        let first = found.first();
        assert_eq!(first.map(|image| image.dest.as_str()), Some("asset:a2"));
        assert!(
            first.is_some_and(|image| image.span.is_some()),
            "inline image span missing"
        );
        if let Some((start, end)) = first.and_then(|image| image.span) {
            assert_eq!(src.get(start..end), Some("asset:a2"));
        }
        let second = found.get(1);
        assert_eq!(second.map(|image| image.dest.as_str()), Some("asset:a3"));
        assert!(
            second.is_some_and(|image| image.span.is_none()),
            "reference image has no inline span"
        );
    }

    #[test]
    fn resolved_svg_icons_render_only_when_the_server_resolved_them() {
        let svg = "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=";
        let src = format!("![search]({svg})\n");
        let blocked = render_markdown_document(&src, CSP_ISOLATED);
        assert!(!blocked.contains("<img"), "{blocked}");
        let resolved =
            render_markdown_document_with_resolved(&src, CSP_ISOLATED, &[svg.to_owned()]);
        assert!(resolved.contains(&format!("src=\"{svg}\"")), "{resolved}");
    }
}
