// Finds `<rantai-artifact …>…</rantai-artifact>` in an answer. The server reads the same tags, so
// both run the cases in `tests/fixtures/artifact-tags.json`.

import { findClose } from "./artifactClose";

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
const CODE_SPAN = /(`+)(?!`).*?[^`]\1(?!`)/g;
const BLOCKQUOTE = /^ {0,3}>/;
const INDENTED = /^(\t| {4})/;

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
    const mark = lineStart ? FENCE_LINE.exec(line) : null;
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
      const spans = [...line.matchAll(CODE_SPAN)].map((m) => [m.index, m.index + m[0].length]);
      // With its line break, so that a name alone on its line counts.
      for (const m of content.slice(at, stop + 1).matchAll(OPEN_TAG)) {
        if (!spans.some(([a = 0, b = 0]) => m.index > a && m.index < b)) return at + m.index;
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
