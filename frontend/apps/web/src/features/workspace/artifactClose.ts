// Closing-tag recognition inside an artifact body, by language. Mirrors `artifact_tags/close.rs`
// on the server; both run `tests/fixtures/artifact-tags.json`.

import { type Close, type Skip, type Span, closeInHtml } from "./artifactCloseHtml";
export type { Close };
import {
  type CommentLang,
  type Wrapper,
  backtickRun,
  closeAt,
  isFloorDivLhs,
  isFloorDivRhs,
  isJsPrivateIdent,
  jsOpLength,
  lineEnd,
  lineSpans,
  markerRun,
  openAt,
  openExampleAtEnd,
  skipJsNonTemplateToken,
  skipJsToken,
  skipLineString,
  skipTripleQuoted,
  skipWsAndCommentsFwd,
  startsJsLine,
  suffixBoundary,
  wrapperCloseEnd,
  wrapperFence,
} from "./artifactCloseLex";
import { hasLaterCloseBeforeOpen } from "./artifactCloseLookahead";
import { protectedContains, protectedCoverage } from "./artifactProtected";

type Scan = "js" | "jsx" | "python" | "json" | "html" | "markdown" | "code" | "heuristic";

/** Keep recovery out of a token that can still close around an example. */
function protectToken(
  content: string,
  at: number,
  token: Skip,
  spans: Span[],
  live: boolean,
): void {
  if (token.closed || (live && openExampleAtEnd(content, at, token))) spans.push([at, token.next]);
}

const CLOSE_NAME = "</rantai-artifact";
const ATTR = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))/g;
const FENCE_LANG = /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/;

function scanOf(name: string, isKind: boolean): Scan | undefined {
  if (/^(?:tsx|jsx)$/.test(name) || (isKind && name === "react")) return "jsx";
  if (/^(?:javascript|js|typescript|ts)$/.test(name) || (!isKind && name === "mjs")) return "js";
  if (name === "python" || name === "py") return "python";
  if (name === "json" || (isKind && /^(?:deck|slides|presentation|motion)$/.test(name)))
    return "json";
  if (/^(?:html|svg)$/.test(name)) return "html";
  if (/^(?:markdown|md)$/.test(name) || (isKind && name === "document")) return "markdown";
  return undefined;
}

function scanFor(attrs: string, content: string, bodyStart: number): Scan {
  const a: Record<string, string> = {};
  for (const m of attrs.matchAll(ATTR)) a[(m[1] ?? "").toLowerCase()] = m[2] ?? m[3] ?? m[4] ?? "";
  const named = (a.kind ?? a.type ?? "").trim().toLowerCase();
  const language =
    (a.language ?? "").trim().toLowerCase() ||
    (FENCE_LANG.exec(content.slice(bodyStart))?.[1] ?? "").toLowerCase();
  return (
    scanOf(named, true) ?? scanOf(language, false) ?? (named === "code" ? "code" : "heuristic")
  );
}

/** A candidate inside a backtick span of the comment is an example and never a boundary. */
function scanLineComment(
  content: string,
  from: number,
  lang: CommentLang,
  wrapper: Wrapper | null,
  protectedSpans: Span[],
  live: boolean,
): Close | number {
  const eol = lineEnd(content, from);
  const spans = lineSpans(content, from, eol);
  // Code spans in a comment are finished literals: recovery must not take a quoted close.
  for (const span of spans) protectedSpans.push(span);
  let q = 0;
  let k = from;
  while (k < eol) {
    const span = spans[q];
    if (span && k >= span[0]) {
      k = Math.max(span[1], k + 1);
      q++;
      continue;
    }
    const c = content[k];
    if ((c === '"' || c === "'") && openAt(content, k + 1)) {
      const example = skipLineString(content, k, c);
      if (example.closed && example.next <= eol) {
        protectedSpans.push([k, example.next]);
        k = example.next;
        while ((spans[q]?.[1] ?? Number.POSITIVE_INFINITY) <= k) q++;
        continue;
      }
    }
    const end = closeAt(content, k);
    if (end >= 0) {
      const boundary = suffixBoundary(content, end, eol, lang, spans);
      const later =
        boundary === "close" ||
        (boundary === null && hasLaterCloseBeforeOpen(content, eol, lang, wrapper, live));
      if (!later) return { start: k, end };
      protectedSpans.push([k, end]);
      k = end;
      continue;
    }
    k++;
  }
  return eol;
}

function skipTsTypeArgs(content: string, from: number, protectedSpans?: Span[]): number {
  if (content[from] !== "<") return -1;
  let k = from;
  let depth = 0;
  while (k < content.length) {
    const c = content[k];
    if (c === '"' || c === "'") {
      const str = skipLineString(content, k, c);
      if (!str.closed) return -1;
      protectedSpans?.push([k, str.next]);
      k = str.next;
    } else if (c === "<") {
      depth++;
      k++;
    } else if (c === ">") {
      if (k > from && content[k - 1] === "=") k++;
      else if (--depth === 0) return k + 1;
      else k++;
    } else k++;
  }
  return -1;
}

const ASCII_WS = /[ \t\n\r\f]/;
const IDENT_CHAR = /[A-Za-z0-9_$]/;
const DIGIT_OR_CLOSE = /[0-9)\]]/;
const JSX_PREFIX_KEYWORDS = new Set(
  "return yield await throw case else default typeof void delete in of".split(" "),
);
const TAG_START = /[A-Za-z_$]/;
const TAG_NAME_CHAR = /[A-Za-z0-9_$.:-]/;
const TAG_AFTER_WS = /[A-Za-z_>${/]/;

function isJsxOpenStart(content: string, at: number, prevBlocksJsx: boolean): boolean {
  const next = content[at + 1];
  if (next === undefined || prevBlocksJsx) return false;
  if (next === ">") return true;
  if (!TAG_START.test(next)) return false;
  let k = at + 2;
  while (k < content.length && TAG_NAME_CHAR.test(content[k] ?? "")) k++;
  const t = skipWsAndCommentsFwd(content, k);
  if (content[t] === "<") {
    const afterArgs = skipTsTypeArgs(content, t);
    if (afterArgs < 0) return false;
    k = afterArgs;
  }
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

type JsxFrame =
  | { kind: "tag" }
  | { kind: "text" }
  | { kind: "expr"; depth: number; blocksJsx: boolean; wasDot: boolean };

function closeInJs(
  content: string,
  from: number,
  jsx: boolean,
  protectedSpans: Span[],
  live: boolean,
): Close | null {
  let i = from;
  const stack: JsxFrame[] = [];
  const rootExpr = { blocksJsx: false, wasDot: false };
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i] ?? "";
    const top = stack[stack.length - 1];
    if (!top || top.kind === "expr") {
      const expr = top?.kind === "expr" ? top : rootExpr;
      if (c === "/" && content[i + 1] === "/") {
        const res = scanLineComment(content, i + 2, "js", null, protectedSpans, live);
        if (typeof res !== "number") return res;
        i = res;
      } else {
        const token = skipJsToken(content, i, protectedSpans);
        if (token) {
          protectToken(content, i, token, protectedSpans, live);
          if (c !== "/") {
            expr.blocksJsx = true;
            expr.wasDot = false;
          }
          i = token.next;
        } else if (ASCII_WS.test(c)) i++;
        else if (c === "{" || c === "}") {
          if (c === "{") {
            if (top?.kind === "expr") top.depth++;
          } else if (top?.kind === "expr" && --top.depth === 0) stack.pop();
          expr.blocksJsx = expr.wasDot = false;
          i++;
        } else if (jsx && c === "<" && isJsxOpenStart(content, i, expr.blocksJsx)) {
          stack.push({ kind: content[i + 1] === ">" ? "text" : "tag" });
          i += content[i + 1] === ">" ? 2 : 1;
        } else if (TAG_START.test(c)) {
          const start = i++;
          while (i < content.length && IDENT_CHAR.test(content[i] ?? "")) i++;
          expr.blocksJsx = expr.wasDot || !JSX_PREFIX_KEYWORDS.has(content.slice(start, i));
          expr.wasDot = false;
        } else if (content.startsWith("...", i)) {
          expr.blocksJsx = expr.wasDot = false;
          i += 3;
        } else {
          expr.wasDot = c === ".";
          expr.blocksJsx = c === "." || DIGIT_OR_CLOSE.test(c);
          i++;
        }
      }
    } else if (top.kind === "tag") {
      if (c === '"' || c === "'") {
        const stop = content.indexOf(c, i + 1);
        if (stop >= 0) protectedSpans.push([i, stop + 1]);
        i = stop < 0 ? content.length : stop + 1;
      } else if (c === "{") {
        stack.push({ kind: "expr", depth: 1, blocksJsx: false, wasDot: false });
        i++;
      } else if (c === "<") {
        const next = skipTsTypeArgs(content, i, protectedSpans);
        i = next >= 0 ? next : i + 1;
      } else if (c === "/" && content[i + 1] === ">") {
        stack.pop();
        i += 2;
      } else if (c === ">") {
        stack[stack.length - 1] = { kind: "text" };
        i++;
      } else if (c === "/" && content[i + 1] === "/") {
        const res = scanLineComment(content, i + 2, "js", null, protectedSpans, live);
        if (typeof res !== "number") return res;
        i = res;
      } else if (c === "/" && content[i + 1] === "*") {
        const token = skipJsNonTemplateToken(content, i);
        if (token) protectToken(content, i, token, protectedSpans, live);
        i = token ? token.next : i + 1;
      } else i++;
    } else if (c === "{") {
      stack.push({ kind: "expr", depth: 1, blocksJsx: false, wasDot: false });
      i++;
    } else if (c === "<" && content[i + 1] === "/") {
      let k = i + 2;
      while (k < content.length && content[k] !== ">" && content[k] !== "<") k++;
      if (content[k] === ">") stack.pop();
      i = content[k] === ">" ? k + 1 : i + 1;
    } else if (c === "<" && isJsxOpenStart(content, i, false)) {
      stack.push({ kind: content[i + 1] === ">" ? "text" : "tag" });
      i += content[i + 1] === ">" ? 2 : 1;
    } else i++;
  }
  return null;
}

function closeInCode(
  content: string,
  from: number,
  protectedSpans: Span[],
  live: boolean,
): Close | null {
  let i = from;
  let lineIsJs = false;
  let atLineStart = true;
  let prevFloorLhs = false;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i] ?? "";
    if (c === "\n") {
      lineIsJs = prevFloorLhs = false;
      atLineStart = true;
      i++;
      continue;
    }
    if (c === " " || c === "\t") {
      i++;
      continue;
    }
    const wasLineStart = atLineStart;
    const wasFloorLhs = prevFloorLhs;
    atLineStart = prevFloorLhs = false;
    if (c === "#") {
      if (isJsPrivateIdent(content, i)) i++;
      else {
        const res = scanLineComment(content, i + 1, "code", null, protectedSpans, live);
        if (typeof res !== "number") return res;
        i = res;
      }
    } else if (c === "/" && content[i + 1] === "/") {
      if (!lineIsJs && wasFloorLhs && isFloorDivRhs(content, i + 2)) i += 2;
      else {
        const res = scanLineComment(content, i + 2, "code", null, protectedSpans, live);
        if (typeof res !== "number") return res;
        i = res;
      }
    } else if ((c === '"' || c === "'") && content[i + 1] === c && content[i + 2] === c) {
      const str = skipTripleQuoted(content, i, c);
      protectToken(content, i, str, protectedSpans, live);
      i = str.next;
    } else {
      const token = skipJsToken(content, i, protectedSpans);
      if (token) {
        protectToken(content, i, token, protectedSpans, live);
        i = token.next;
      } else {
        if (wasLineStart && startsJsLine(content, i)) lineIsJs = true;
        const op = jsOpLength(content, i);
        if (op > 0) {
          lineIsJs = true;
          i += op;
        } else {
          prevFloorLhs = isFloorDivLhs(c);
          i++;
        }
      }
    }
  }
  return null;
}

function closeInPython(
  content: string,
  from: number,
  protectedSpans: Span[],
  live: boolean,
): Close | null {
  const fence = wrapperFence(content, from);
  let wrapper: Wrapper | null = fence ? { marker: fence.marker, n: fence.n } : null;
  const wrapperAt = fence?.at ?? 0;
  let i = from;
  while (i < content.length) {
    const end = closeAt(content, i);
    if (end >= 0) return { start: i, end };
    const c = content[i] ?? "";
    if (c === "`" || c === "~") {
      const run = Math.max(1, markerRun(content, i, c));
      let next: number | null = null;
      if (wrapper !== null && i > wrapperAt && wrapper.marker === c) {
        next = wrapperCloseEnd(content, i, wrapper);
      }
      if (next !== null) {
        wrapper = null;
        i = next;
      } else if (c === "`" || wrapper?.marker === c) {
        // One step per run keeps long delimiter runs linear.
        i += run;
      } else {
        i++;
      }
    } else if (c === "#") {
      const res = scanLineComment(content, i + 1, "python", wrapper, protectedSpans, live);
      if (typeof res !== "number") return res;
      protectedSpans.push([i, res]);
      i = res;
    } else if (c === "'" || c === '"') {
      const str =
        content[i + 1] === c && content[i + 2] === c
          ? skipTripleQuoted(content, i, c)
          : skipLineString(content, i, c);
      protectToken(content, i, str, protectedSpans, live);
      i = str.next;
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
      const str = skipLineString(content, i, '"');
      if (str.closed) protectedSpans.push([i, str.next]);
      i = str.next;
    } else i++;
  }
  return null;
}

function findCloseName(content: string, from: number): number {
  const len = CLOSE_NAME.length;
  for (let k = from; k + len <= content.length; k++) {
    if (content.charCodeAt(k) !== CLOSE_NAME.charCodeAt(0)) continue;
    let ok = true;
    for (let j = 1; j < len; j++) {
      const code = content.charCodeAt(k + j);
      const lower = code >= 65 && code <= 90 ? code + 32 : code;
      if (lower !== CLOSE_NAME.charCodeAt(j)) {
        ok = false;
        break;
      }
    }
    if (ok) return k;
  }
  return -1;
}

function closeByHeuristic(
  content: string,
  from: number,
  protectedSpans: readonly Span[],
): Close | null {
  const cover = protectedCoverage(content.length, protectedSpans);
  let first: Close | null = null;
  let search = from;
  for (;;) {
    const start = findCloseName(content, search);
    if (start < 0) return first;
    const end = closeAt(content, start);
    if (end < 0 || protectedContains(cover, start)) {
      search = end < 0 ? start + 1 : end;
      continue;
    }
    first ??= { start, end };
    const next = content[end];
    if (next === undefined || !"\"'`\\".includes(next)) return { start, end };
    search = end;
  }
}

/** `live` reads `content` as a streaming prefix that later chunks extend. */
export function findClose(
  content: string,
  attrs: string,
  from: number,
  live = false,
): Close | null {
  const scan = scanFor(attrs, content, from);
  const p: Span[] = [];
  const scanned =
    scan === "js" || scan === "jsx"
      ? closeInJs(content, from, scan === "jsx", p, live)
      : scan === "python"
        ? closeInPython(content, from, p, live)
        : scan === "json"
          ? closeInJson(content, from, p)
          : scan === "html" || scan === "markdown"
            ? closeInHtml(content, from, p, closeAt, skipJsToken, scan === "markdown")
            : scan === "code"
              ? closeInCode(content, from, p, live)
              : null;
  return scanned ?? closeByHeuristic(content, from, p);
}
