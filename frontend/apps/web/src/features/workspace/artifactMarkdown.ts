// Markdown boundaries shared by outer discovery, body protection and lookahead.
// Mirrors `artifact_tags/markdown.rs`.

import { closeAt, fenceIndentOk, markerRun } from "./artifactCloseLex";

export function isBlankLine(line: string): boolean {
  return /^[ \t\r]*$/.test(line);
}

export function isBlockquoteLine(line: string): boolean {
  return /^ {0,3}>/.test(line);
}

export function isIndentedCodeLine(line: string): boolean {
  return line.startsWith("\t") || line.startsWith("    ");
}

export function isHeadingLine(line: string): boolean {
  return /^ {0,3}#{1,6}(?:[ \t\r]|$)/.test(line);
}

export function startsListItem(line: string): boolean {
  const text = line.endsWith("\r") ? line.slice(0, -1) : line;
  return /^ {0,3}(?:[-+*]|1[.)])[ \t]+\S/.test(text);
}

/** A fence line for the tag scanner: up to three spaces, then a run of backticks or tildes. */
export function fenceLine(line: string): { run: string; rest: string } | null {
  const text = line.endsWith("\r") ? line.slice(0, -1) : line;
  const m = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(text);
  if (!m) return null;
  const run = m[1] ?? "";
  if (run[0] === "`" && (m[2] ?? "").includes("`")) return null;
  return { run, rest: m[2] ?? "" };
}

function lineEndAt(content: string, from: number): number {
  const nl = content.indexOf("\n", from);
  return nl < 0 ? content.length : nl;
}

/**
 * When `at` starts a Markdown fence (with its marker), the line position after its closing
 * fence (or the end of input for an unclosed fence). Closing fences may end before an artifact
 * close tag, since the tag boundary is not part of the Markdown body.
 */
export function skipFence(content: string, at: number, unclosed = content.length): number | null {
  const marker = content[at];
  if (marker !== "`" && marker !== "~") return null;
  if (!fenceIndentOk(content, at)) return null;
  const n = markerRun(content, at, marker);
  if (n < 3) return null;
  const openingEnd = content.indexOf("\n", at + n);
  const lineStop = openingEnd < 0 ? content.length : openingEnd;
  if (marker === "`" && content.slice(at + n, lineStop).includes("`")) return null;
  if (openingEnd < 0) return unclosed;
  let linePos = openingEnd + 1;
  while (linePos < content.length) {
    const lineEnd = lineEndAt(content, linePos);
    let k = linePos;
    let spaces = 0;
    while (spaces < 3 && content[k] === " ") {
      k++;
      spaces++;
    }
    if (content[k] === marker) {
      const m = markerRun(content, k, marker);
      if (m >= n) {
        let r = k + m;
        while (content[r] === " " || content[r] === "\t" || content[r] === "\r") r++;
        if (r === lineEnd || closeAt(content, r) >= 0) return r;
      }
    }
    if (lineEnd >= content.length) break;
    linePos = lineEnd + 1;
  }
  return unclosed;
}

/**
 * Where the next backtick run of exactly `n` starts at or after `from` (CommonMark code span),
 * `"boundary"` at a blank line, fence, heading, list item or blockquote boundary, or `"end"` when
 * the input runs out first, so a live prefix may still close the span.
 */
export function spanScan(content: string, from: number, n: number): number | "boundary" | "end" {
  for (let k = from; k < content.length; ) {
    const c = content[k];
    if (c === "`") {
      const m = markerRun(content, k, "`");
      if (m === n) return k;
      k += m;
    } else if (c === "\n") {
      const lineStart = k + 1;
      const end = lineEndAt(content, lineStart);
      const line = content.slice(lineStart, end);
      // A trailing LF may still be a soft break until the next line is complete.
      if (end === content.length && isBlankLine(line)) return "end";
      if (
        isBlankLine(line) ||
        fenceLine(line) !== null ||
        isHeadingLine(line) ||
        startsListItem(line) ||
        isBlockquoteLine(line)
      ) {
        return "boundary";
      }
      k++;
    } else k++;
  }
  return "end";
}

/** Where the code span closes, or `null` when it does not (see `spanScan`). */
export function spanCloseAfter(content: string, from: number, n: number): number | null {
  const close = spanScan(content, from, n);
  return typeof close === "number" ? close : null;
}

/**
 * Skip a backtick run as Markdown: a fence shields through its closing fence (or end), a code
 * span through its matching run, and an unmatched run is literal text after its opening run.
 */
export function skipBacktickRun(content: string, at: number, unclosed = content.length): number {
  const n = markerRun(content, at, "`");
  if (n === 0) return at;
  const fence = skipFence(content, at, unclosed);
  if (fence !== null) return fence;
  const close = spanCloseAfter(content, at + n, n);
  return close === null ? at + n : close + n;
}

/** The end of an HTML comment starting at `at`, or to the end of input when unclosed. */
export function htmlCommentEnd(content: string, at: number): number | null {
  if (!content.startsWith("<!--", at)) return null;
  const stop = content.indexOf("-->", at + 4);
  return stop < 0 ? content.length : stop + 3;
}
