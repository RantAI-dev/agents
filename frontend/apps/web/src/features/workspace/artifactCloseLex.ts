// Statement and identifier recognition shared by the closing-tag scanners in `artifactClose.ts`
// and runtime inference in `artifacts.ts`. Mirrors the helpers in `artifact_tags/close.rs`.

import type { Skip, Span } from "./artifactCloseHtml";

export type CommentLang = "js" | "python" | "code";

const OPEN_NAME = "<rantai-artifact";
const CLOSE_NAME = "</rantai-artifact";

export function closeAt(content: string, at: number): number {
  if (content.slice(at, at + CLOSE_NAME.length).toLowerCase() !== CLOSE_NAME) return -1;
  let k = at + CLOSE_NAME.length;
  while (" \t\n\r\f".includes(content[k] ?? "x")) k++;
  return content[k] === ">" ? k + 1 : -1;
}

export function openAt(content: string, at: number): boolean {
  if (content.slice(at, at + OPEN_NAME.length).toLowerCase() !== OPEN_NAME) return false;
  const next = content[at + OPEN_NAME.length];
  return next !== undefined && " \t\n\r\f>".includes(next);
}

const IDENT_START_RE = /^[\p{L}$_]/u;
const IDENT_CONT_RE = /^[\p{L}\p{N}$_]/u;
const WORD_CHAR_RE = /^[\p{L}\p{N}]/u;
const PY_PREFIX_RE = /^(?:[rbuf]|rb|br|fr|rf)$/i;

function isIdentStartAt(content: string, pos: number): boolean {
  const cp = content.codePointAt(pos);
  return cp !== undefined && IDENT_START_RE.test(String.fromCodePoint(cp));
}

function readIdentEnd(content: string, from: number): number {
  let k = from;
  while (k < content.length) {
    const cp = content.codePointAt(k);
    if (cp === undefined) break;
    const ch = String.fromCodePoint(cp);
    if (!IDENT_CONT_RE.test(ch)) break;
    k += ch.length;
  }
  return k;
}

function isPythonStringPrefix(content: string, quoteAt: number): boolean {
  for (const len of [2, 1]) {
    if (quoteAt < len) continue;
    const start = quoteAt - len;
    if (!PY_PREFIX_RE.test(content.slice(start, quoteAt))) continue;
    if (start === 0) return true;
    const prev = content[start - 1] ?? "";
    if (!WORD_CHAR_RE.test(prev) && prev !== "_") return true;
  }
  return false;
}

export function isWordApostrophe(content: string, at: number, lang: CommentLang): boolean {
  if (at === 0) return false;
  const prev = content[at - 1] ?? "";
  if (!WORD_CHAR_RE.test(prev)) return false;
  if (lang !== "js" && isPythonStringPrefix(content, at)) return false;
  return !followsExprKeyword(content, at);
}

/** Keywords a string may directly follow (`return'x'`); a quote after them opens a string. */
const EXPR_KEYWORDS = new Set([
  "return",
  "typeof",
  "case",
  "in",
  "of",
  "yield",
  "await",
  "void",
  "delete",
  "throw",
  "else",
  "do",
  "instanceof",
  "new",
  "and",
  "or",
  "not",
  "if",
  "elif",
  "is",
]);

function followsExprKeyword(content: string, at: number): boolean {
  const word = /[\p{L}\p{N}$_]+$/u.exec(content.slice(0, at))?.[0];
  return word !== undefined && EXPR_KEYWORDS.has(word);
}

export function skipWsAndCommentsFwd(content: string, from: number): number {
  let k = from;
  for (;;) {
    while (content[k] === " " || content[k] === "\t") k++;
    if (content[k] !== "/" || content[k + 1] !== "*") return k;
    const stop = content.indexOf("*/", k + 2);
    if (stop < 0) return k;
    k = stop + 2;
  }
}

export function skipTripleQuoted(content: string, from: number, quote: string): Skip {
  let i = from + 3;
  const delim = quote.repeat(3);
  while (i < content.length) {
    if (content[i] === "\\") i += 2;
    else if (content.startsWith(delim, i)) return { next: i + 3, closed: true };
    else i++;
  }
  return { next: Math.min(i, content.length), closed: false };
}

export function skipLineString(content: string, from: number, quote: string): Skip {
  let i = from + 1;
  while (i < content.length) {
    const c = content[i];
    if (c === "\\") i += 2;
    else if (c === quote || c === "\n") return { next: i + 1, closed: c === quote };
    else i++;
  }
  return { next: Math.min(i, content.length), closed: false };
}

export function skipJsNonTemplateToken(content: string, from: number): Skip | null {
  const c = content[from];
  if (c === '"' || c === "'") return skipLineString(content, from, c);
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

export function startsTsDecl(content: string, at: number): boolean {
  let start = at;
  const firstEnd = readIdentEnd(content, start);
  if (content.slice(start, firstEnd) === "export") {
    const afterExport = skipWsAndCommentsFwd(content, firstEnd);
    if (afterExport > firstEnd) start = afterExport;
  }
  const wordEnd = readIdentEnd(content, start);
  const word = content.slice(start, wordEnd);
  const nextPos = skipWsAndCommentsFwd(content, wordEnd);
  if (nextPos === wordEnd) return false;
  if (word === "interface") return isIdentStartAt(content, nextPos);
  if (word === "type" && isIdentStartAt(content, nextPos)) {
    const identEnd = readIdentEnd(content, nextPos);
    const afterIdent = skipWsAndCommentsFwd(content, identEnd);
    const ch = content[afterIdent];
    return ch === "=" || ch === "<";
  }
  return false;
}

export function startsJsLine(content: string, at: number): boolean {
  const wordEnd = readIdentEnd(content, at);
  if (wordEnd === at) return false;
  const word = content.slice(at, wordEnd);
  const nextPos = skipWsAndCommentsFwd(content, wordEnd);
  const hasSep = nextPos > wordEnd;
  const next = content[nextPos] ?? "";
  if (word === "switch") return next === "(";
  if (
    hasSep &&
    (word === "const" ||
      word === "let" ||
      word === "var" ||
      word === "function" ||
      word === "export" ||
      word === "interface")
  ) {
    return next === "{" || next === "[" || isIdentStartAt(content, nextPos);
  }
  if (word === "throw" && (hasSep || "([{\"'`".includes(next))) {
    if (next === "+" || next === "-") return content[nextPos + 1] !== "=";
    return (
      isIdentStartAt(content, nextPos) || (next >= "0" && next <= "9") || "{[(\"'`!~".includes(next)
    );
  }
  if (word === "type" && hasSep && isIdentStartAt(content, nextPos)) {
    const identEnd = readIdentEnd(content, nextPos);
    const afterIdent = skipWsAndCommentsFwd(content, identEnd);
    const ch = content[afterIdent];
    return ch === "=" || ch === "<";
  }
  return false;
}

export function backtickRun(content: string, at: number): number {
  let k = at;
  while (content[k] === "`") k++;
  return k - at;
}

/** True when `at` starts a physical line after at most three spaces. Looks back at most four. */
export function fenceIndentOk(content: string, at: number): boolean {
  for (let back = 1; back <= 4; back++) {
    const c = content[at - back];
    if (c === undefined || c === "\n") return true;
    if (c !== " " || back === 4) return false;
  }
  return false;
}

export type Wrapper = { marker: string; n: number };

/** The position, marker and length of the fence that wraps a body starting at `from`, if any. */
export function wrapperFence(content: string, from: number): ({ at: number } & Wrapper) | null {
  let at = from;
  while (/\s/.test(content[at] ?? "x")) at++;
  const marker = content[at];
  if (marker !== "`" && marker !== "~") return null;
  const n = markerRun(content, at, marker);
  return n >= 3 ? { at, marker, n } : null;
}

export function markerRun(content: string, at: number, marker: string): number {
  let k = at;
  while (content[k] === marker) k++;
  return k - at;
}

/**
 * Where the body resumes when `at` starts the closing fence of a wrapper: the end of its line,
 * or a closing tag right after it on the same line.
 */
export function wrapperCloseEnd(content: string, at: number, wrapper: Wrapper): number | null {
  const n = markerRun(content, at, wrapper.marker);
  if (n < wrapper.n || !fenceIndentOk(content, at)) return null;
  let k = at + n;
  while (content[k] === " " || content[k] === "\t" || content[k] === "\r") k++;
  return k >= content.length || content[k] === "\n" || closeAt(content, k) >= 0 ? k : null;
}

/**
 * Backtick code spans on the line `[from, eol)`, as `[start, end]` pairs: each run pairs with the
 * next run of the same length, and an unpaired run is literal. Linear in the line.
 */
export function lineSpans(
  content: string,
  from: number,
  eol: number,
  escaped?: (line: string, at: number) => boolean,
): Array<[number, number]> {
  const runs: Array<[number, number]> = [];
  for (let k = from; k < eol; ) {
    if (content[k] === "`") {
      const n = Math.min(backtickRun(content, k), eol - k);
      runs.push([k, n]);
      k += n;
    } else k++;
  }
  const nextSame: Array<number | undefined> = new Array(runs.length);
  const last = new Map<number, number>();
  for (let idx = runs.length - 1; idx >= 0; idx--) {
    const n = runs[idx]?.[1] ?? 0;
    nextSame[idx] = last.get(n);
    last.set(n, idx);
  }
  const spans: Array<[number, number]> = [];
  for (let r = 0; r < runs.length; ) {
    const j = nextSame[r];
    const open = runs[r];
    const close = j === undefined ? undefined : runs[j];
    // Backslashes only escape opening runs. Inside a span they are literal.
    if (j !== undefined && open && close && !escaped?.(content, open[0])) {
      spans.push([open[0], close[0] + close[1]]);
      r = j + 1;
    } else r++;
  }
  return spans;
}

/** The end of the line starting the search at `from`. */
export function lineEnd(content: string, from: number): number {
  const eol = content.indexOf("\n", from);
  return eol < 0 ? content.length : eol;
}

/** Inspect only the statement prefix. A console call inside a prose example is not evidence. */
export function startsSourceLine(content: string, lineStart: number): boolean {
  const line = content.slice(lineStart, lineEnd(content, lineStart)).trimStart();
  if (startsJsLine(line, 0)) return true;
  if (!isIdentStartAt(line, 0)) return false;
  const end = readIdentEnd(line, 0);
  const tail = line.slice(end).trimStart();
  return (
    line.slice(0, end) === "return" ||
    /^[=(]/.test(tail) ||
    (tail[0] === "." && isIdentStartAt(tail, 1))
  );
}

export type SuffixBoundary = "close" | "open";

function skipSuffixToken(
  content: string,
  at: number,
  eol: number,
  lang: CommentLang,
): number | null {
  const c = content[at] ?? "";
  if (c === "`") return null;
  if (c === '"' || c === "'") {
    if (c === "'" && isWordApostrophe(content, at, lang)) return null;
    if (lang !== "js" && content[at + 1] === c && content[at + 2] === c) {
      const s = skipTripleQuoted(content.slice(0, eol), at, c);
      return s.closed && s.next <= eol ? s.next : null;
    }
    const s = skipLineString(content, at, c);
    return s.closed && s.next <= eol ? s.next : null;
  }
  if (c === "/" && lang !== "python" && content[at + 1] === "*") {
    const s = skipJsNonTemplateToken(content.slice(0, eol), at);
    return s?.closed && s.next <= eol ? s.next : null;
  }
  return null;
}

/** Classifies the first exposed boundary on the rest of a comment line after a candidate close. */
export function suffixBoundary(
  content: string,
  from: number,
  eol: number,
  lang: CommentLang,
  spans: ReadonlyArray<readonly [number, number]>,
): SuffixBoundary | null {
  let q = spans.findIndex(([, end]) => end > from);
  if (q < 0) q = spans.length;
  for (let i = from; i < eol; ) {
    for (;;) {
      const end = spans[q]?.[1];
      if (end === undefined || end > i) break;
      q++;
    }
    const span = spans[q];
    if (span && i >= span[0] && i < span[1]) {
      i = Math.max(span[1], i + 1);
      continue;
    }
    if (closeAt(content, i) >= 0) return "close";
    if (openAt(content, i)) {
      // A marker surrounded by comment prose can precede the next statement in the same program.
      const end = content.slice(0, eol).indexOf(">", i);
      if (
        end >= 0 &&
        end < eol &&
        /^[ \t]+[\p{L}_][^<]*$/u.test(content.slice(end + 1, eol)) &&
        !startsSourceLine(content, end + 1) &&
        startsSourceLine(content, eol + 1)
      )
        return null;
      return "open";
    }
    const next = skipSuffixToken(content, i, eol, lang);
    i = next ?? i + 1;
  }
  return null;
}

/**
 * Scans comment text from `from` to the end of its line. A tag inside a backtick span is an
 * example; an opener is never a boundary and shields the next close on the line (a whole
 * example). Returns true at any other close, or false at the end of the line.
 */
export function commentTextHasClose(
  content: string,
  from: number,
  spans: Array<[number, number]>,
): boolean {
  const eol = lineEnd(content, from);
  let q = spans.findIndex(([, e]) => e > from);
  if (q < 0) q = spans.length;
  let opener = false;
  for (let k = from; k < eol; ) {
    const span = spans[q];
    if (span && k >= span[0]) {
      k = Math.max(span[1], k + 1);
      q++;
      continue;
    }
    const end = closeAt(content, k);
    if (end >= 0) {
      if (!opener) return true;
      opener = false;
      k = end;
    } else {
      opener ||= openAt(content, k);
      k++;
    }
  }
  return false;
}

const ASCII_WS = /[ \t\n\r\f]/;
const IDENT_START_CHAR = /[A-Za-z_$]/;
const IDENT_CHAR = /[A-Za-z0-9_$]/;
const JS_OP_RE = /=>|[=!]==/y;
const FLOOR_DIV_LHS = /[A-Za-z0-9_)\]]/;
const FLOOR_DIV_RHS = /[ \t]*[A-Za-z0-9_(\-+~=]/y;

export function isJsPrivateIdent(content: string, at: number): boolean {
  if (at > 0 && content[at - 1] === ".") return true;
  if (!IDENT_START_CHAR.test(content[at + 1] ?? "")) return false;
  let k = at + 2;
  while (k < content.length && IDENT_CHAR.test(content[k] ?? "")) k++;
  k = skipWsAndCommentsFwd(content, k);
  const c = content[k] ?? "";
  return (
    "=;(},):?.[".includes(c) || (content.startsWith("in", k) && ASCII_WS.test(content[k + 2] ?? ""))
  );
}

export function jsOpLength(content: string, at: number): number {
  JS_OP_RE.lastIndex = at;
  return JS_OP_RE.exec(content)?.[0].length ?? 0;
}

export function isFloorDivLhs(c: string): boolean {
  return FLOOR_DIV_LHS.test(c);
}

export function isFloorDivRhs(content: string, from: number): boolean {
  FLOOR_DIV_RHS.lastIndex = from;
  return FLOOR_DIV_RHS.test(content);
}

export function skipJsTemplate(content: string, from: number, protectedSpans: Span[]): Skip {
  let i = from + 1;
  let inTemplate = true;
  const braceDepths: number[] = [];
  const templateStarts: number[] = [from];
  while (i < content.length) {
    const c = content[i];
    if (inTemplate) {
      if (c === "\\") i += 2;
      else if (c === "`") {
        i++;
        const start = templateStarts.pop() ?? from;
        if (braceDepths.length === 0) return { next: i, closed: true };
        protectedSpans.push([start, i]);
        inTemplate = false;
      } else if (c === "$" && content[i + 1] === "{") {
        braceDepths.push(1);
        inTemplate = false;
        i += 2;
      } else i++;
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
        } else braceDepths[top] = nextDepth;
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
      } else i++;
    }
  }
  return { next: content.length, closed: false };
}

/** Only a token containing an opener can produce a provisional example card. */
export function containsOpener(content: string, at: number, end: number): boolean {
  for (let i = at; i < end; i++) {
    if (content[i] === "<" && openAt(content, i)) return true;
  }
  return false;
}

export function openExampleAtEnd(content: string, at: number, t: Skip | null): boolean {
  if (!t || t.closed || t.next < content.length) return false;
  const c = content[at];
  if ((c === "'" || c === '"') && !content.startsWith(c.repeat(3), at)) {
    return !content.endsWith("\n") && openAt(content, at + 1);
  }
  return containsOpener(content, at, t.next);
}

export function skipJsToken(content: string, from: number, protectedSpans: Span[]): Skip | null {
  return content[from] === "`"
    ? skipJsTemplate(content, from, protectedSpans)
    : skipJsNonTemplateToken(content, from);
}
