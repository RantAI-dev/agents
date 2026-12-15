// Where an artifact's closing tag is, read by the artifact's own language. The server's
// `artifact_tags/close.rs` holds the same rule; both run `tests/fixtures/artifact-tags.json`.
//
// With a known language, a `</rantai-artifact>` inside a string or comment of that language is
// source, not the end: JS/TS/React and Python strings and comments, HTML/SVG/Markdown comments
// and quoted attributes. Otherwise, and whenever that scan finds nothing, the first close not
// followed by a quote or backslash ends it, or else the first close.

type Scan = "js" | "python" | "html" | "heuristic";

const CLOSE_NAME = "</rantai-artifact";
const ATTR = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))/g;
const FENCE_LANG = /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/;

const BY_LANGUAGE: Record<string, Scan> = {
  python: "python",
  py: "python",
  javascript: "js",
  js: "js",
  mjs: "js",
  typescript: "js",
  ts: "js",
  tsx: "js",
  jsx: "js",
  html: "html",
  svg: "html",
  markdown: "html",
  md: "html",
};

const BY_KIND: Record<string, Scan> = {
  react: "js",
  tsx: "js",
  jsx: "js",
  javascript: "js",
  js: "js",
  typescript: "js",
  ts: "js",
  python: "python",
  py: "python",
  html: "html",
  svg: "html",
  markdown: "html",
  md: "html",
  document: "html",
};

function attributes(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const m of raw.matchAll(ATTR)) {
    out[(m[1] ?? "").toLowerCase()] = m[2] ?? m[3] ?? m[4] ?? "";
  }
  return out;
}

function scanFor(attrs: string, content: string, bodyStart: number): Scan {
  const a = attributes(attrs);
  const named = (a.kind ?? a.type ?? "").trim().toLowerCase();
  const declared = (a.language ?? "").trim().toLowerCase();
  const fence = (FENCE_LANG.exec(content.slice(bodyStart))?.[1] ?? "").toLowerCase();
  const language = declared || fence;
  return (
    (Object.hasOwn(BY_KIND, named) ? BY_KIND[named] : undefined) ??
    (Object.hasOwn(BY_LANGUAGE, language) ? BY_LANGUAGE[language] : undefined) ??
    "heuristic"
  );
}

export interface Close {
  start: number;
  end: number;
}

/** The end of a closing tag that starts at `at`, or -1. */
function closeAt(content: string, at: number): number {
  if (content.slice(at, at + CLOSE_NAME.length).toLowerCase() !== CLOSE_NAME) return -1;
  let k = at + CLOSE_NAME.length;
  while (" \t\n\r\f".includes(content[k] ?? "x")) k++;
  return content[k] === ">" ? k + 1 : -1;
}

/** Skips a one-line string from its opening quote; a backslash escapes the next character. */
function skipLineString(content: string, from: number, quote: string): number {
  let i = from + 1;
  while (i < content.length) {
    const c = content[i];
    if (c === "\\") {
      i += 2;
      continue;
    }
    i++;
    if (c === quote || c === "\n") break;
  }
  return i;
}

function closeInJs(content: string, from: number): Close | null {
  let i = from;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i];
    if (c === '"' || c === "'") i = skipLineString(content, i, c);
    else if (c === "`") {
      i++;
      while (i < content.length) {
        const d = content[i];
        if (d === "\\") {
          i += 2;
          continue;
        }
        i++;
        if (d === "`") break;
      }
    } else if (c === "/" && content[i + 1] === "/") {
      i += 2;
      while (i < content.length && content[i] !== "\n") i++;
    } else if (c === "/" && content[i + 1] === "*") {
      const stop = content.indexOf("*/", i + 2);
      i = stop < 0 ? content.length : stop + 2;
    } else i++;
  }
  return null;
}

function closeInPython(content: string, from: number): Close | null {
  let i = from;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i] ?? "";
    if (c === "#") {
      while (i < content.length && content[i] !== "\n") i++;
    } else if (c === "'" || c === '"') {
      if (content[i + 1] === c && content[i + 2] === c) {
        i += 3;
        while (i < content.length) {
          if (content[i] === "\\") {
            i += 2;
            continue;
          }
          if (content.startsWith(c.repeat(3), i)) {
            i += 3;
            break;
          }
          i++;
        }
      } else i = skipLineString(content, i, c);
    } else i++;
  }
  return null;
}

function closeInHtml(content: string, from: number): Close | null {
  let i = from;
  let inTag = false;
  let quote = "";
  while (i < content.length) {
    const c = content[i] ?? "";
    if (quote) {
      if (c === quote) quote = "";
      i++;
      continue;
    }
    if (inTag) {
      if (c === '"' || c === "'") quote = c;
      else if (c === ">") inTag = false;
      i++;
      continue;
    }
    if (content.startsWith("<!--", i)) {
      const stop = content.indexOf("-->", i + 4);
      i = stop < 0 ? content.length : stop + 3;
      continue;
    }
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    if (c === "<" && /[A-Za-z/!?]/.test(content[i + 1] ?? "")) inTag = true;
    i++;
  }
  return null;
}

function closeByHeuristic(content: string, from: number): Close | null {
  const lower = content.toLowerCase();
  let first: Close | null = null;
  let search = from;
  for (;;) {
    const start = lower.indexOf(CLOSE_NAME, search);
    if (start < 0) return first;
    const end = closeAt(content, start);
    if (end < 0) {
      search = start + 1;
      continue;
    }
    first ??= { start, end };
    const next = content[end];
    if (next === undefined || !"\"'`\\".includes(next)) return { start, end };
    search = end;
  }
}

/** The closing tag of the artifact whose opening tag carries `attrs` and whose body starts at `from`. */
export function findClose(content: string, attrs: string, from: number): Close | null {
  const scan = scanFor(attrs, content, from);
  const scanned =
    scan === "js"
      ? closeInJs(content, from)
      : scan === "python"
        ? closeInPython(content, from)
        : scan === "html"
          ? closeInHtml(content, from)
          : null;
  return scanned ?? closeByHeuristic(content, from);
}
