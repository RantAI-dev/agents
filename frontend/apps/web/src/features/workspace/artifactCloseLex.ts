// Statement and identifier recognition shared by the closing-tag scanners in `artifactClose.ts`
// and runtime inference in `artifacts.ts`. Mirrors the helpers in `artifact_tags/close.rs`.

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

/**
 * Skips the Markdown backtick run at `at` the CommonMark way: three or more at a line start open
 * a fence that ends at a closing fence (or the end); fewer open a code span that ends at the next
 * run of the same length within the paragraph. An unmatched run is literal text.
 */
export function skipMdBackticks(content: string, at: number): number {
  const n = backtickRun(content, at);
  const after = at + n;
  if (n >= 3 && fenceIndentOk(content, at)) {
    const close = new RegExp(`\\n {0,3}\`{${n},}[ \\t\\r]*(?=\\n|$)`, "g");
    close.lastIndex = after;
    const m = close.exec(content);
    return m ? m.index + m[0].length : content.length;
  }
  let k = after;
  while (k < content.length) {
    const c = content[k];
    if (c === "`") {
      const m = backtickRun(content, k);
      if (m === n) return k + m;
      k += m;
    } else if (c === "\n") {
      if (/^[ \t\r]*(?:\n|$)/.test(content.slice(k + 1))) break;
      k++;
    } else k++;
  }
  return after;
}

/** True when `at` starts a physical line after at most three spaces. Looks back at most four. */
function fenceIndentOk(content: string, at: number): boolean {
  for (let back = 1; back <= 4; back++) {
    const c = content[at - back];
    if (c === undefined || c === "\n") return true;
    if (c !== " " || back === 4) return false;
  }
  return false;
}

/** The position and length of the backtick fence that wraps a body starting at `from`, if any. */
export function wrapperFence(content: string, from: number): { at: number; n: number } | null {
  let at = from;
  while (/\s/.test(content[at] ?? "x")) at++;
  const n = backtickRun(content, at);
  return n >= 3 ? { at, n } : null;
}

/**
 * Where the body resumes when `at` starts the closing fence of a `wrapper`-long backtick wrapper:
 * the end of its line, or a closing tag right after it on the same line.
 */
export function wrapperCloseEnd(content: string, at: number, wrapper: number): number | null {
  const n = backtickRun(content, at);
  if (n < wrapper || !fenceIndentOk(content, at)) return null;
  let k = at + n;
  while (content[k] === " " || content[k] === "\t" || content[k] === "\r") k++;
  return k >= content.length || content[k] === "\n" || closeAt(content, k) >= 0 ? k : null;
}

/**
 * Backtick code spans on the line `[from, eol)`, as `[start, end]` pairs: each run pairs with the
 * next run of the same length, and an unpaired run is literal. Linear in the line.
 */
export function lineSpans(content: string, from: number, eol: number): Array<[number, number]> {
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
    if (j !== undefined && open && close) {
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
