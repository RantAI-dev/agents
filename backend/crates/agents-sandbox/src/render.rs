//! Self-contained offline HTML wrappers, runtime diagnostics bridge, and 16:9 deck renderer.
//!
//! Every rendered preview is designed to run inside `<iframe sandbox="allow-scripts">`
//! WITHOUT `allow-same-origin` under strict CSP (`connect-src 'none'; base-uri 'none';
//! form-action 'none'; object-src 'none'`).

use std::fmt::Write as _;

use crate::deck::{DeckDocument, SlideLayoutKind};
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
if (el && typeof Candidate === "function") {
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
        let _ = write!(
            slides_html,
            "<section class=\"slide {kind_class}{active}\" data-slide=\"{}\" aria-label=\"Slide {} of {total}\">",
            slide.slide_number, slide.slide_number
        );
        let _ = write!(
            slides_html,
            "<div class=\"slide__inner\"><header class=\"slide__meta\">\
             <span>{safe_title}</span><span>{} / {total}</span></header>\
             <h2 class=\"slide__heading\">{heading}</h2>",
            slide.slide_number
        );
        match slide.layout_kind {
            SlideLayoutKind::Title => {
                if let Some(sub) = slide.bullets.first() {
                    let _ = write!(
                        slides_html,
                        "<p class=\"slide__subtitle\">{}</p>",
                        escape_html_text(sub)
                    );
                }
            }
            SlideLayoutKind::Metric => {
                slides_html.push_str("<div class=\"slide__metrics\">");
                for b in &slide.bullets {
                    let (val, label) = b
                        .split_once(':')
                        .or_else(|| b.split_once(" - "))
                        .unwrap_or((b.as_str(), ""));
                    let _ = write!(
                        slides_html,
                        "<div class=\"metric-card\"><div class=\"metric-card__val\">{}</div>\
                         <div class=\"metric-card__label\">{}</div></div>",
                        escape_html_text(val.trim()),
                        escape_html_text(label.trim())
                    );
                }
                slides_html.push_str("</div>");
            }
            SlideLayoutKind::TwoColumn => {
                let mid = slide.bullets.len().div_ceil(2);
                slides_html.push_str("<div class=\"slide__cols\"><ul>");
                for b in slide.bullets.iter().take(mid) {
                    let _ = write!(slides_html, "<li>{}</li>", escape_html_text(b));
                }
                slides_html.push_str("</ul><ul>");
                for b in slide.bullets.iter().skip(mid) {
                    let _ = write!(slides_html, "<li>{}</li>", escape_html_text(b));
                }
                slides_html.push_str("</ul></div>");
            }
            SlideLayoutKind::Bullets | SlideLayoutKind::Diagram => {
                slides_html.push_str("<ul class=\"slide__list\">");
                for b in &slide.bullets {
                    let _ = write!(slides_html, "<li>{}</li>", escape_html_text(b));
                }
                slides_html.push_str("</ul>");
            }
        }
        if include_notes
            && let Some(notes) = slide
                .speaker_notes
                .as_deref()
                .filter(|n| !n.trim().is_empty())
        {
            let _ = write!(
                slides_html,
                "<footer class=\"slide__notes\"><b>Notes:</b> {}</footer>",
                escape_html_text(notes)
            );
        }
        slides_html.push_str("</div></section>");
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
         .slide__list,.slide__cols ul{{margin:0;padding-left:22px;display:flex;flex-direction:column;gap:14px;\
         font-size:20px;line-height:1.5;color:var(--ds-text)}}\
         .slide__list li::marker,.slide__cols li::marker{{color:var(--ds-accent)}}\
         .slide__cols{{display:grid;grid-template-columns:1fr 1fr;gap:40px}}\
         .slide__metrics{{display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:20px}}\
         .metric-card{{padding:26px;border-radius:var(--ds-radius);background:var(--ds-bg);border:1px solid var(--ds-border)}}\
         .metric-card__val{{font-size:40px;font-weight:700;color:var(--ds-accent);font-variant-numeric:tabular-nums;letter-spacing:-.03em}}\
         .metric-card__label{{margin-top:8px;font-size:15px;line-height:1.4;color:var(--ds-muted)}}\
         .slide__notes{{margin-top:auto;padding-top:14px;border-top:1px solid var(--ds-border);font-size:13px;color:var(--ds-muted)}}\
         .nav{{margin-top:16px;display:flex;gap:10px;align-items:center;font-size:13px;color:var(--ds-muted)}}\
         .nav button{{background:var(--ds-surface);color:var(--ds-text);border:1px solid var(--ds-border);border-radius:999px;padding:6px 16px;cursor:pointer;font-size:13px;font-weight:500}}\
         .nav button:hover{{border-color:var(--ds-accent);color:var(--ds-accent)}}\
         @media print{{body{{background:#fff;padding:0}}.nav{{display:none}}.deck{{max-width:none;aspect-ratio:auto;box-shadow:none;border:0}}\
         .slide{{display:flex!important;page-break-after:always;height:100vh}}}}\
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
    use super::{build_react_entry_harness, has_mountable_react_export};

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
}
