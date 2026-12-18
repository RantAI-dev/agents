//! Self-contained offline HTML wrappers, runtime diagnostics bridge, and 16:9 deck renderer.
//!
//! Every rendered preview is designed to run inside `<iframe sandbox="allow-scripts">`
//! WITHOUT `allow-same-origin` under strict CSP (`connect-src 'none'; base-uri 'none';
//! form-action 'none'; object-src 'none'`).

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::deck::{DeckDocument, DeckVisual, SlideLayoutKind, VisualFit, VisualPosition};
use crate::design_tokens::ResolvedDesignPalette;

/// Meta CSP embedded directly in compiled previews so both HTTP `/render` and opaque-origin
/// `<iframe sandbox="allow-scripts" srcDoc=...>` enforce strict zero-egress policy.
pub const PREVIEW_META_CSP: &str = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'\">";

/// Lightweight `postMessage` bridge injected into interactive HTML/React/Mermaid previews.
/// Parent frames MUST treat all incoming messages as untrusted diagnostics only.
pub const RUNTIME_BRIDGE_SCRIPT: &str = r##"<script>
(function(){
  if (window.__rantaiBridgeInstalled) return;
  window.__rantaiBridgeInstalled = true;
  function send(type, payload) {
    try { window.parent.postMessage(Object.assign({ source: "rantai-prism", type: type }, payload), "*"); } catch (_) {}
  }
  function fmt(args) {
    return Array.prototype.slice.call(args).map(function(a) {
      if (typeof a === "string") return a;
      try { return JSON.stringify(a); } catch (_) { return String(a); }
    }).join(" ").slice(0, 2000);
  }
  ["log", "warn", "error"].forEach(function(level) {
    var orig = console[level];
    console[level] = function() {
      send("console", { level: level, message: fmt(arguments) });
      if (orig) try { orig.apply(console, arguments); } catch (_) {}
    };
  });
  window.addEventListener("error", function(ev) {
    send("error", {
      message: String(ev.message || "Uncaught error").slice(0, 1000),
      line: typeof ev.lineno === "number" ? ev.lineno : null
    });
  });
  window.addEventListener("unhandledrejection", function(ev) {
    var reason = ev && ev.reason ? (ev.reason.message || String(ev.reason)) : "Unhandled promise rejection";
    send("error", { message: String(reason).slice(0, 1000), line: null });
  });
  window.addEventListener("load", function() { send("ready", {}); });
  var commentMode = false;
  var hl = null;
  function ensureHl() {
    if (hl) return hl;
    hl = document.createElement("div");
    hl.setAttribute("data-rantai-hl", "1");
    hl.style.cssText = "position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #c2613a;background:rgba(194,97,58,0.10);border-radius:6px;display:none;transition:all 60ms ease;";
    (document.body || document.documentElement).appendChild(hl);
    return hl;
  }
  function esc(s) { return window.CSS && CSS.escape ? CSS.escape(s) : s.replace(/[^\w-]/g, "\\$&"); }
  function matches(sel) { try { return document.querySelectorAll(sel).length; } catch (_) { return 0; } }
  // The shortest path upwards that names this element and no other.
  function cssSelector(el) {
    var path = "";
    for (var cur = el; cur && cur.nodeType === 1; cur = cur.parentElement) {
      var seg = cur.tagName.toLowerCase();
      if (cur.id) seg += "#" + esc(cur.id);
      else {
        var cls = (cur.getAttribute("class") || "").trim().split(/\s+/).filter(Boolean).slice(0, 2);
        seg += cls.map(function(c) { return "." + esc(c); }).join("");
      }
      var tail = path ? " > " + path : "";
      if (matches(seg + tail) !== 1) {
        var n = 1;
        for (var s = cur.previousElementSibling; s; s = s.previousElementSibling) if (s.tagName === cur.tagName) n++;
        seg += ":nth-of-type(" + n + ")";
      }
      path = seg + tail;
      if (matches(path) === 1) return path;
    }
    return path;
  }
  function textOf(el) { return (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim().slice(0, 180); }
  function openTag(el) { return (/^<[^\s>]+(?:"[^"]*"|[^">])*>/.exec(el.cloneNode(false).outerHTML) || [""])[0].slice(0, 300); }
  // Which one this is of the elements that look the same in the source.
  function placeOf(el) {
    var tag = openTag(el), text = textOf(el);
    var same = Array.prototype.filter.call(document.getElementsByTagName(el.tagName), function(o) {
      return openTag(o) === tag && textOf(o) === text;
    });
    return { openTag: tag, nth: same.indexOf(el) + 1, of: same.length };
  }
  window.addEventListener("message", function(ev) {
    var d = ev && ev.data;
    if (!d || d.source !== "rantai-prism-host") return;
    if (d.type === "comment-mode") {
      commentMode = !!d.enabled;
      document.documentElement.style.cursor = commentMode ? "crosshair" : "";
      if (!commentMode && hl) hl.style.display = "none";
    }
  });
  document.addEventListener("mousemove", function(ev) {
    if (!commentMode) return;
    var el = ev.target;
    if (!el || el.nodeType !== 1 || el.getAttribute("data-rantai-hl")) return;
    var r = el.getBoundingClientRect();
    var box = ensureHl();
    box.style.display = "block";
    box.style.left = r.left + "px";
    box.style.top = r.top + "px";
    box.style.width = r.width + "px";
    box.style.height = r.height + "px";
  }, true);
  document.addEventListener("click", function(ev) {
    if (!commentMode) return;
    var el = ev.target;
    if (!el || el.nodeType !== 1) return;
    ev.preventDefault();
    ev.stopPropagation();
    var sel = "";
    try { sel = String(window.getSelection ? window.getSelection() : "").trim(); } catch (_) {}
    var txt = sel ? sel.replace(/\s+/g, " ").slice(0, 180) : textOf(el);
    var place = placeOf(el);
    var w = Math.max(1, window.innerWidth || 1);
    var h = Math.max(1, window.innerHeight || 1);
    send("pick", {
      xPct: Math.max(0, Math.min(100, Math.round((ev.clientX / w) * 10000) / 100)),
      yPct: Math.max(0, Math.min(100, Math.round((ev.clientY / h) * 10000) / 100)),
      selector: cssSelector(el),
      tagName: String(el.tagName || "").toLowerCase().slice(0, 32),
      quotedText: txt,
      openTag: place.openTag,
      nth: place.nth,
      of: place.of
    });
  }, true);
})();
</script>"##;

/// Escapes HTML entities for safe title/text interpolation.
#[must_use]
pub fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes `</script>` sequences so bundled JS can be safely inlined inside `<script>...</script>`.
#[must_use]
pub fn escape_inline_script(js: &str) -> String {
    js.replace("</script", "<\\/script")
        .replace("</SCRIPT", "<\\/SCRIPT")
}

/// Injects the runtime error/console bridge into an HTML document or wraps a fragment cleanly.
#[must_use]
pub fn wrap_html_preview(raw_html: &str, title: &str) -> String {
    wrap_html_preview_with_palette(raw_html, title, &ResolvedDesignPalette::default())
}

/// Injects runtime diagnostics bridge + resolved Design System variables into an HTML preview.
#[must_use]
pub fn wrap_html_preview_with_palette(
    raw_html: &str,
    title: &str,
    palette: &ResolvedDesignPalette,
) -> String {
    let trimmed = raw_html.trim();
    let lower = trimmed.to_ascii_lowercase();
    let ds_style = format!("<style>{}</style>", palette.to_editorial_css());
    if lower.contains("<html") || lower.contains("<!doctype") {
        if let Some(pos) = lower.find("<head>") {
            let insert_at = pos + "<head>".len();
            let mut out = String::with_capacity(
                trimmed.len()
                    + PREVIEW_META_CSP.len()
                    + ds_style.len()
                    + RUNTIME_BRIDGE_SCRIPT.len()
                    + 8,
            );
            out.push_str(&trimmed[..insert_at]);
            out.push('\n');
            out.push_str(PREVIEW_META_CSP);
            out.push('\n');
            out.push_str(&ds_style);
            out.push('\n');
            out.push_str(RUNTIME_BRIDGE_SCRIPT);
            out.push_str(&trimmed[insert_at..]);
            return out;
        }
        if let Some(pos) = lower.find("<body") {
            let mut out = String::with_capacity(
                trimmed.len()
                    + PREVIEW_META_CSP.len()
                    + ds_style.len()
                    + RUNTIME_BRIDGE_SCRIPT.len()
                    + 8,
            );
            out.push_str(&trimmed[..pos]);
            out.push_str(PREVIEW_META_CSP);
            out.push('\n');
            out.push_str(&ds_style);
            out.push('\n');
            out.push_str(RUNTIME_BRIDGE_SCRIPT);
            out.push('\n');
            out.push_str(&trimmed[pos..]);
            return out;
        }
        return format!("{PREVIEW_META_CSP}\n{ds_style}\n{RUNTIME_BRIDGE_SCRIPT}\n{trimmed}");
    }
    let safe_title = escape_html_text(title);
    let editorial = palette.to_editorial_css();
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>*,*::before,*::after{{box-sizing:border-box}}{editorial}\
         body{{padding:28px;font-size:15px;line-height:1.65}}</style>\
         {RUNTIME_BRIDGE_SCRIPT}</head><body>{trimmed}</body></html>"
    )
}

/// Wraps a compiled React/Tailwind IIFE bundle into a single offline HTML document.
#[must_use]
pub fn wrap_react_bundle_html(title: &str, compiled_css: &str, bundle_js: &str) -> String {
    wrap_react_bundle_html_with_palette(
        title,
        compiled_css,
        bundle_js,
        &ResolvedDesignPalette::default(),
    )
}

/// Wraps a compiled React/Tailwind bundle with resolved editorial + Design System CSS tokens.
#[must_use]
pub fn wrap_react_bundle_html_with_palette(
    title: &str,
    compiled_css: &str,
    bundle_js: &str,
    palette: &ResolvedDesignPalette,
) -> String {
    let safe_title = escape_html_text(title);
    let safe_css = compiled_css.replace("</style", "<\\/style");
    let safe_js = escape_inline_script(bundle_js);
    let editorial = palette.to_editorial_css();
    // Place Tailwind's `@layer theme, base, components, utilities;` first so our `@layer base`
    // editorial defaults sit cleanly after Preflight while still yielding to `@layer utilities`.
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>{safe_css}\n{editorial}</style>\
         {RUNTIME_BRIDGE_SCRIPT}</head><body><div id=\"root\"></div>\
         <script>{safe_js}</script></body></html>"
    )
}

/// Builds a TSX entry harness that mounts the user's default or `App` export inside a React
/// `ErrorBoundary` and forwards render crashes to the parent frame for 1-click "Fix with AI".
#[must_use]
pub fn build_react_entry_harness() -> &'static str {
    r##"import * as React from "react";
import { createRoot } from "react-dom/client";
import * as UserModule from "./user.tsx";

const Mod = UserModule as Record<string, unknown>;
// Only a default or `App` export is mountable: mounting any other exported function would render
// an unrelated helper the author never meant as the app.
const Candidate = Mod.default || Mod.App;
function isMountableExport(value: unknown): boolean {
  return (
    typeof value === "function" ||
    (typeof value === "object" && value !== null && "$$typeof" in value)
  );
}

class PrismErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { error: string | null }
> {
  constructor(props: { children: React.ReactNode }) {
    super(props);
    this.state = { error: null };
  }
  static getDerivedStateFromError(err: unknown) {
    const msg = err instanceof Error ? err.message : String(err);
    return { error: msg };
  }
  componentDidCatch(err: unknown) {
    const msg = err instanceof Error ? (err.stack || err.message) : String(err);
    try {
      window.parent.postMessage({ source: "rantai-prism", type: "error", message: msg.slice(0, 1200) }, "*");
    } catch (_) {}
  }
  render() {
    if (this.state.error) {
      return React.createElement(
        "div",
        {
          style: {
            margin: 24,
            padding: 20,
            borderRadius: 12,
            border: "1px solid #fecaca",
            background: "#fef2f2",
            color: "#991b1b",
            fontFamily: "ui-monospace, SFMono-Regular, monospace",
            fontSize: 13,
            whiteSpace: "pre-wrap",
          },
        },
        "Runtime Error:\n" + this.state.error,
      );
    }
    return this.props.children;
  }
}

const el = document.getElementById("root");
if (el && isMountableExport(Candidate)) {
  const Comp = Candidate as React.ComponentType;
  createRoot(el).render(
    React.createElement(PrismErrorBoundary, null, React.createElement(Comp)),
  );
} else {
  try {
    window.parent.postMessage(
      {
        source: "rantai-prism",
        type: "error",
        code: "no_mountable_export",
        message: "No mountable React export: export a default component or a component named App.",
      },
      "*",
    );
  } catch (_) {}
}
"##
}

/// Whether the source exports something the harness can mount: a default export, or `App`. Reads
/// words, not syntax: a source it lets through wrongly still reports the missing export when it runs,
/// while one refused wrongly would hide a working app.
#[must_use]
pub fn has_mountable_react_export(source: &str) -> bool {
    let words: Vec<&str> = source
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .filter(|word| !word.is_empty())
        .collect();
    let exported_here = words.windows(2).any(|pair| pair == ["export", "default"])
        || words.windows(3).any(|three| {
            matches!(
                three,
                [
                    "export",
                    "function" | "const" | "let" | "var" | "class",
                    "App"
                ]
            )
        });
    exported_here
        || source.match_indices("export").any(|(at, word)| {
            source
                .get(at.saturating_add(word.len())..)
                .map(str::trim_start)
                .and_then(|rest| rest.strip_prefix('{'))
                .and_then(|rest| rest.split_once('}'))
                .is_some_and(|(names, _)| {
                    names.split(',').any(|name| {
                        matches!(name.split_whitespace().last(), Some("default" | "App"))
                    })
                })
        })
}

/// Normalizes user TSX so `React` is available even if omitted in JSX, and ensures a component
/// is exported cleanly.
#[must_use]
pub fn normalize_react_source(source: &str) -> String {
    let trimmed = source.trim();
    let has_react_import = trimmed.contains("from 'react'") || trimmed.contains("from \"react\"");
    let mut out = String::with_capacity(trimmed.len() + 64);
    if !has_react_import {
        out.push_str("import React from \"react\";\n");
    }
    out.push_str(trimmed);
    out.push('\n');
    out
}

/// Wraps a compiled offline Mermaid v11 renderer bundle into a crisp, zero-network HTML page.
#[must_use]
pub fn wrap_mermaid_bundle_html(title: &str, bundle_js: &str) -> String {
    wrap_mermaid_bundle_html_with_palette(title, bundle_js, &ResolvedDesignPalette::default())
}

/// Wraps a compiled offline Mermaid v11 bundle using the resolved Design System palette.
#[must_use]
pub fn wrap_mermaid_bundle_html_with_palette(
    title: &str,
    bundle_js: &str,
    palette: &ResolvedDesignPalette,
) -> String {
    let safe_title = escape_html_text(title);
    let safe_js = escape_inline_script(bundle_js);
    let editorial = palette.to_editorial_css();
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>{editorial}\
         html,body{{width:100%;height:100%;overflow:auto}}\
         #stage{{min-height:100vh;display:flex;align-items:center;justify-content:center;padding:32px;box-sizing:border-box}}\
         #stage svg{{max-width:100%;height:auto;border-radius:var(--ds-radius)}}\
         #err{{display:none;margin:24px;padding:16px 20px;border-radius:12px;border:1px solid #fecaca;\
         background:#fef2f2;color:#991b1b;font:13px/1.5 ui-monospace,monospace;white-space:pre-wrap}}</style>\
         {RUNTIME_BRIDGE_SCRIPT}</head><body><div id=\"stage\"></div><pre id=\"err\"></pre>\
         <script>{safe_js}</script></body></html>"
    )
}

/// Builds the TypeScript source bundled with offline `mermaid@11` in `rantai-sandbox-web:v1`.
#[must_use]
pub fn build_mermaid_entry_source(diagram_source: &str) -> String {
    build_mermaid_entry_source_with_palette(diagram_source, &ResolvedDesignPalette::default())
}

/// Builds Mermaid v11 entry source with curated warm-editorial / Design System `themeVariables`.
#[must_use]
pub fn build_mermaid_entry_source_with_palette(
    diagram_source: &str,
    palette: &ResolvedDesignPalette,
) -> String {
    let encoded = serde_json::to_string(diagram_source).unwrap_or_else(|_| "\"\"".to_owned());
    let theme_vars =
        serde_json::to_string(&palette.to_mermaid_theme_vars()).unwrap_or_else(|_| "{}".to_owned());
    let font =
        serde_json::to_string(&palette.font_sans).unwrap_or_else(|_| "\"sans-serif\"".to_owned());
    format!(
        r#"import mermaid from "mermaid";
const DIAGRAM = {encoded};
mermaid.initialize({{
  startOnLoad: false,
  securityLevel: "strict",
  theme: "base",
  themeVariables: {theme_vars},
  fontFamily: {font},
  flowchart: {{ curve: "basis", padding: 16 }},
}});
async function run() {{
  const stage = document.getElementById("stage");
  const errEl = document.getElementById("err");
  if (!stage || !errEl) return;
  try {{
    const res = await mermaid.render("prism-mermaid-svg", DIAGRAM);
    stage.innerHTML = res.svg;
    try {{
      window.parent.postMessage({{ source: "rantai-prism", type: "svg", svg: res.svg }}, "*");
    }} catch (_) {{}}
  }} catch (err) {{
    const msg = err instanceof Error ? err.message : String(err);
    errEl.style.display = "block";
    errEl.textContent = "Mermaid syntax error:\n" + msg;
    try {{
      window.parent.postMessage({{ source: "rantai-prism", type: "error", message: msg.slice(0, 1000) }}, "*");
    }} catch (_) {{}}
  }}
}}
void run();
"#
    )
}

fn deck_visual_html(
    visual: &DeckVisual,
    media: &HashMap<String, String>,
    position: &str,
    fit: &str,
) -> String {
    let body = match media.get(visual.asset_ref.trim()) {
        Some(uri) if uri.starts_with("data:image/") => format!(
            "<img class=\"slide__visual-img slide__visual-img--{fit}\" src=\"{}\" alt=\"{}\">",
            escape_html_text(uri),
            escape_html_text(&visual.alt)
        ),
        _ => {
            let label = if visual.alt.trim().is_empty() {
                "Image unavailable"
            } else {
                visual.alt.as_str()
            };
            format!(
                "<div class=\"slide__visual-fallback\" role=\"img\" aria-label=\"{}\">\
                 <span>Image unavailable</span></div>",
                escape_html_text(label)
            )
        }
    };
    format!("<figure class=\"slide__visual slide__visual--{position}\">{body}</figure>")
}

/// Renders a validated `DeckDocument` into a standalone 16:9 interactive HTML presentation
/// (with all 5 layout kinds, keyboard navigation, slide counter, and print-to-PDF `@media print`).
#[must_use]
pub fn render_deck_html(deck: &DeckDocument, include_notes: bool) -> String {
    render_deck_html_with_palette(deck, include_notes, &ResolvedDesignPalette::default())
}

/// Renders a validated `DeckDocument` styled with the resolved editorial / Design System palette.
#[must_use]
pub fn render_deck_html_with_palette(
    deck: &DeckDocument,
    include_notes: bool,
    palette: &ResolvedDesignPalette,
) -> String {
    render_deck_html_with_palette_and_media(deck, include_notes, palette, &HashMap::new())
}

/// Renders a deck with server-resolved media keyed by its source reference. Media never enters
/// the deck JSON; this map carries only the exact data URIs the pin resolver produced.
#[must_use]
pub fn render_deck_html_with_palette_and_media(
    deck: &DeckDocument,
    include_notes: bool,
    palette: &ResolvedDesignPalette,
    media: &HashMap<String, String>,
) -> String {
    let safe_title = escape_html_text(&deck.title);
    let total = deck.slides.len();
    let mut slides_html = String::new();
    for (idx, slide) in deck.slides.iter().enumerate() {
        let active = if idx == 0 { " is-active" } else { "" };
        let heading = escape_html_text(&slide.heading);
        let kind_class = match slide.layout_kind {
            SlideLayoutKind::Title => "slide--title",
            SlideLayoutKind::Bullets => "slide--bullets",
            SlideLayoutKind::TwoColumn => "slide--two-col",
            SlideLayoutKind::Metric => "slide--metric",
            SlideLayoutKind::Diagram => "slide--diagram",
        };
        let visual_classes = slide.visual.as_ref().map_or_else(String::new, |visual| {
            let position = match visual.position {
                VisualPosition::Left => "left",
                VisualPosition::Right => "right",
                VisualPosition::Background => "background",
            };
            let fit = match visual.fit {
                VisualFit::Contain => "contain",
                VisualFit::Cover => "cover",
            };
            format!(" slide--visual slide--visual-{position} slide--fit-{fit}")
        });
        let _ = write!(
            slides_html,
            "<section class=\"slide {kind_class}{active}{visual_classes}\" data-slide=\"{}\" aria-label=\"Slide {} of {total}\">",
            slide.slide_number, slide.slide_number
        );
        let mut content = String::new();
        if slide.layout_kind == SlideLayoutKind::Title {
            // The title slide carries the deck title as its eyebrow and any bullets past
            // the subtitle as a metadata line, matching the web player exactly.
            let _ = write!(
                content,
                "<span class=\"slide__eyebrow\">{safe_title}</span>\
                 <h2 class=\"slide__heading\">{heading}</h2>"
            );
            if let Some(sub) = slide.bullets.first() {
                let _ = write!(
                    content,
                    "<p class=\"slide__subtitle\">{}</p>",
                    escape_html_text(sub)
                );
            }
            if let Some(rest) = slide.bullets.get(1..)
                && !rest.is_empty()
            {
                let meta = rest
                    .iter()
                    .map(|b| escape_html_text(b))
                    .collect::<Vec<_>>()
                    .join(" · ");
                let _ = write!(content, "<p class=\"slide__meta-line\">{meta}</p>");
            }
        } else {
            let _ = write!(
                content,
                "<header class=\"slide__meta\">\
                 <span></span><span>{} / {total}</span></header>\
                 <h2 class=\"slide__heading\">{heading}</h2>",
                slide.slide_number
            );
            match slide.layout_kind {
                SlideLayoutKind::Metric => {
                    let (metrics, notes) = crate::deck::split_metrics(&slide.bullets);
                    content.push_str("<div class=\"slide__metrics\">");
                    for (value, label) in &metrics {
                        let _ = write!(
                            content,
                            "<div class=\"metric-card\"><div class=\"metric-card__val\">{}</div>\
                             <div class=\"metric-card__label\">{}</div></div>",
                            escape_html_text(value),
                            escape_html_text(label)
                        );
                    }
                    content.push_str("</div>");
                    for note in notes {
                        let _ = write!(
                            content,
                            "<p class=\"slide__metric-note\">{}</p>",
                            escape_html_text(note)
                        );
                    }
                }
                SlideLayoutKind::TwoColumn => {
                    let (left, right) = crate::deck::split_columns(&slide.bullets);
                    content.push_str("<div class=\"slide__cols\"><ul>");
                    for b in left {
                        let _ = write!(content, "<li>{}</li>", escape_html_text(b));
                    }
                    content.push_str("</ul><ul>");
                    for b in right {
                        let _ = write!(content, "<li>{}</li>", escape_html_text(b));
                    }
                    content.push_str("</ul></div>");
                }
                SlideLayoutKind::Diagram => {
                    content.push_str("<ol class=\"slide__flow\">");
                    for (step, b) in slide.bullets.iter().enumerate() {
                        let _ = write!(
                            content,
                            "<li class=\"slide__flow-node\">\
                             <span class=\"slide__flow-step\">{}</span><span>{}</span></li>",
                            step + 1,
                            escape_html_text(b)
                        );
                    }
                    content.push_str("</ol>");
                }
                SlideLayoutKind::Title | SlideLayoutKind::Bullets => {
                    content.push_str("<ul class=\"slide__list\">");
                    for b in &slide.bullets {
                        let _ = write!(content, "<li>{}</li>", escape_html_text(b));
                    }
                    content.push_str("</ul>");
                }
            }
        }
        if include_notes
            && let Some(notes) = slide
                .speaker_notes
                .as_deref()
                .filter(|n| !n.trim().is_empty())
        {
            let _ = write!(
                content,
                "<footer class=\"slide__notes\"><b>Notes:</b> {}</footer>",
                escape_html_text(notes)
            );
        }
        match slide.visual.as_ref() {
            Some(visual) => {
                let position = match visual.position {
                    VisualPosition::Left => "left",
                    VisualPosition::Right => "right",
                    VisualPosition::Background => "background",
                };
                let fit = match visual.fit {
                    VisualFit::Contain => "contain",
                    VisualFit::Cover => "cover",
                };
                let figure = deck_visual_html(visual, media, position, fit);
                if visual.position == VisualPosition::Background {
                    slides_html.push_str(&figure);
                    slides_html.push_str("<div class=\"slide__inner\">");
                    slides_html.push_str(&content);
                    slides_html.push_str("</div>");
                } else {
                    let _ = write!(
                        slides_html,
                        "<div class=\"slide__inner slide__inner--split slide__inner--visual-{position}\">\
                         <div class=\"slide__content\">{content}</div>{figure}</div>"
                    );
                }
            }
            None => {
                slides_html.push_str("<div class=\"slide__inner\">");
                slides_html.push_str(&content);
                slides_html.push_str("</div>");
            }
        }
        slides_html.push_str("</section>");
    }
    let editorial = palette.to_editorial_css();
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>\
         *,*::before,*::after{{box-sizing:border-box}}{editorial}\
         body{{margin:0;background:var(--ds-bg);color:var(--ds-text);font-family:var(--ds-font-sans);\
         display:flex;flex-direction:column;min-height:100vh;align-items:center;justify-content:center;padding:24px}}\
         .deck{{width:100%;max-width:1120px;aspect-ratio:16/9;position:relative;border-radius:18px;\
         overflow:hidden;border:1px solid var(--ds-border);box-shadow:0 20px 50px rgba(24,24,27,.08);background:var(--ds-surface)}}\
         .deck::before{{content:'';position:absolute;top:0;left:0;right:0;height:4px;background:var(--ds-accent)}}\
         .slide{{display:none;width:100%;height:100%;padding:52px 64px}}\
         .slide.is-active{{display:flex;flex-direction:column}}\
         .slide__inner{{display:flex;flex-direction:column;height:100%;gap:26px}}\
         .slide__meta{{display:flex;justify-content:space-between;font-size:12px;font-weight:600;letter-spacing:.08em;\
         text-transform:uppercase;color:var(--ds-muted)}}\
         .slide__heading{{margin:0;font-family:var(--ds-font-display);font-size:40px;line-height:1.15;font-weight:600;color:var(--ds-text);letter-spacing:-.025em}}\
         .slide--title .slide__inner{{justify-content:center}}\
         .slide--title .slide__heading{{font-size:56px;max-width:860px}}\
         .slide__subtitle{{margin:0;font-size:21px;line-height:1.5;color:var(--ds-muted);max-width:700px}}\
         .slide__eyebrow{{font-size:13px;font-weight:600;letter-spacing:.1em;text-transform:uppercase;color:var(--ds-accent)}}\
         .slide__meta-line{{margin:0;font-size:15px;font-weight:600;letter-spacing:.04em;color:var(--ds-muted)}}\
         .slide__flow{{margin:0;padding:0;list-style:none;display:flex;flex-direction:column;gap:16px}}\
         .slide__flow-node{{display:flex;align-items:center;gap:18px;font-size:21px;line-height:1.4;color:var(--ds-text)}}\
         .slide__flow-step{{flex:none;width:38px;height:38px;border-radius:999px;display:flex;align-items:center;\
         justify-content:center;background:var(--ds-accent-soft);color:var(--ds-accent);font-size:17px;font-weight:700}}\
         .slide__list,.slide__cols ul{{margin:0;padding-left:22px;display:flex;flex-direction:column;gap:14px;\
         font-size:20px;line-height:1.5;color:var(--ds-text)}}\
         .slide__list li::marker,.slide__cols li::marker{{color:var(--ds-accent)}}\
         .slide__cols{{display:grid;grid-template-columns:1fr 1fr;gap:40px}}\
         .slide__metrics{{display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:20px}}\
         .metric-card{{padding:26px;border-radius:var(--ds-radius);background:var(--ds-bg);border:1px solid var(--ds-border)}}\
         .metric-card__val{{font-size:40px;font-weight:700;color:var(--ds-accent);font-variant-numeric:tabular-nums;letter-spacing:-.03em}}\
         .metric-card__label{{margin-top:8px;font-size:15px;line-height:1.4;color:var(--ds-muted)}}\
         .slide__metric-note{{margin:14px 0 0;font-size:16px;line-height:1.45;color:var(--ds-muted)}}\
         .slide__notes{{margin-top:auto;padding-top:14px;border-top:1px solid var(--ds-border);font-size:13px;color:var(--ds-muted)}}\
         .slide--visual .slide__visual{{margin:0;min-width:0;min-height:0;overflow:hidden;border-radius:var(--ds-radius);\
         border:1px solid var(--ds-border);background:var(--ds-bg);display:flex;align-items:center;justify-content:center}}\
         .slide__visual-img{{display:block;width:100%;height:100%}}\
         .slide__visual-img--contain{{object-fit:contain}}\
         .slide__visual-img--cover{{object-fit:cover}}\
         .slide__visual-fallback{{display:flex;align-items:center;justify-content:center;width:100%;height:100%;\
         padding:18px;text-align:center;font-size:14px;color:var(--ds-muted);background:var(--ds-bg)}}\
         .slide__inner--split{{display:grid;grid-template-columns:minmax(0,1.25fr) minmax(0,0.9fr);gap:32px;align-items:stretch}}\
         .slide__inner--split.slide__inner--visual-left{{grid-template-columns:minmax(0,0.9fr) minmax(0,1.25fr)}}\
         .slide__inner--visual-left .slide__visual{{grid-column:1;grid-row:1}}\
         .slide__inner--visual-left .slide__content{{grid-column:2;grid-row:1}}\
         .slide__inner--visual-right .slide__content{{grid-column:1;grid-row:1}}\
         .slide__inner--visual-right .slide__visual{{grid-column:2;grid-row:1}}\
         .slide__content{{display:flex;flex-direction:column;gap:26px;min-width:0;min-height:0;overflow:hidden}}\
         .slide__content .slide__heading{{overflow-wrap:anywhere}}\
         .slide--visual .slide__visual--background{{position:absolute;inset:0;border-radius:0;border:0;z-index:0}}\
         .slide__visual--background::after{{content:'';position:absolute;inset:0;\
         background:linear-gradient(90deg,rgba(12,14,17,.88) 0%,rgba(12,14,17,.72) 55%,rgba(12,14,17,.42) 100%)}}\
         .slide--visual-background{{background:#16181b;color:#fff}}\
         .slide--visual-background .slide__inner{{position:relative;z-index:1}}\
         .slide--visual-background .slide__heading,.slide--visual-background .slide__subtitle,\
         .slide--visual-background .slide__list,.slide--visual-background .slide__cols ul,\
         .slide--visual-background .slide__flow-node{{color:#fff}}\
         .slide--visual-background .slide__meta,.slide--visual-background .slide__eyebrow,\
         .slide--visual-background .slide__meta-line,.slide--visual-background .slide__metric-note,\
         .slide--visual-background .slide__notes{{color:rgba(255,255,255,.84);border-color:rgba(255,255,255,.2)}}\
         .slide--visual-background .metric-card{{background:rgba(255,255,255,.12);border-color:rgba(255,255,255,.24)}}\
         .slide--visual-background .metric-card__label{{color:rgba(255,255,255,.84)}}\
         .nav{{margin-top:16px;display:flex;gap:10px;align-items:center;font-size:13px;color:var(--ds-muted)}}\
         .nav button{{background:var(--ds-surface);color:var(--ds-text);border:1px solid var(--ds-border);border-radius:999px;padding:6px 16px;cursor:pointer;font-size:13px;font-weight:500}}\
         .nav button:hover{{border-color:var(--ds-accent);color:var(--ds-accent)}}\
         @media print{{body{{background:#fff;padding:0}}.nav{{display:none}}.deck{{max-width:none;aspect-ratio:auto;box-shadow:none;border:0}}\
         .slide{{display:flex!important;page-break-after:always;height:100vh}}
         .slide--visual-background{{-webkit-print-color-adjust:exact;print-color-adjust:exact}}}}\
         </style>{RUNTIME_BRIDGE_SCRIPT}</head><body>\
         <main class=\"deck\">{slides_html}</main>\
         <div class=\"nav\"><button id=\"prev\" type=\"button\">Prev</button>\
         <span id=\"counter\">1 / {total}</span>\
         <button id=\"next\" type=\"button\">Next</button></div>\
         <script>(function(){{var slides=document.querySelectorAll('.slide');var i=0;\
         function show(n){{if(!slides.length)return;i=(n+slides.length)%slides.length;\
         slides.forEach(function(s,idx){{s.classList.toggle('is-active',idx===i)}});\
         var c=document.getElementById('counter');if(c)c.textContent=(i+1)+' / '+slides.length;}}\
         document.getElementById('prev').onclick=function(){{show(i-1)}};\
         document.getElementById('next').onclick=function(){{show(i+1)}};\
         window.addEventListener('keydown',function(e){{if(e.key==='ArrowRight'||e.key===' ')show(i+1);if(e.key==='ArrowLeft')show(i-1);}});}})();</script>\
         </body></html>"
    )
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use crate::deck::DeckDocument;

    use super::{
        build_react_entry_harness, has_mountable_react_export, render_deck_html_with_palette,
    };
    use crate::design_tokens::ResolvedDesignPalette;

    fn section_for(html: &str, slide: u32) -> &str {
        let needle = format!("data-slide=\"{slide}\"");
        let start = html.find(&needle).unwrap_or(usize::MAX);
        assert!(start != usize::MAX, "slide {slide} missing from:\n{html}");
        let rest = &html[start..];
        let end = rest.find("<section").unwrap_or(rest.len());
        &rest[..end]
    }

    fn assert_in_order(section: &str, parts: &[&str], what: &str) {
        let mut at = 0_usize;
        for part in parts {
            let found = section[at..].find(part);
            assert!(
                found.is_some(),
                "{what}: {part:?} missing after offset {at} in:\n{section}"
            );
            at += found.unwrap_or(0) + part.len();
        }
    }

    #[test]
    fn deck_html_matches_the_shared_fixture_the_web_player_renders() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/fixtures/deck-render.json");
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!raw.is_empty(), "fixture missing at {path:?}");
        let doc: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let cases = doc
            .get("cases")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!cases.is_empty(), "fixture has no cases");
        for case in &cases {
            let name = case.get("name").and_then(Value::as_str).unwrap_or("?");
            let parsed: Result<DeckDocument, _> =
                serde_json::from_value(case.get("deck").cloned().unwrap_or(Value::Null));
            assert!(
                parsed.is_ok(),
                "{name}: fixture deck does not parse: {:?}",
                parsed.err()
            );
            let Ok(deck) = parsed else { continue };
            let html =
                render_deck_html_with_palette(&deck, false, &ResolvedDesignPalette::default());
            let expected = case
                .get("slides")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (i, slide) in expected.iter().enumerate() {
                let number = u32::try_from(i).unwrap_or(0) + 1;
                let section = section_for(&html, number);
                let layout = slide.get("layout").and_then(Value::as_str).unwrap_or("");
                let heading = slide.get("heading").and_then(Value::as_str).unwrap_or("");
                assert!(
                    section.contains(&format!(">{heading}<")),
                    "{name} slide {number}: heading {heading:?} missing in:\n{section}"
                );
                match layout {
                    "title" => {
                        let eyebrow = slide.get("eyebrow").and_then(Value::as_str).unwrap_or("");
                        let subtitle = slide.get("subtitle").and_then(Value::as_str).unwrap_or("");
                        let meta = slide.get("meta").and_then(Value::as_str).unwrap_or("");
                        assert!(
                            section.contains(&format!("slide__eyebrow\">{eyebrow}<")),
                            "{name} slide {number}: eyebrow missing:\n{section}"
                        );
                        if !subtitle.is_empty() {
                            assert!(
                                section.contains(&format!("slide__subtitle\">{subtitle}<")),
                                "{name} slide {number}: subtitle missing:\n{section}"
                            );
                        }
                        if meta.is_empty() {
                            assert!(
                                !section.contains("slide__meta-line"),
                                "{name} slide {number}: unexpected meta line:\n{section}"
                            );
                        } else {
                            assert!(
                                section.contains(&format!("slide__meta-line\">{meta}<")),
                                "{name} slide {number}: meta {meta:?} missing:\n{section}"
                            );
                        }
                    }
                    "bullets" => {
                        let bullets: Vec<&str> = slide
                            .get("bullets")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).collect())
                            .unwrap_or_default();
                        let parts: Vec<String> =
                            bullets.iter().map(|b| format!("<li>{b}</li>")).collect();
                        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                        assert_in_order(section, &refs, &format!("{name} slide {number} bullets"));
                    }
                    "two_column" => {
                        assert!(
                            !section.contains("<li>---</li>") && !section.contains("<li>||</li>"),
                            "{name} slide {number}: column marker rendered as a bullet:\n{section}"
                        );
                        let cols_at = section.find("slide__cols").unwrap_or(usize::MAX);
                        assert!(
                            cols_at != usize::MAX,
                            "{name} slide {number}: no columns:\n{section}"
                        );
                        let cols = &section[cols_at..];
                        let second_ul = cols
                            .match_indices("<ul")
                            .nth(1)
                            .map(|(at, _)| at)
                            .unwrap_or(usize::MAX);
                        assert!(
                            second_ul != usize::MAX,
                            "{name} slide {number}: expected two column lists:\n{section}"
                        );
                        let (left_html, right_html) = cols.split_at(second_ul);
                        for side in ["left", "right"] {
                            let items: Vec<&str> = slide
                                .get(side)
                                .and_then(Value::as_array)
                                .map(|a| a.iter().filter_map(Value::as_str).collect())
                                .unwrap_or_default();
                            let parts: Vec<String> =
                                items.iter().map(|b| format!("<li>{b}</li>")).collect();
                            let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                            assert_in_order(
                                if side == "left" {
                                    left_html
                                } else {
                                    right_html
                                },
                                &refs,
                                &format!("{name} slide {number} {side} column"),
                            );
                        }
                    }
                    "metric" => {
                        let metrics = slide
                            .get("metrics")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        for m in &metrics {
                            let value = m.get("value").and_then(Value::as_str).unwrap_or("");
                            let label = m.get("label").and_then(Value::as_str).unwrap_or("");
                            let card = format!(
                                "metric-card__val\">{value}</div><div class=\"metric-card__label\">{label}<"
                            );
                            assert!(
                                section.contains(&card),
                                "{name} slide {number}: {card}:\n{section}"
                            );
                        }
                        let notes = slide.get("notes").and_then(Value::as_array);
                        let notes = notes.cloned().unwrap_or_default();
                        for note in notes.iter().filter_map(Value::as_str) {
                            let line = format!("slide__metric-note\">{note}<");
                            assert!(
                                section.contains(&line),
                                "{name} slide {number}: {line}:\n{section}"
                            );
                        }
                        assert_eq!(section.matches("metric-card__val").count(), metrics.len());
                        assert_eq!(section.matches("slide__metric-note").count(), notes.len());
                    }
                    "diagram" => {
                        assert!(
                            section.contains("<ol"),
                            "{name} slide {number}: diagram is not an ordered flow:\n{section}"
                        );
                        let steps: Vec<&str> = slide
                            .get("steps")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).collect())
                            .unwrap_or_default();
                        for (i, step) in steps.iter().enumerate() {
                            let n = i + 1;
                            assert!(
                                section.contains(&format!("slide__flow-step\">{n}<")),
                                "{name} slide {number}: step number {n} missing:\n{section}"
                            );
                            assert!(
                                section.contains(&format!("<span>{step}</span>")),
                                "{name} slide {number}: step text {step:?} missing:\n{section}"
                            );
                        }
                    }
                    other => assert!(
                        matches!(
                            other,
                            "title" | "bullets" | "two_column" | "metric" | "diagram"
                        ),
                        "{name} slide {number}: unknown layout {other:?} in fixture"
                    ),
                }
            }
        }
    }

    #[test]
    fn deck_without_a_visual_keeps_the_exact_original_slide_markup() {
        let parsed: Result<DeckDocument, _> = serde_json::from_str(
            r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null}]}"#,
        );
        assert!(parsed.is_ok(), "deck: {:?}", parsed.err());
        let Ok(deck) = parsed else { return };
        let html = render_deck_html_with_palette(&deck, false, &ResolvedDesignPalette::default());
        assert!(
            html.contains(
                "<section class=\"slide slide--bullets is-active\" data-slide=\"1\" aria-label=\"Slide 1 of 1\"><div class=\"slide__inner\"><header class=\"slide__meta\"><span></span><span>1 / 1</span></header><h2 class=\"slide__heading\">H</h2><ul class=\"slide__list\"><li>a</li></ul></div></section>"
            ),
            "{html}"
        );
        assert!(!html.contains("<figure"), "{html}");
        assert!(!html.contains("slide--visual-left"), "{html}");
    }

    #[test]
    fn deck_visuals_render_bytes_for_left_right_and_background() {
        let raw = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[
            {"slideNumber":1,"layoutKind":"bullets","heading":"Left","bullets":["a"],"speakerNotes":null,"visual":{"ref":"asset:a1","alt":"One","fit":"contain","position":"left"}},
            {"slideNumber":2,"layoutKind":"bullets","heading":"Right","bullets":["b"],"speakerNotes":null,"visual":{"ref":"asset:a1","alt":"One","fit":"cover","position":"right"}},
            {"slideNumber":3,"layoutKind":"bullets","heading":"Bg","bullets":["c"],"speakerNotes":null,"visual":{"ref":"icon:lucide/search","alt":"","fit":"cover","position":"background"}}
        ]}"#;
        let parsed: Result<DeckDocument, _> = serde_json::from_str(raw);
        assert!(parsed.is_ok(), "deck: {:?}", parsed.err());
        let Ok(deck) = parsed else { return };
        let mut media = std::collections::HashMap::new();
        media.insert(
            "asset:a1".to_owned(),
            "data:image/png;base64,AAA".to_owned(),
        );
        media.insert(
            "icon:lucide/search".to_owned(),
            "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=".to_owned(),
        );
        let html = crate::render::render_deck_html_with_palette_and_media(
            &deck,
            false,
            &ResolvedDesignPalette::default(),
            &media,
        );
        assert!(html.contains("slide--visual-left"), "{html}");
        assert!(html.contains("slide__visual--left"), "{html}");
        assert!(html.contains("slide__inner--visual-left"), "{html}");
        assert!(html.contains("slide--visual-right"), "{html}");
        assert!(html.contains("slide__visual--right"), "{html}");
        assert!(html.contains("slide__visual-img--cover"), "{html}");
        assert!(html.contains("slide--visual-background"), "{html}");
        assert!(html.contains("slide__visual--background"), "{html}");
        assert!(html.contains("src=\"data:image/png;base64,AAA\""), "{html}");
        assert!(
            html.contains("src=\"data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=\""),
            "{html}"
        );
        assert!(!html.contains("src=\"asset:a1\""), "{html}");
        assert!(html.contains("alt=\"One\""), "{html}");
    }

    #[test]
    fn deck_html_uses_the_version_palette() {
        let parsed: Result<DeckDocument, _> = serde_json::from_str(
            r#"{"title":"T","themeId":"x","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null}]}"#,
        );
        assert!(parsed.is_ok(), "deck: {:?}", parsed.err());
        let Ok(deck) = parsed else { return };
        let palette = ResolvedDesignPalette::from_snapshot(Some(&serde_json::json!({
            "color": { "primary": "#123abc" }
        })));
        let html = render_deck_html_with_palette(&deck, false, &palette);
        assert!(
            html.contains("--ds-accent:#123abc"),
            "snapshot palette missing:\n{html}"
        );
    }

    #[test]
    fn only_default_or_app_exports_are_mountable() {
        assert!(has_mountable_react_export(
            "export default function App() {}"
        ));
        assert!(has_mountable_react_export("export function App() {}"));
        assert!(has_mountable_react_export("export const App = () => null;"));
        assert!(has_mountable_react_export(
            "function Dashboard() {}\nexport { Dashboard as default };"
        ));
        assert!(has_mountable_react_export(
            "export {\n  App,\n  helper,\n};"
        ));
        assert!(has_mountable_react_export("x;export default()=>null"));
        assert!(!has_mountable_react_export(
            "export function AppHeader() {}"
        ));
        assert!(!has_mountable_react_export("export { App as Main };"));
        assert!(!has_mountable_react_export("export function helper() {}"));
        assert!(!has_mountable_react_export("function App() {}"));
        assert!(!has_mountable_react_export(""));
    }

    #[test]
    fn an_app_without_a_mountable_export_reports_a_structured_error_and_mounts_nothing() {
        let harness = build_react_entry_harness();
        // The structured event carries a stable code the host can branch on.
        assert!(
            harness.contains("code: \"no_mountable_export\""),
            "structured error code missing"
        );
        assert!(harness.contains("type: \"error\""), "error event missing");
        // No fallback component is mounted in place of the app.
        assert!(
            !harness.contains("No React component exported"),
            "helper fallback must not be mounted"
        );
        assert!(
            !harness.contains("Object.values(Mod).find"),
            "an unrelated exported function must not be mounted"
        );
    }

    #[test]
    fn the_harness_still_mounts_a_named_or_default_export() {
        let harness = build_react_entry_harness();
        assert!(harness.contains("Mod.default"), "default export mounts");
        assert!(harness.contains("Mod.App"), "named App export mounts");
    }

    #[test]
    fn the_harness_accepts_function_class_and_react_object_exports() {
        let harness = build_react_entry_harness();
        let start = harness
            .find("function isMountableExport")
            .unwrap_or(usize::MAX);
        let tail = harness.get(start..).unwrap_or_default();
        let end = tail
            .find("\n}")
            .map_or(usize::MAX, |at| at.saturating_add(2));
        let check_fn = tail.get(..end).unwrap_or_default();
        assert!(!check_fn.is_empty(), "harness check function missing");
        assert!(
            harness.contains("if (el && isMountableExport(Candidate))"),
            "harness gates mounting on the element-type check"
        );
        let script = format!(
            r#"{check_fn}
const cases = [
  ["function component", function App() {{ return null; }}, true],
  ["class component", class App {{ render() {{ return null; }} }}, true],
  ["memo object", {{ $$typeof: Symbol.for("react.memo"), type: () => null }}, true],
  ["forwardRef object", {{ $$typeof: Symbol.for("react.forward_ref"), render: () => null }}, true],
  ["non-component object", {{ hello: "world" }}, false],
  ["null", null, false],
  ["string", "App", false]
];
for (const [name, value, expected] of cases) {{
  if (isMountableExport(value) !== expected) {{
    console.error("wrong result for " + name);
    process.exit(1);
  }}
}}
"#
        );
        let output = std::process::Command::new("bun")
            .arg("-e")
            .arg(&script)
            .output();
        assert!(
            output.is_ok(),
            "bun is required for this test: {:?}",
            output.err()
        );
        let Ok(output) = output else {
            return;
        };
        assert!(
            output.status.success(),
            "mountable export check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
