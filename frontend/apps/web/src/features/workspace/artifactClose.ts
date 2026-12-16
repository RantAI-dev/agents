// Where an artifact's closing tag is, read by the artifact's own language. The server's
// `artifact_tags/close.rs` holds the same rule; both run `tests/fixtures/artifact-tags.json`.
//
// With a known language, a `</rantai-artifact>` inside a string or comment of that language is
// source, not the end: JS/TS/React and Python strings and comments, HTML/SVG/Markdown comments
// and quoted attributes. Otherwise, and whenever that scan finds nothing, the first close not
// followed by a quote or backslash ends it, or else the first close.

type Scan = "js" | "jsx" | "python" | "json" | "html" | "code" | "heuristic";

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
  tsx: "jsx",
  jsx: "jsx",
  json: "json",
  html: "html",
  svg: "html",
  markdown: "html",
  md: "html",
};

const BY_KIND: Record<string, Scan> = {
  react: "jsx",
  tsx: "jsx",
  jsx: "jsx",
  javascript: "js",
  js: "js",
  typescript: "js",
  ts: "js",
  python: "python",
  py: "python",
  deck: "json",
  slides: "json",
  presentation: "json",
  json: "json",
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
    (named === "code" ? "code" : "heuristic")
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
function skipLineString(
  content: string,
  from: number,
  quote: string,
): { next: number; closed: boolean } {
  let i = from + 1;
  while (i < content.length) {
    const c = content[i];
    if (c === "\\") {
      i += 2;
      continue;
    }
    i++;
    if (c === quote) return { next: i, closed: true };
    if (c === "\n") return { next: i, closed: false };
  }
  return { next: i, closed: false };
}

type Span = readonly [start: number, end: number];

function inProtected(pos: number, spans: readonly Span[]): boolean {
  return spans.some(([start, end]) => pos >= start && pos < end);
}

/** Advances past a JS single/double-quoted string or comment at `from`, or returns null. */
function skipJsNonTemplateToken(
  content: string,
  from: number,
): { next: number; closed: boolean } | null {
  const c = content[from];
  if (c === '"' || c === "'") {
    const res = skipLineString(content, from, c);
    return { next: Math.min(res.next, content.length), closed: res.closed };
  }
  if (c === "/" && content[from + 1] === "/") {
    let i = from + 2;
    while (i < content.length && content[i] !== "\n") i++;
    return { next: i, closed: false };
  }
  if (c === "/" && content[from + 1] === "*") {
    const stop = content.indexOf("*/", from + 2);
    return stop < 0 ? { next: content.length, closed: false } : { next: stop + 2, closed: true };
  }
  return null;
}

/** Scans a JS template literal starting at backtick `from`, tracking nested `${ ... }`. */
function skipJsTemplate(
  content: string,
  from: number,
  protectedSpans: Span[],
): { next: number; closed: boolean } {
  let i = from + 1;
  let inTemplate = true;
  const braceDepths: number[] = [];
  const templateStarts: number[] = [from];
  while (i < content.length) {
    const c = content[i];
    if (inTemplate) {
      if (c === "\\") {
        i += 2;
        continue;
      }
      if (c === "`") {
        i++;
        const start = templateStarts.pop() ?? from;
        if (braceDepths.length === 0) return { next: i, closed: true };
        protectedSpans.push([start, i]);
        inTemplate = false;
        continue;
      }
      if (c === "$" && content[i + 1] === "{") {
        braceDepths.push(1);
        inTemplate = false;
        i += 2;
        continue;
      }
      i++;
    } else if (c === "{") {
      const top = braceDepths.length - 1;
      if (top >= 0) braceDepths[top] = (braceDepths[top] ?? 0) + 1;
      i++;
    } else if (c === "}") {
      i++;
      const top = braceDepths.length - 1;
      if (top >= 0) {
        const nextDepth = (braceDepths[top] ?? 1) - 1;
        if (nextDepth === 0) {
          braceDepths.pop();
          inTemplate = true;
        } else {
          braceDepths[top] = nextDepth;
        }
      }
    } else if (c === "`") {
      templateStarts.push(i);
      inTemplate = true;
      i++;
    } else {
      const token = skipJsNonTemplateToken(content, i);
      if (token) {
        if (token.closed) protectedSpans.push([i, token.next]);
        i = token.next;
      } else {
        i++;
      }
    }
  }
  return { next: content.length, closed: false };
}

/** Advances past a JS string, template literal, or comment at `from`, or returns null. */
function skipJsToken(
  content: string,
  from: number,
  protectedSpans: Span[],
): { next: number; closed: boolean } | null {
  if (content[from] === "`") return skipJsTemplate(content, from, protectedSpans);
  return skipJsNonTemplateToken(content, from);
}

const ASCII_WS = /[ \t\n\r\f]/;
const IDENT_OR_CLOSE = /[A-Za-z0-9_$)\]]/;
const IDENT_CHAR = /[A-Za-z0-9_$]/;
const JSX_PREFIX_KEYWORDS = new Set([
  "return",
  "yield",
  "await",
  "throw",
  "case",
  "else",
  "default",
  "typeof",
  "void",
  "delete",
  "in",
  "of",
]);
const TAG_START = /[A-Za-z_$]/;
const TAG_NAME_CHAR = /[A-Za-z0-9_$.:-]/;
const TAG_AFTER_WS = /[A-Za-z_>${/]/;

function precedesJsxKeyword(content: string, at: number): boolean {
  let start = at;
  while (start > 0 && IDENT_CHAR.test(content[start - 1] ?? "")) start--;
  if (start === at || (start > 0 && content[start - 1] === ".")) return false;
  return JSX_PREFIX_KEYWORDS.has(content.slice(start, at));
}

function isJsxOpenStart(content: string, at: number, inText: boolean): boolean {
  const next = content[at + 1];
  if (next === undefined) return false;
  if (
    !inText &&
    at > 0 &&
    IDENT_OR_CLOSE.test(content[at - 1] ?? "") &&
    !precedesJsxKeyword(content, at)
  ) {
    return false;
  }
  if (next === ">") return true;
  if (!TAG_START.test(next)) return false;
  let k = at + 2;
  while (k < content.length && TAG_NAME_CHAR.test(content[k] ?? "")) k++;
  const after = content[k];
  if (after === ">" || after === "/") return true;
  if (after !== undefined && ASCII_WS.test(after)) {
    let m = k;
    while (m < content.length && ASCII_WS.test(content[m] ?? "")) m++;
    if (content.startsWith("extends", m) && ASCII_WS.test(content[m + 7] ?? "")) return false;
    return TAG_AFTER_WS.test(content[m] ?? "");
  }
  return false;
}

type JsxFrame = { kind: "tag" } | { kind: "text" } | { kind: "expr"; depth: number };

function closeInJs(
  content: string,
  from: number,
  jsx: boolean,
  protectedSpans: Span[],
): Close | null {
  let i = from;
  const stack: JsxFrame[] = [];
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i] ?? "";
    const top = stack[stack.length - 1];
    if (!top || top.kind === "expr") {
      const token = skipJsToken(content, i, protectedSpans);
      if (token) {
        if (token.closed) protectedSpans.push([i, token.next]);
        i = token.next;
      } else if (c === "{") {
        if (top?.kind === "expr") top.depth++;
        i++;
      } else if (c === "}") {
        if (top?.kind === "expr") {
          top.depth--;
          if (top.depth === 0) stack.pop();
        }
        i++;
      } else if (jsx && c === "<" && isJsxOpenStart(content, i, false)) {
        if (content[i + 1] === ">") {
          stack.push({ kind: "text" });
          i += 2;
        } else {
          stack.push({ kind: "tag" });
          i++;
        }
      } else {
        i++;
      }
    } else if (top.kind === "tag") {
      if (c === '"' || c === "'") {
        const start = i;
        const quote = c;
        i++;
        let closed = false;
        while (i < content.length) {
          const ch = content[i];
          i++;
          if (ch === quote) {
            closed = true;
            break;
          }
        }
        if (closed) protectedSpans.push([start, i]);
      } else if (c === "{") {
        stack.push({ kind: "expr", depth: 1 });
        i++;
      } else if (c === "/" && content[i + 1] === ">") {
        stack.pop();
        i += 2;
      } else if (c === ">") {
        stack[stack.length - 1] = { kind: "text" };
        i++;
      } else if (c === "/" && (content[i + 1] === "/" || content[i + 1] === "*")) {
        const token = skipJsNonTemplateToken(content, i);
        if (token) {
          if (token.closed) protectedSpans.push([i, token.next]);
          i = token.next;
        } else {
          i++;
        }
      } else {
        i++;
      }
    } else {
      if (c === "{") {
        stack.push({ kind: "expr", depth: 1 });
        i++;
      } else if (c === "<" && content[i + 1] === "/") {
        let k = i + 2;
        while (k < content.length && content[k] !== ">" && content[k] !== "<") k++;
        if (content[k] === ">") {
          stack.pop();
          i = k + 1;
        } else {
          i++;
        }
      } else if (c === "<" && isJsxOpenStart(content, i, true)) {
        if (content[i + 1] === ">") {
          stack.push({ kind: "text" });
          i += 2;
        } else {
          stack.push({ kind: "tag" });
          i++;
        }
      } else {
        i++;
      }
    }
  }
  return null;
}

function closeInCode(content: string, from: number, protectedSpans: Span[]): Close | null {
  let i = from;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    if (content[i] === "#") {
      while (i < content.length && content[i] !== "\n") i++;
    } else {
      const token = skipJsToken(content, i, protectedSpans);
      if (token) {
        if (token.closed) protectedSpans.push([i, token.next]);
        i = token.next;
      } else {
        i++;
      }
    }
  }
  return null;
}

function closeInPython(content: string, from: number, protectedSpans: Span[]): Close | null {
  let i = from;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i] ?? "";
    if (c === "#") {
      const start = i;
      while (i < content.length && content[i] !== "\n") i++;
      protectedSpans.push([start, i]);
    } else if (c === "'" || c === '"') {
      const start = i;
      if (content[i + 1] === c && content[i + 2] === c) {
        i += 3;
        let closed = false;
        while (i < content.length) {
          if (content[i] === "\\") {
            i += 2;
            continue;
          }
          if (content.startsWith(c.repeat(3), i)) {
            i += 3;
            closed = true;
            break;
          }
          i++;
        }
        if (closed) protectedSpans.push([start, i]);
      } else {
        const str = skipLineString(content, i, c);
        if (str.closed) protectedSpans.push([start, str.next]);
        i = str.next;
      }
    } else i++;
  }
  return null;
}

function closeInJson(content: string, from: number, protectedSpans: Span[]): Close | null {
  let i = from;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    if (content[i] === '"') {
      const start = i;
      const str = skipLineString(content, i, '"');
      if (str.closed) protectedSpans.push([start, str.next]);
      i = str.next;
    } else {
      i++;
    }
  }
  return null;
}

function isScriptOpen(content: string, at: number): boolean {
  if (content.slice(at, at + 7).toLowerCase() !== "<script") return false;
  const next = content[at + 7];
  return next !== undefined && " \t\n\r\f>/".includes(next);
}

function scriptCloseAt(content: string, at: number): number {
  if (content.slice(at, at + 8).toLowerCase() !== "</script") return -1;
  let k = at + 8;
  while (" \t\n\r\f".includes(content[k] ?? "x")) k++;
  return content[k] === ">" ? k + 1 : -1;
}

function skipScriptBody(content: string, from: number, protectedSpans: Span[]): number {
  let i = from;
  while (i < content.length) {
    const end = scriptCloseAt(content, i);
    if (end >= 0) {
      protectedSpans.push([from, end]);
      return end;
    }
    if (content[i] === "/" && content[i + 1] === "/") {
      // Inside `<script>`, `</script>` ends the element even inside a `//` line comment.
      const start = i;
      i += 2;
      while (i < content.length && content[i] !== "\n") {
        const scriptEnd = scriptCloseAt(content, i);
        if (scriptEnd >= 0) {
          protectedSpans.push([from, scriptEnd]);
          return scriptEnd;
        }
        i++;
      }
      protectedSpans.push([start, i]);
      continue;
    }
    const token = skipJsToken(content, i, protectedSpans);
    if (token) {
      if (token.closed) protectedSpans.push([i, token.next]);
      i = token.next;
    } else {
      i++;
    }
  }
  return content.length;
}

function closeInHtml(content: string, from: number, protectedSpans: Span[]): Close | null {
  let i = from;
  let inTag = false;
  let openingScript = false;
  let prevTagChar = "";
  let quote = "";
  let quoteStart = -1;
  while (i < content.length) {
    const c = content[i] ?? "";
    if (quote) {
      if (c === quote) {
        protectedSpans.push([quoteStart, i + 1]);
        quote = "";
      }
      prevTagChar = c;
      i++;
      continue;
    }
    if (inTag) {
      if (c === '"' || c === "'") {
        quote = c;
        quoteStart = i;
        prevTagChar = c;
        i++;
      } else if (c === ">") {
        inTag = false;
        const enterScript = openingScript && prevTagChar !== "/";
        openingScript = false;
        prevTagChar = "";
        i++;
        if (enterScript) i = skipScriptBody(content, i, protectedSpans);
      } else {
        if (!" \t\n\r\f".includes(c)) prevTagChar = c;
        i++;
      }
      continue;
    }
    if (content.startsWith("<!--", i)) {
      const stop = content.indexOf("-->", i + 4);
      if (stop < 0) {
        i = content.length;
      } else {
        protectedSpans.push([i, stop + 3]);
        i = stop + 3;
      }
      continue;
    }
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    if (c === "<" && /[A-Za-z/!?]/.test(content[i + 1] ?? "")) {
      inTag = true;
      openingScript = isScriptOpen(content, i);
      prevTagChar = "<";
    }
    i++;
  }
  return null;
}

function closeByHeuristic(
  content: string,
  from: number,
  protectedSpans: readonly Span[],
): Close | null {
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
    if (inProtected(start, protectedSpans)) {
      search = end;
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
  const protectedSpans: Span[] = [];
  const scanned =
    scan === "js"
      ? closeInJs(content, from, false, protectedSpans)
      : scan === "jsx"
        ? closeInJs(content, from, true, protectedSpans)
        : scan === "python"
          ? closeInPython(content, from, protectedSpans)
          : scan === "json"
            ? closeInJson(content, from, protectedSpans)
            : scan === "html"
              ? closeInHtml(content, from, protectedSpans)
              : scan === "code"
                ? closeInCode(content, from, protectedSpans)
                : null;
  return scanned ?? closeByHeuristic(content, from, protectedSpans);
}
