//! Result mapping and diagnostics for real first-render Prism checks in headless Chromium.

use serde::{Deserialize, Serialize};

/// What the browser saw when it opened a compiled preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewCheckReport {
    pub has_visible_text: bool,
    pub has_nontrivial_box: bool,
    pub has_svg: bool,
    #[serde(default)]
    pub console_errors: Vec<String>,
    #[serde(default)]
    pub uncaught_exceptions: Vec<String>,
    #[serde(default)]
    pub bridge_errors: Vec<String>,
    #[serde(default)]
    pub error_text: String,
}

const MAX_DIAGNOSTIC_CHARS: usize = 240;

fn clean(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_DIAGNOSTIC_CHARS)
        .collect()
}

/// Maps one browser report to `Ok(())` when the preview rendered cleanly, or the diagnostics that
/// explain why it did not. A Mermaid preview additionally requires the renderer's SVG.
pub fn evaluate_preview_check(
    report: &PreviewCheckReport,
    require_svg: bool,
) -> Result<(), Vec<String>> {
    let mut diagnostics: Vec<String> = Vec::new();
    for error in &report.uncaught_exceptions {
        let text = clean(error);
        if !text.is_empty() {
            diagnostics.push(format!("uncaught error: {text}"));
        }
    }
    for error in &report.bridge_errors {
        let text = clean(error);
        if !text.is_empty() {
            diagnostics.push(format!("page error: {text}"));
        }
    }
    for error in &report.console_errors {
        let text = clean(error);
        if !text.is_empty() {
            diagnostics.push(format!("console error: {text}"));
        }
    }
    if !report.has_visible_text && !report.has_nontrivial_box {
        diagnostics.push("the page rendered no visible content".to_owned());
    }
    if require_svg && !report.has_svg {
        let detail = clean(&report.error_text);
        if detail.is_empty() {
            diagnostics.push("the renderer produced no SVG".to_owned());
        } else {
            diagnostics.push(format!("the renderer produced no SVG: {detail}"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    diagnostics.retain(|line| seen.insert(line.clone()));
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(diagnostics)
    }
}

pub(crate) const PREVIEW_CHECK_SCRIPT: &str = r##"import { spawn } from "child_process";
import { readdirSync, writeFileSync } from "fs";

function findChrome() {
  for (const dir of readdirSync("/ms-playwright")) {
    if (dir.startsWith("chromium-")) {
      return `/ms-playwright/${dir}/chrome-linux/chrome`;
    }
  }
  throw new Error("chromium binary not found under /ms-playwright");
}

const chrome = spawn(findChrome(), [
  "--headless=new",
  "--no-sandbox",
  "--disable-gpu",
  "--disable-dev-shm-usage",
  "--window-size=1280,900",
  "--remote-debugging-port=9222",
  "about:blank",
], { stdio: "ignore" });

async function waitForTarget() {
  for (let i = 0; i < 40; i++) {
    try {
      const res = await fetch("http://127.0.0.1:9222/json/list");
      const list = await res.json();
      const page = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
      if (page) return page.webSocketDebuggerUrl;
    } catch {}
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error("timed out waiting for chromium CDP target");
}

const INIT_SCRIPT = `(function(){
  var state = { errors: [], consoleErrors: [], bridgeErrors: [] };
  Object.defineProperty(window, "__rantaiPreviewCheck", { value: state, configurable: true });
  function fmt(args) {
    return Array.prototype.slice.call(args).map(function(a) {
      if (typeof a === "string") return a;
      if (a && typeof a.message === "string") return a.message;
      try { return JSON.stringify(a); } catch (_) { return String(a); }
    }).join(" ");
  }
  var origError = console.error;
  console.error = function() {
    try { state.consoleErrors.push(fmt(arguments).slice(0, 240)); } catch (_) {}
    if (origError) { try { origError.apply(console, arguments); } catch (_) {} }
  };
  window.addEventListener("error", function(ev) {
    try { state.errors.push(String(ev.message || "Uncaught error").slice(0, 240)); } catch (_) {}
  });
  window.addEventListener("unhandledrejection", function(ev) {
    try {
      var r = ev && ev.reason ? (ev.reason.message || String(ev.reason)) : "Unhandled promise rejection";
      state.errors.push(String(r).slice(0, 240));
    } catch (_) {}
  });
  window.addEventListener("message", function(ev) {
    var d = ev && ev.data;
    if (d && d.source === "rantai-prism" && d.type === "error") {
      try { state.bridgeErrors.push(String(d.message || "page error").slice(0, 240)); } catch (_) {}
    }
  });
})();`;

try {
  const wsUrl = await waitForTarget();
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", reject, { once: true });
  });
  let id = 0;
  const pending = new Map();
  let loadResolve = null;
  const loaded = new Promise((resolve) => { loadResolve = resolve; });
  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(String(ev.data));
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(new Error(msg.error.message));
      else resolve(msg.result);
    } else if (msg.method === "Page.loadEventFired") {
      if (loadResolve) loadResolve();
    }
  });
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    const reqId = ++id;
    pending.set(reqId, { resolve, reject });
    ws.send(JSON.stringify({ id: reqId, method, params }));
  });
  await send("Page.enable");
  await send("Runtime.enable");
  await send("Page.addScriptToEvaluateOnNewDocument", { source: INIT_SCRIPT });
  await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
  await send("Page.navigate", { url: "file:///work/in/preview.html" });
  await Promise.race([loaded, new Promise((r) => setTimeout(r, 2500))]);
  await new Promise((r) => setTimeout(r, 350));
  const evalRes = await send("Runtime.evaluate", {
    awaitPromise: true,
    returnByValue: true,
    expression: `(async () => {
      try { await document.fonts.ready; } catch (_) {}
      await new Promise((r) => setTimeout(r, 150));
      const body = document.body;
      const text = body ? String(body.innerText || "").trim() : "";
      let box = false;
      if (body) {
        const els = body.querySelectorAll("*");
        for (let i = 0; i < els.length && !box; i++) {
          const el = els[i];
          const tag = el.tagName;
          if (tag === "SCRIPT" || tag === "STYLE" || tag === "META" || tag === "LINK") continue;
          const cs = window.getComputedStyle(el);
          if (cs.display === "none" || cs.visibility === "hidden" || Number(cs.opacity) === 0) continue;
          const r = el.getBoundingClientRect();
          if (r.width >= 4 && r.height >= 4) box = true;
        }
      }
      const errEl = document.querySelector("#err");
      const errorText = errEl ? String(errEl.innerText || errEl.textContent || "").trim().slice(0, 500) : "";
      const state = window.__rantaiPreviewCheck || { errors: [], consoleErrors: [], bridgeErrors: [] };
      return {
        hasVisibleText: text.length > 0,
        hasNontrivialBox: box,
        hasSvg: Boolean(document.querySelector("svg")),
        errorText,
        check: state
      };
    })()`,
  });
  ws.close();
  const v = evalRes?.result?.value || {};
  const state = v.check || {};
  writeFileSync("/work/out/report.json", JSON.stringify({
    hasVisibleText: Boolean(v.hasVisibleText),
    hasNontrivialBox: Boolean(v.hasNontrivialBox),
    hasSvg: Boolean(v.hasSvg),
    consoleErrors: Array.isArray(state.consoleErrors) ? state.consoleErrors : [],
    uncaughtExceptions: Array.isArray(state.errors) ? state.errors : [],
    bridgeErrors: Array.isArray(state.bridgeErrors) ? state.bridgeErrors : [],
    errorText: typeof v.errorText === "string" ? v.errorText : "",
  }));
} finally {
  chrome.kill("SIGKILL");
}
"##;

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_report() -> PreviewCheckReport {
        PreviewCheckReport {
            has_visible_text: true,
            has_nontrivial_box: true,
            has_svg: true,
            ..PreviewCheckReport::default()
        }
    }

    #[test]
    fn a_rendered_clean_page_passes() {
        assert_eq!(evaluate_preview_check(&clean_report(), false), Ok(()));
        let mut box_only = PreviewCheckReport {
            has_visible_text: false,
            has_nontrivial_box: true,
            has_svg: false,
            ..PreviewCheckReport::default()
        };
        assert_eq!(evaluate_preview_check(&box_only, false), Ok(()));
        box_only.has_visible_text = true;
        assert_eq!(evaluate_preview_check(&box_only, false), Ok(()));
    }

    #[test]
    fn a_blank_page_is_invalid() {
        let blank = PreviewCheckReport::default();
        let errors = evaluate_preview_check(&blank, false)
            .err()
            .unwrap_or_default();
        assert_eq!(
            errors,
            vec!["the page rendered no visible content".to_owned()]
        );
    }

    #[test]
    fn uncaught_and_console_errors_become_diagnostics() {
        let report = PreviewCheckReport {
            uncaught_exceptions: vec!["TypeError: boom".to_owned()],
            console_errors: vec!["console failed".to_owned()],
            bridge_errors: vec!["ErrorBoundary caught it".to_owned()],
            ..clean_report()
        };
        let errors = evaluate_preview_check(&report, false)
            .err()
            .unwrap_or_default();
        assert_eq!(
            errors,
            vec![
                "uncaught error: TypeError: boom".to_owned(),
                "page error: ErrorBoundary caught it".to_owned(),
                "console error: console failed".to_owned(),
            ]
        );
    }

    #[test]
    fn mermaid_requires_an_svg_and_names_the_renderer_error() {
        let no_svg = PreviewCheckReport {
            has_svg: false,
            error_text: "Mermaid syntax error: Parse error on line 1".to_owned(),
            ..clean_report()
        };
        let errors = evaluate_preview_check(&no_svg, true)
            .err()
            .unwrap_or_default();
        assert_eq!(
            errors,
            vec![
                "the renderer produced no SVG: Mermaid syntax error: Parse error on line 1"
                    .to_owned()
            ]
        );
        assert_eq!(evaluate_preview_check(&clean_report(), true), Ok(()));
    }

    #[test]
    fn long_error_text_is_bounded() {
        let report = PreviewCheckReport {
            uncaught_exceptions: vec!["x".repeat(500)],
            ..clean_report()
        };
        let errors = evaluate_preview_check(&report, false)
            .err()
            .unwrap_or_default();
        assert_eq!(
            errors.first().map(String::len),
            Some("uncaught error: ".len() + MAX_DIAGNOSTIC_CHARS)
        );
    }
}
