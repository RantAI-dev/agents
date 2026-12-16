// Finds `<rantai-artifact …>…</rantai-artifact>` in an answer. The server reads the same tags, so
// both run the cases in `tests/fixtures/artifact-tags.json`.

import { findClose } from "./artifactClose";
import { lineSpans } from "./artifactCloseLex";
import {
  fenceLine,
  htmlCommentEnd,
  isBlockquoteLine,
  isHeadingLine,
  isIndentedCodeLine,
  spanScan,
} from "./artifactMarkdown";

export interface TagSpan {
  /** Where the tag starts, and where the prose goes on after it. */
  start: number;
  end: number;
  attrs: string;
  body: string;
  /** False when the answer ends before the closing tag. */
  closed: boolean;
  /**
   * Live only: a code span still open at the end of the prefix may yet close past this opener and
   * make it an example, so neither a card nor the raw tag can be shown from `start` on.
   */
  held?: true;
}

const NAME = "<rantai-artifact";
const CLOSE = "</rantai-artifact>";
function isEscaped(line: string, at: number): boolean {
  let count = 0;
  for (let k = at; k > 0 && line[k - 1] === "\\"; k--) count++;
  return count % 2 === 1;
}

/** Length of the longest suffix of `text` that is a proper prefix of `token`. */
export function partialSuffix(text: string, token: string): number {
  for (let n = Math.min(token.length - 1, text.length); n > 0; n--) {
    if (token.startsWith(text.slice(text.length - n).toLowerCase())) return n;
  }
  return 0;
}

/** How much of the end of a live answer may still turn out to be a tag. */
export function unfinishedTag(text: string): number {
  return partialSuffix(text, `${NAME} `);
}

/** The first backtick run on `line` outside every span. */
function firstOpenRun(line: string, spans: number[][]): { at: number; n: number } | null {
  // Spans come in order, so one pointer keeps this linear in the line.
  let q = 0;
  for (let i = 0; i < line.length; ) {
    if (line[i] !== "`") {
      i++;
      continue;
    }
    let n = 0;
    while (line[i + n] === "`") n++;
    if (isEscaped(line, i)) {
      i += n;
      continue;
    }
    while ((spans[q]?.[1] ?? Number.POSITIVE_INFINITY) <= i) q++;
    if ((spans[q]?.[0] ?? Number.POSITIVE_INFINITY) >= i + n) return { at: i, n };
    i += n;
  }
  return null;
}

/** Whether the line before the one starting at `lineStart` is blank (or there is none). */
function previousLineBlank(content: string, lineStart: number): boolean {
  if (lineStart === 0) return true;
  const before = content.slice(0, lineStart - 1);
  return before.slice(before.lastIndexOf("\n") + 1).trim() === "";
}

const WORD_CHAR_RE = /^[\p{L}\p{N}]$/u;

function charBefore(content: string, at: number): string {
  if (at <= 0) return "";
  const unit = content.charCodeAt(at - 1);
  if (unit >= 0xdc00 && unit <= 0xdfff && at >= 2) {
    const high = content.charCodeAt(at - 2);
    if (high >= 0xd800 && high <= 0xdbff) return content.slice(at - 2, at);
  }
  return content[at - 1] ?? "";
}

function charAt(content: string, at: number): string {
  const cp = content.codePointAt(at);
  return cp === undefined ? "" : String.fromCodePoint(cp);
}

function isWordChar(ch: string): boolean {
  return ch !== "" && WORD_CHAR_RE.test(ch);
}

function opensQuote(content: string, at: number, quote: string): boolean {
  return quote !== "'" || !isWordChar(charBefore(content, at));
}

function isQuoteEnd(content: string, at: number, quote: string): boolean {
  if (quote !== "'") return true;
  return !(isWordChar(charBefore(content, at)) && isWordChar(charAt(content, at + 1)));
}

function findQuoteEnd(content: string, from: number, quote: string): number {
  for (let k = from + 1; k < content.length; k++) {
    if (content[k] === "\n" && /^[ \t\r]*\n/.test(content.slice(k + 1))) return -1;
    // Attribute quotes are not closing delimiters for surrounding prose.
    if (content[k] === "<" && openerAt(content, k)) {
      const end = openTagEnd(content, k + NAME.length);
      if (end < 0) return -1;
      k = end;
      continue;
    }
    if (content[k] === quote && !isEscaped(content, k) && isQuoteEnd(content, k, quote))
      return k + 1;
  }
  return -1;
}

function openerAt(content: string, at: number): boolean {
  if (content.slice(at, at + NAME.length).toLowerCase() !== NAME) return false;
  const next = content[at + NAME.length];
  return next !== undefined && (/\s/.test(next) || next === "/" || next === ">");
}

/**
 * The opening tag at or after `from` that is meant, not quoted: code shows tags as examples, and
 * so do blockquotes, quoted examples, HTML comments and Markdown indented code blocks.
 */
function findOpen(content: string, from: number, live: boolean): { at: number; held: boolean } {
  // Where a live prefix ends inside a code span that may still close; openers after it wait.
  let holdFrom = -1;
  let fence: string | null = null;
  let indentedCode = false;
  let prevBlank = previousLineBlank(content, from);
  let at = from;
  while (at < content.length) {
    const nl = content.indexOf("\n", at);
    const stop = nl < 0 ? content.length : nl;
    const line = content.slice(at, stop);
    // A tag can end mid-line; what follows it on that line never opens a fence.
    const lineStart = at === 0 || content[at - 1] === "\n";
    const mark = lineStart ? fenceLine(line) : null;
    const run = mark?.run ?? "";
    if (fence !== null) {
      if (run.startsWith(fence) && mark?.rest.trim() === "") fence = null;
    } else if (run) {
      fence = run;
      indentedCode = false;
    } else if (lineStart && isBlockquoteLine(line)) {
      indentedCode = false;
    } else if (lineStart && isIndentedCodeLine(line) && (prevBlank || indentedCode)) {
      indentedCode = true;
    } else {
      if (lineStart && line.trim() !== "") indentedCode = false;
      const spans = lineSpans(line, 0, line.length, isEscaped);
      // A run left open on its line can close later in the paragraph; the tags between are
      // examples, and the search resumes after the closing run.
      const open = lineStart && isHeadingLine(line) ? null : firstOpenRun(line, spans);
      const scan = open ? spanScan(content, stop, open.n) : "boundary";
      const closeRun = typeof scan === "number" ? scan : -1;
      if (live && open && scan === "end" && holdFrom < 0) holdFrom = at + open.at;
      const crossOpen = open && closeRun >= 0 ? at + open.at : -1;
      const crossResume = open && closeRun >= 0 ? closeRun + open.n : -1;
      // With its line break, so that a name alone on its line counts.
      const hayEnd = open && closeRun >= 0 ? at + open.at : Math.min(stop + 1, content.length);
      let spanQ = 0;
      let k = at;
      let jump: number | null = null;
      while (k < hayEnd) {
        while ((spans[spanQ]?.[1] ?? Number.POSITIVE_INFINITY) + at <= k) spanQ++;
        const span = spans[spanQ];
        if (span && k >= at + span[0] && k < at + span[1]) {
          k = at + span[1];
          continue;
        }
        const c = content[k];
        if (c === '"' || c === "'") {
          if (!isEscaped(content, k) && opensQuote(content, k, c)) {
            const end = findQuoteEnd(content, k, c);
            if (end >= 0) {
              if (end <= hayEnd) {
                k = end;
                continue;
              }
              jump = crossOpen >= 0 && end > crossOpen ? Math.max(end, crossResume) : end;
              break;
            }
          }
          k++;
          continue;
        }
        if (c === "<") {
          const end = htmlCommentEnd(content, k);
          if (end !== null) {
            if (end >= content.length) return { at: -1, held: false };
            if (end <= hayEnd) {
              k = end;
              continue;
            }
            jump = crossOpen >= 0 && end > crossOpen ? Math.max(end, crossResume) : end;
            break;
          }
          if (openerAt(content, k)) return { at: k, held: holdFrom >= 0 && k > holdFrom };
        }
        k++;
      }
      if (jump !== null) {
        prevBlank = false;
        indentedCode = false;
        at = Math.max(jump, at + 1);
        continue;
      }
      if (open && closeRun >= 0) {
        prevBlank = false;
        at = closeRun + open.n;
        continue;
      }
    }
    prevBlank = line.trim() === "";
    at = stop + 1;
  }
  return { at: -1, held: false };
}

/** The `>` that ends the opening tag; one inside a quoted value does not. */
function openTagEnd(content: string, from: number): number {
  let quote = "";
  for (let i = from; i < content.length; i++) {
    const c = content[i] ?? "";
    // No value spans lines, so an unmatched quote cannot swallow the document.
    if (quote) {
      if (c === quote || c === "\n") quote = "";
    } else if (c === ">") return i;
    else if (c === '"' || c === "'") {
      let j = i;
      while (j > from && /[ \t\n\r\f]/.test(content[j - 1] ?? "")) j--;
      if (j > from && content[j - 1] === "=") quote = c;
    }
  }
  return -1;
}

/**
 * The next artifact at or after `from`, or null when only prose is left. `live` reads `content` as
 * a streaming prefix: constructs it ends inside may still change what follows them.
 */
export function nextTag(content: string, from: number, live = false): TagSpan | null {
  const { at: start, held } = findOpen(content, from, live);
  if (start < 0) return null;
  if (held) return { start, end: content.length, attrs: "", body: "", closed: false, held };
  const head = start + NAME.length;
  const tagEnd = openTagEnd(content, head);
  if (tagEnd < 0) {
    return { start, end: content.length, attrs: content.slice(head), body: "", closed: false };
  }
  const attrs = content.slice(head, tagEnd);
  if (attrs.endsWith("/")) return { start, end: tagEnd + 1, attrs, body: "", closed: true };
  const close = findClose(content, attrs, tagEnd + 1, live);
  if (!close) {
    const rest = content.slice(tagEnd + 1);
    const body = rest.slice(0, rest.length - partialSuffix(rest, CLOSE));
    return { start, end: content.length, attrs, body, closed: false };
  }
  return {
    start,
    end: close.end,
    attrs,
    body: content.slice(tagEnd + 1, close.start),
    closed: true,
  };
}

/** All artifact tags in `content`, in order, skipping tags quoted in code or blockquotes. */
export function findTagSpans(content: string): TagSpan[] {
  const spans: TagSpan[] = [];
  for (let pos = 0, tag = nextTag(content, 0); tag; tag = nextTag(content, pos)) {
    spans.push(tag);
    pos = tag.end;
  }
  return spans;
}
