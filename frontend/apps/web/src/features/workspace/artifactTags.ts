// Finds `<rantai-artifact …>…</rantai-artifact>` in an answer. The server reads the same tags, so
// both run the cases in `tests/fixtures/artifact-tags.json`.

import { findClose } from "./artifactClose";
import { lineSpans } from "./artifactCloseLex";

export interface TagSpan {
  /** Where the tag starts, and where the prose goes on after it. */
  start: number;
  end: number;
  attrs: string;
  body: string;
  /** False when the answer ends before the closing tag. */
  closed: boolean;
}

const NAME = "<rantai-artifact";
const CLOSE = "</rantai-artifact>";
/** At the very end the name may still grow into another one; live answers hide it as unfinished. */
const OPEN_TAG = /<rantai-artifact(?=[\s/>])/gi;
const FENCE_LINE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const BLOCKQUOTE = /^ {0,3}>/;
const HEADING = /^ {0,3}#{1,6}(?:[ \t]|$)/;
const LIST_ITEM = /^ {0,3}(?:[-+*]|1[.)])[ \t]+\S/;
const INDENTED = /^(\t| {4})/;

function isEscaped(line: string, at: number): boolean {
  let count = 0;
  for (let k = at; k > 0 && line[k - 1] === "\\"; k--) count++;
  return count % 2 === 1;
}

function lineWithoutCr(line: string): string {
  return line.endsWith("\r") ? line.slice(0, -1) : line;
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

/**
 * Where the next backtick run of exactly `n` starts after `from`, within the paragraph: a blank
 * line or a fence line ends the search (CommonMark code spans). -1 when there is none.
 */
function spanCloseAfter(content: string, from: number, n: number): number {
  for (let k = from; k < content.length; ) {
    const c = content[k];
    if (c === "`") {
      let m = 0;
      while (content[k + m] === "`") m++;
      if (m === n) return k;
      k += m;
    } else if (c === "\n") {
      const nl = content.indexOf("\n", k + 1);
      const line = lineWithoutCr(content.slice(k + 1, nl < 0 ? content.length : nl));
      if (
        line.trim() === "" ||
        FENCE_LINE.test(line) ||
        HEADING.test(line) ||
        LIST_ITEM.test(line) ||
        BLOCKQUOTE.test(line)
      ) {
        return -1;
      }
      k++;
    } else k++;
  }
  return -1;
}

/** Whether the line before the one starting at `lineStart` is blank (or there is none). */
function previousLineBlank(content: string, lineStart: number): boolean {
  if (lineStart === 0) return true;
  const before = content.slice(0, lineStart - 1);
  return before.slice(before.lastIndexOf("\n") + 1).trim() === "";
}

/**
 * The opening tag at or after `from` that is meant, not quoted: code shows tags as examples, and
 * so do blockquotes and Markdown indented code blocks.
 */
function findOpen(content: string, from: number): number {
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
    const mark = lineStart ? FENCE_LINE.exec(lineWithoutCr(line)) : null;
    const run = mark?.[1] ?? "";
    if (fence !== null) {
      if (run.startsWith(fence) && mark?.[2]?.trim() === "") fence = null;
    } else if (run) {
      fence = run;
      indentedCode = false;
    } else if (lineStart && BLOCKQUOTE.test(line)) {
      indentedCode = false;
    } else if (lineStart && INDENTED.test(line) && (prevBlank || indentedCode)) {
      indentedCode = true;
    } else {
      if (lineStart && line.trim() !== "") indentedCode = false;
      const spans = lineSpans(line, 0, line.length, isEscaped);
      // A run left open on its line can close later in the paragraph; the tags between are
      // examples, and the search resumes after the closing run.
      const open =
        lineStart && HEADING.test(lineWithoutCr(line)) ? null : firstOpenRun(line, spans);
      const closeRun = open ? spanCloseAfter(content, stop, open.n) : -1;
      // With its line break, so that a name alone on its line counts.
      const hayEnd = open && closeRun >= 0 ? at + open.at : stop + 1;
      let q = 0;
      for (const m of content.slice(at, hayEnd).matchAll(OPEN_TAG)) {
        while ((spans[q]?.[1] ?? Number.POSITIVE_INFINITY) <= m.index) q++;
        if ((spans[q]?.[0] ?? Number.POSITIVE_INFINITY) >= m.index) return at + m.index;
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
  return -1;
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
    else if ((c === '"' || c === "'") && /=\s*$/.test(content.slice(Math.max(from, i - 4), i))) {
      quote = c;
    }
  }
  return -1;
}

/** The next artifact at or after `from`, or null when only prose is left. */
export function nextTag(content: string, from: number): TagSpan | null {
  const start = findOpen(content, from);
  if (start < 0) return null;
  const head = start + NAME.length;
  const tagEnd = openTagEnd(content, head);
  if (tagEnd < 0) {
    return { start, end: content.length, attrs: content.slice(head), body: "", closed: false };
  }
  const attrs = content.slice(head, tagEnd);
  if (attrs.endsWith("/")) return { start, end: tagEnd + 1, attrs, body: "", closed: true };
  const close = findClose(content, attrs, tagEnd + 1);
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
