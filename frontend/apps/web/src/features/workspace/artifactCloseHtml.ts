export type Close = { start: number; end: number };
export type Span = [number, number];
import { skipBacktickRun, skipFence } from "./artifactMarkdown";

export type Skip = { next: number; closed: boolean };

function isScriptOpen(content: string, at: number): boolean {
  const next = content[at + 7];
  return (
    content.slice(at, at + 7).toLowerCase() === "<script" &&
    next !== undefined &&
    " \t\n\r\f>/".includes(next)
  );
}

function scriptCloseAt(content: string, at: number): number {
  if (content.slice(at, at + 8).toLowerCase() !== "</script") return -1;
  let k = at + 8;
  while (" \t\n\r\f".includes(content[k] ?? "x")) k++;
  return content[k] === ">" ? k + 1 : -1;
}

function skipScriptBody(
  content: string,
  from: number,
  protectedSpans: Span[],
  skipJsToken: (content: string, from: number, protectedSpans: Span[]) => Skip | null,
): number {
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
    } else i++;
  }
  return content.length;
}

export function closeInHtml(
  content: string,
  from: number,
  protectedSpans: Span[],
  closeAt: (content: string, at: number) => number,
  skipJsToken: (content: string, from: number, protectedSpans: Span[]) => Skip | null,
  markdown: boolean,
): Close | null {
  let i = from;
  // The body can begin with a fence immediately after the header.
  const body = markdown ? content.slice(from) : "";
  let inTag = false;
  let openingScript = false;
  let prevTagChar = "";
  while (i < content.length) {
    const c = content[i] ?? "";
    if (inTag) {
      if (c === '"' || c === "'") {
        const stop = content.indexOf(c, i + 1);
        if (stop < 0) return null;
        protectedSpans.push([i, stop + 1]);
        prevTagChar = c;
        i = stop + 1;
      } else if (c === ">") {
        inTag = false;
        const enterScript = openingScript && prevTagChar !== "/";
        openingScript = false;
        prevTagChar = "";
        i++;
        if (enterScript) i = skipScriptBody(content, i, protectedSpans, skipJsToken);
      } else {
        if (!" \t\n\r\f".includes(c)) prevTagChar = c;
        i++;
      }
      continue;
    }
    if (content.startsWith("<!--", i)) {
      const stop = content.indexOf("-->", i + 4);
      if (stop >= 0) protectedSpans.push([i, stop + 3]);
      i = stop < 0 ? content.length : stop + 3;
      continue;
    }
    if (markdown && (c === "`" || c === "~")) {
      const at = i - from;
      const next = c === "`" ? skipBacktickRun(body, at, -1) : skipFence(body, at, -1);
      // An unmatched wrapper leaves the true close available to recovery.
      if (next === -1) return null;
      if (next !== null) {
        protectedSpans.push([i, from + next]);
        i = from + next;
      } else i++;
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
