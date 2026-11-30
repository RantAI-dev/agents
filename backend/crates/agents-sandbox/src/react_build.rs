//! Offline React/TSX + Tailwind v4 build script executed inside the zero-egress sandbox.
//!
//! Uses a delimiter- and bracket-aware candidate scanner supporting Tailwind v4 arbitrary values
//! (`bg-[var(--ds-accent)]`, `w-[calc(100%-2rem)]`, `bg-[rgba(0,0,0,0.5)]`, `[&>svg]:size-4`,
//! `bg-(--ds-accent)` shorthand, and opacity suffixes `/90`) plus semantic `@theme inline` tokens
//! bound to the resolved Design System CSS variables (`--ds-*`).

pub(crate) const REACT_BUILD_SCRIPT: &str = r#"import { mkdirSync, readFileSync, writeFileSync } from "fs";
import { compile } from "tailwindcss";

// 1. Copy user & entry into writable /tmp/src so bun resolves /node_modules cleanly.
mkdirSync("/tmp/src", { recursive: true });
const userSrc = readFileSync("/work/in/user.tsx", "utf8");
writeFileSync("/tmp/src/user.tsx", userSrc);
writeFileSync("/tmp/src/entry.tsx", readFileSync("/work/in/entry.tsx", "utf8"));

// 2. Bracket/paren-aware Tailwind v4 candidate scanner (never splits `var(--ds-*)`, `calc(...)`,
// `rgba(0,0,0,0.5)`, `[&>svg]:size-4`, `bg-(--ds-accent)`, or opacity suffixes `/90`).
function extractCandidates(src) {
  const out = new Set();
  const len = src.length;
  let i = 0;
  while (i < len) {
    const ch = src.charCodeAt(i);
    if (
      ch <= 32 || ch === 34 || ch === 39 || ch === 96 ||
      ch === 60 || ch === 62 || ch === 123 || ch === 125 || ch === 59 || ch === 44
    ) {
      i++;
      continue;
    }
    const start = i;
    let bracketDepth = 0;
    let parenDepth = 0;
    while (i < len) {
      const c = src.charCodeAt(i);
      if (c === 91) { bracketDepth++; i++; continue; } // [
      if (c === 93) {
        if (bracketDepth > 0) { bracketDepth--; i++; continue; }
        break;
      }
      if (c === 40) {
        // Allow `(...)` inside `[...]` OR Tailwind v4 shorthand `bg-(--var)` / `supports-(...)`.
        const prev = i > start ? src.charCodeAt(i - 1) : 0;
        if (bracketDepth > 0 || prev === 45 || prev === 58) {
          parenDepth++;
          i++;
          continue;
        }
        break;
      }
      if (c === 41) {
        if (parenDepth > 0) { parenDepth--; i++; continue; }
        break;
      }
      if (bracketDepth === 0 && parenDepth === 0) {
        if (
          c <= 32 || ch === 0 || c === 34 || c === 39 || c === 96 ||
          c === 60 || c === 62 || c === 123 || c === 125 || c === 59 || c === 44
        ) {
          break;
        }
      } else if (c === 10 || c === 13 || c === 34 || c === 39 || c === 96) {
        break;
      }
      i++;
    }
    if (bracketDepth === 0 && parenDepth === 0 && i > start && i - start <= 200) {
      const tok = src.slice(start, i);
      if (tok.length > 0 && !tok.startsWith("//")) out.add(tok);
    }
    if (i === start) i++;
  }
  return Array.from(out);
}

// 3. Compile Tailwind v4 utilities offline with semantic `@theme inline` tokens bound to `--ds-*`.
const TAILWIND_THEME_CSS = `
@import "tailwindcss";
@theme inline {
  --color-canvas: var(--ds-bg);
  --color-surface: var(--ds-surface);
  --color-ink: var(--ds-text);
  --color-muted: var(--ds-muted);
  --color-accent: var(--ds-accent);
  --color-accent-soft: var(--ds-accent-soft);
  --color-hairline: var(--ds-border);
  --font-sans: var(--ds-font-sans);
  --font-display: var(--ds-font-display);
  --font-mono: var(--ds-font-mono);
  --radius-card: var(--ds-radius);
}
`;

try {
  const baseCss = readFileSync("/opt/runtime/node_modules/tailwindcss/index.css", "utf8");
  const compiler = await compile(TAILWIND_THEME_CSS, {
    loadStylesheet: async (id) => ({
      path: id,
      base: "/opt/runtime/node_modules/tailwindcss",
      content: id === "tailwindcss" ? baseCss : readFileSync(`/opt/runtime/node_modules/tailwindcss/${id}`, "utf8"),
    }),
  });
  const css = compiler.build(extractCandidates(userSrc));
  writeFileSync("/work/out/styles.css", css);
} catch (err) {
  console.error("Tailwind CSS compilation failed:", err instanceof Error ? err.message : String(err));
  process.exit(1);
}

// 4. Bundle TSX + React 19 + Lucide + Recharts into one offline IIFE bundle.
const built = await Bun.build({
  entrypoints: ["/tmp/src/entry.tsx"],
  outdir: "/work/out",
  naming: "bundle.js",
  target: "browser",
  format: "iife",
  minify: true,
});
if (!built.success) {
  for (const log of built.logs) {
    console.error(log.message || String(log));
  }
  process.exit(1);
}
"#;
