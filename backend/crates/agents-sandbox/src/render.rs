//! Self-contained offline HTML wrappers, runtime diagnostics bridge, and 16:9 deck renderer.
//!
//! Every rendered preview is designed to run inside `<iframe sandbox="allow-scripts">`
//! WITHOUT `allow-same-origin` under strict CSP (`connect-src 'none'; base-uri 'none';
//! form-action 'none'; object-src 'none'`).

use std::fmt::Write as _;

use crate::deck::{DeckDocument, SlideLayoutKind};

/// Meta CSP embedded directly in compiled previews so both HTTP `/render` and opaque-origin
/// `<iframe sandbox="allow-scripts" srcDoc=...>` enforce strict zero-egress policy.
pub const PREVIEW_META_CSP: &str = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'\">";

/// Lightweight `postMessage` bridge injected into interactive HTML/React/Mermaid previews.
/// Parent frames MUST treat all incoming messages as untrusted diagnostics only.
pub const RUNTIME_BRIDGE_SCRIPT: &str = r#"<script>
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
})();
</script>"#;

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
    let trimmed = raw_html.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("<html") || lower.contains("<!doctype") {
        if let Some(pos) = lower.find("<head>") {
            let insert_at = pos + "<head>".len();
            let mut out = String::with_capacity(
                trimmed.len() + PREVIEW_META_CSP.len() + RUNTIME_BRIDGE_SCRIPT.len() + 4,
            );
            out.push_str(&trimmed[..insert_at]);
            out.push('\n');
            out.push_str(PREVIEW_META_CSP);
            out.push('\n');
            out.push_str(RUNTIME_BRIDGE_SCRIPT);
            out.push_str(&trimmed[insert_at..]);
            return out;
        }
        if let Some(pos) = lower.find("<body") {
            let mut out = String::with_capacity(
                trimmed.len() + PREVIEW_META_CSP.len() + RUNTIME_BRIDGE_SCRIPT.len() + 4,
            );
            out.push_str(&trimmed[..pos]);
            out.push_str(PREVIEW_META_CSP);
            out.push('\n');
            out.push_str(RUNTIME_BRIDGE_SCRIPT);
            out.push('\n');
            out.push_str(&trimmed[pos..]);
            return out;
        }
        return format!("{PREVIEW_META_CSP}\n{RUNTIME_BRIDGE_SCRIPT}\n{trimmed}");
    }
    let safe_title = escape_html_text(title);
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>*,*::before,*::after{{box-sizing:border-box}}body{{margin:0;padding:24px;\
         font:15px/1.6 system-ui,-apple-system,sans-serif;color:#0f172a;background:#ffffff}}</style>\
         {RUNTIME_BRIDGE_SCRIPT}</head><body>{trimmed}</body></html>"
    )
}

/// Wraps a compiled React/Tailwind IIFE bundle into a single offline HTML document.
#[must_use]
pub fn wrap_react_bundle_html(title: &str, compiled_css: &str, bundle_js: &str) -> String {
    let safe_title = escape_html_text(title);
    let safe_css = compiled_css.replace("</style", "<\\/style");
    let safe_js = escape_inline_script(bundle_js);
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>{safe_css}\nhtml,body,#root{{min-height:100%;margin:0}}\
         body{{font-family:system-ui,-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;\
         background:#ffffff;color:#0f172a;-webkit-font-smoothing:antialiased}}</style>\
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
const Candidate =
  Mod.default ||
  Mod.App ||
  Object.values(Mod).find((v) => typeof v === "function") ||
  (() => React.createElement("div", { style: { padding: 24, color: "#b91c1c" } }, "No React component exported. Export a default function component."));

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
if (el) {
  const Comp = Candidate as React.ComponentType;
  createRoot(el).render(
    React.createElement(PrismErrorBoundary, null, React.createElement(Comp)),
  );
}
"##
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
    let safe_title = escape_html_text(title);
    let safe_js = escape_inline_script(bundle_js);
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>html,body{{margin:0;padding:0;width:100%;height:100%;background:#ffffff;color:#0f172a;\
         font-family:system-ui,-apple-system,sans-serif;overflow:auto}}\
         #stage{{min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;box-sizing:border-box}}\
         #stage svg{{max-width:100%;height:auto}}\
         #err{{display:none;margin:24px;padding:16px 20px;border-radius:12px;border:1px solid #fecaca;\
         background:#fef2f2;color:#991b1b;font:13px/1.5 ui-monospace,monospace;white-space:pre-wrap}}</style>\
         {RUNTIME_BRIDGE_SCRIPT}</head><body><div id=\"stage\"></div><pre id=\"err\"></pre>\
         <script>{safe_js}</script></body></html>"
    )
}

/// Builds the TypeScript source bundled with offline `mermaid@11` in `rantai-sandbox-web:v1`.
#[must_use]
pub fn build_mermaid_entry_source(diagram_source: &str) -> String {
    let encoded = serde_json::to_string(diagram_source).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        r#"import mermaid from "mermaid";
const DIAGRAM = {encoded};
mermaid.initialize({{
  startOnLoad: false,
  securityLevel: "strict",
  theme: "default",
  fontFamily: "system-ui, -apple-system, sans-serif",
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
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         {PREVIEW_META_CSP}\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{safe_title}</title>\
         <style>\
         *,*::before,*::after{{box-sizing:border-box}}\
         body{{margin:0;background:#0b1020;color:#f8fafc;font-family:system-ui,-apple-system,sans-serif;\
         display:flex;flex-direction:column;min-height:100vh;align-items:center;justify-content:center;padding:20px}}\
         .deck{{width:100%;max-width:1120px;aspect-ratio:16/9;position:relative;border-radius:16px;\
         overflow:hidden;box-shadow:0 24px 64px rgba(0,0,0,.45);background:linear-gradient(145deg,#111827,#0f172a)}}\
         .slide{{display:none;width:100%;height:100%;padding:48px 56px}}\
         .slide.is-active{{display:flex;flex-direction:column}}\
         .slide__inner{{display:flex;flex-direction:column;height:100%;gap:24px}}\
         .slide__meta{{display:flex;justify-content:space-between;font-size:13px;letter-spacing:.04em;\
         text-transform:uppercase;color:#94a3b8}}\
         .slide__heading{{margin:0;font-size:38px;line-height:1.18;font-weight:700;color:#f8fafc}}\
         .slide--title .slide__inner{{justify-content:center}}\
         .slide--title .slide__heading{{font-size:52px}}\
         .slide__subtitle{{margin:0;font-size:22px;color:#cbd5e1;max-width:720px}}\
         .slide__list,.slide__cols ul{{margin:0;padding-left:24px;display:flex;flex-direction:column;gap:14px;\
         font-size:22px;line-height:1.45;color:#e2e8f0}}\
         .slide__cols{{display:grid;grid-template-columns:1fr 1fr;gap:36px}}\
         .slide__metrics{{display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:20px}}\
         .metric-card{{padding:24px;border-radius:14px;background:rgba(255,255,255,.06);border:1px solid rgba(255,255,255,.12)}}\
         .metric-card__val{{font-size:36px;font-weight:700;color:#38bdf8}}\
         .metric-card__label{{margin-top:8px;font-size:15px;color:#cbd5e1}}\
         .slide__notes{{margin-top:auto;padding-top:12px;border-top:1px solid rgba(255,255,255,.1);font-size:13px;color:#94a3b8}}\
         .nav{{margin-top:14px;display:flex;gap:10px;align-items:center}}\
         .nav button{{background:#1e293b;color:#f8fafc;border:1px solid #334155;border-radius:8px;padding:6px 14px;cursor:pointer;font-size:13px}}\
         @media print{{body{{background:#fff;padding:0}}.nav{{display:none}}.deck{{max-width:none;aspect-ratio:auto;box-shadow:none}}\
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
