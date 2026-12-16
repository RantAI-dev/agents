// Line-comment lookahead: does a genuine close occur before the next real opener?
// Mirrors `artifact_tags/lookahead.rs`.

import type { Span } from "./artifactCloseHtml";
import {
  type CommentLang,
  type Wrapper,
  backtickRun,
  closeAt,
  commentTextHasClose,
  containsOpener,
  isFloorDivLhs,
  isFloorDivRhs,
  isJsPrivateIdent,
  isWordApostrophe,
  jsOpLength,
  lineEnd,
  lineSpans,
  openAt,
  openExampleAtEnd,
  skipJsToken,
  skipLineString,
  skipTripleQuoted,
  startsJsLine,
  startsSourceLine,
  wrapperCloseEnd,
} from "./artifactCloseLex";
import {
  htmlCommentEnd,
  isBlankLine,
  isIndentedCodeLine,
  skipBacktickRun,
  skipFence,
} from "./artifactMarkdown";

function lineBeforeIsBlank(content: string, newlinePos: number): boolean {
  const before = content.slice(0, newlinePos);
  return /^[ \t\r]*$/.test(before.slice(before.lastIndexOf("\n") + 1));
}

export function hasLaterCloseBeforeOpen(
  content: string,
  afterPos: number,
  lang: CommentLang,
  openWrapper: Wrapper | null,
  live = false,
): boolean {
  let wrapper = openWrapper;
  let i = afterPos;
  const scratch: Span[] = [];
  let lineIsJs = false;
  let codeLine = false;
  let atLineStart = false;
  let prevFloorLhs = false;
  let inIndentedCode = false;
  let sourceExample = false;
  while (i < content.length) {
    if (closeAt(content, i) >= 0) return true;
    if (openAt(content, i)) return false;
    const c = content[i] ?? "";
    if (c === "\n") {
      const prevBlank = lineBeforeIsBlank(content, i);
      lineIsJs = prevFloorLhs = false;
      atLineStart = true;
      i++;
      codeLine = startsSourceLine(content, i);
      if (i < content.length) {
        const nl = lineEnd(content, i);
        const line = content.slice(i, nl);
        const blank = isBlankLine(line);
        // Keep a declaration across chunks. A call-like phrase alone can be prose, e.g. "Note (optional)".
        if (live && lang !== "python" && startsJsLine(line.trimStart(), 0)) sourceExample = true;
        // A quoted opener in continuing source must not become prose between stream chunks.
        if (codeLine || /^(?:#|\/\/|class )/.test(line.trimStart())) {
          for (const quote of line.matchAll(/['"]/g)) {
            if (openAt(content, i + quote.index + 1)) sourceExample = true;
          }
        }
        if (!blank && isIndentedCodeLine(line) && (prevBlank || inIndentedCode) && !codeLine) {
          inIndentedCode = true;
          i = nl;
          continue;
        }
        if (!blank) inIndentedCode = false;
      }
      continue;
    }
    if (c === " " || c === "\t") {
      i++;
      continue;
    }
    const wasLineStart = atLineStart;
    const wasFloorLhs = prevFloorLhs;
    atLineStart = prevFloorLhs = false;

    if ((c === "`" || c === "~") && wrapper !== null && wrapper.marker === c) {
      const next = wrapperCloseEnd(content, i, wrapper);
      if (next !== null) {
        wrapper = null;
        i = next;
        continue;
      }
    }
    if (c === "~" && wrapper === null && !(codeLine || lineIsJs)) {
      const next = skipFence(content, i);
      if (next !== null) {
        i = next;
        continue;
      }
      i++;
      continue;
    }
    if (c === "<" && !(codeLine || lineIsJs) && content.startsWith("<!--", i)) {
      const next = htmlCommentEnd(content, i);
      if (next !== null) {
        i = next;
        continue;
      }
    }

    let isSlashComment = false;
    let isCodeFloorDiv = false;
    if (c === "/" && content[i + 1] === "/") {
      if (lang === "js") isSlashComment = true;
      else if (lang === "code") {
        if (!lineIsJs && wasFloorLhs && isFloorDivRhs(content, i + 2)) isCodeFloorDiv = true;
        else isSlashComment = true;
      }
    }
    const isHashComment =
      c === "#" && (lang === "python" || (lang === "code" && !isJsPrivateIdent(content, i)));

    if (isSlashComment || isHashComment) {
      const eol = lineEnd(content, i);
      if (commentTextHasClose(content, i, lineSpans(content, i, eol))) return true;
      i = eol;
    } else if (isCodeFloorDiv) {
      i += 2;
    } else if (c === "'" && isWordApostrophe(content, i, lang)) {
      i++;
    } else if (
      lang !== "js" &&
      (c === '"' || c === "'") &&
      content[i + 1] === c &&
      content[i + 2] === c
    ) {
      const s = skipTripleQuoted(content, i, c);
      // A live prefix inside an open source token cannot yet tell whether it shields an opener.
      if (live && openExampleAtEnd(content, i, s)) return true;
      i = s.closed ? s.next : i + 1;
    } else if (lang === "python" && c === "`") {
      i = skipBacktickRun(content, i);
    } else if (lang === "python" && (c === '"' || c === "'")) {
      const s = skipLineString(content, i, c);
      if (live && sourceExample && openExampleAtEnd(content, i, s)) return true;
      i = s.closed ? s.next : i + 1;
    } else if (c === "`") {
      const template = codeLine || lineIsJs;
      if (!template && backtickRun(content, i) >= 2) {
        // Prose runs of two or more backticks are Markdown examples.
        i = skipBacktickRun(content, i);
      } else {
        const t = skipJsToken(content, i, scratch);
        // In prose a lone backtick opens a Markdown span, which the outer scan holds instead.
        if (live && template) {
          if (openExampleAtEnd(content, i, t)) return true;
          sourceExample = true;
        }
        i = t?.closed ? t.next : i + 1;
      }
    } else {
      const t = lang !== "python" ? skipJsToken(content, i, scratch) : null;
      if (live && t && c === "/" && containsOpener(content, i, t.next)) {
        if (!t.closed) return true;
        sourceExample = true;
      } else if (live && sourceExample && openExampleAtEnd(content, i, t)) return true;
      if (t) {
        i = t.closed ? t.next : i + 1;
      } else {
        if (lang === "code") {
          if (wasLineStart && startsJsLine(content, i)) lineIsJs = true;
          const op = jsOpLength(content, i);
          if (op > 0) {
            lineIsJs = true;
            i += op;
            continue;
          }
          prevFloorLhs = isFloorDivLhs(c);
        }
        i++;
      }
    }
  }
  return sourceExample;
}
