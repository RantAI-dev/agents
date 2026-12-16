// Closing-tag recognition inside an artifact body, by language. Mirrors `artifact_tags/close.rs`
// on the server; both run `tests/fixtures/artifact-tags.json`.

type Scan = "js" | "jsx" | "python" | "json" | "html" | "code" | "heuristic";
type Span = readonly [start: number, end: number];
type Skip = { next: number; closed: boolean };
export type Close = { start: number; end: number };

const OPEN_NAME = "<rantai-artifact";
const CLOSE_NAME = "</rantai-artifact";
const ATTR = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))/g;
const FENCE_LANG = /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/;

function scanOf(name: string, isKind: boolean): Scan | undefined {
  if (/^(?:tsx|jsx)$/.test(name) || (isKind && name === "react")) return "jsx";
  if (/^(?:javascript|js|typescript|ts)$/.test(name) || (!isKind && name === "mjs")) return "js";
  if (name === "python" || name === "py") return "python";
  if (name === "json" || (isKind && /^(?:deck|slides|presentation)$/.test(name))) return "json";
  if (/^(?:html|svg|markdown|md)$/.test(name) || (isKind && name === "document")) return "html";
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

function closeAt(content: string, at: number): number {
  if (content.slice(at, at + CLOSE_NAME.length).toLowerCase() !== CLOSE_NAME) return -1;
  let k = at + CLOSE_NAME.length;
  while (" \t\n\r\f".includes(content[k] ?? "x")) k++;
  return content[k] === ">" ? k + 1 : -1;
}

function openAt(content: string, at: number): boolean {
  if (content.slice(at, at + OPEN_NAME.length).toLowerCase() !== OPEN_NAME) return false;
  const next = content[at + OPEN_NAME.length];
  return next !== undefined && " \t\n\r\f>".includes(next);
}

function hasLaterCloseBeforeOpen(content: string, afterPos: number): boolean {
  let i = afterPos;
  const scratch: Span[] = [];
  while (i < content.length) {
    if (closeAt(content, i) >= 0) return true;
    if (openAt(content, i)) return false;
    const c = content[i] ?? "";
    if ((c === "/" && content[i + 1] === "/") || (c === "#" && !isJsPrivateIdent(content, i))) {
      i += c === "/" ? 2 : 1;
      while (i < content.length && content[i] !== "\n") {
        if (closeAt(content, i) >= 0) return true;
        if (openAt(content, i)) return false;
        i++;
      }
    } else if ((c === '"' || c === "'") && content[i + 1] === c && content[i + 2] === c) {
      const s = skipTripleQuoted(content, i, c);
      i = s.closed ? s.next : i + 1;
    } else {
      const t = skipJsToken(content, i, scratch);
      i = t?.closed ? t.next : i + 1;
    }
  }
  return false;
}

function scanLineComment(content: string, from: number): Close | number {
  let k = from;
  while (k < content.length && content[k] !== "\n") {
    const end = closeAt(content, k);
    if (end >= 0) {
      if (!hasLaterCloseBeforeOpen(content, end)) return { start: k, end };
      k = end;
      continue;
    }
    k++;
  }
  return k;
}

function skipWsAndCommentsFwd(content: string, from: number): number {
  let k = from;
  for (;;) {
    while (content[k] === " " || content[k] === "\t") k++;
    if (content[k] !== "/" || content[k + 1] !== "*") return k;
    const stop = content.indexOf("*/", k + 2);
    if (stop < 0) return k;
    k = stop + 2;
  }
}

const JS_LINE_START_RE =
  /(?:const|let|var|function|export|interface)[ \t]+[A-Za-z_${[]|switch[ \t]*\(|throw[ \t]+[A-Za-z0-9_${(["'`!~+-]|type[ \t]+[A-Za-z_$][A-Za-z0-9_$]*[ \t]*=/y;
const JS_OP_RE = /=>|[=!]==/y;
const FLOOR_DIV_LHS = /[A-Za-z0-9_)\]]/;
const FLOOR_DIV_RHS = /[ \t]*[A-Za-z0-9_(\-+~=]/y;

function isJsPrivateIdent(content: string, at: number): boolean {
  if (at > 0 && content[at - 1] === ".") return true;
  if (!TAG_START.test(content[at + 1] ?? "")) return false;
  let k = at + 2;
  while (k < content.length && IDENT_CHAR.test(content[k] ?? "")) k++;
  k = skipWsAndCommentsFwd(content, k);
  const c = content[k] ?? "";
  return (
    "=;(},):?.[".includes(c) || (content.startsWith("in", k) && ASCII_WS.test(content[k + 2] ?? ""))
  );
}

function skipTripleQuoted(content: string, from: number, quote: string): Skip {
  let i = from + 3;
  const delim = quote.repeat(3);
  while (i < content.length) {
    if (content[i] === "\\") i += 2;
    else if (content.startsWith(delim, i)) return { next: i + 3, closed: true };
    else i++;
  }
  return { next: Math.min(i, content.length), closed: false };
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

function skipLineString(content: string, from: number, quote: string): Skip {
  let i = from + 1;
  while (i < content.length) {
    const c = content[i];
    if (c === "\\") i += 2;
    else if (c === quote || c === "\n") return { next: i + 1, closed: c === quote };
    else i++;
  }
  return { next: Math.min(i, content.length), closed: false };
}

function skipJsNonTemplateToken(content: string, from: number): Skip | null {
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

function skipJsTemplate(content: string, from: number, protectedSpans: Span[]): Skip {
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

function skipJsToken(content: string, from: number, protectedSpans: Span[]): Skip | null {
  return content[from] === "`"
    ? skipJsTemplate(content, from, protectedSpans)
    : skipJsNonTemplateToken(content, from);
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
        const res = scanLineComment(content, i + 2);
        if (typeof res !== "number") return res;
        i = res;
      } else {
        const token = skipJsToken(content, i, protectedSpans);
        if (token) {
          if (token.closed) protectedSpans.push([i, token.next]);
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
        const res = scanLineComment(content, i + 2);
        if (typeof res !== "number") return res;
        i = res;
      } else if (c === "/" && content[i + 1] === "*") {
        const token = skipJsNonTemplateToken(content, i);
        if (token?.closed) protectedSpans.push([i, token.next]);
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

function closeInCode(content: string, from: number, protectedSpans: Span[]): Close | null {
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
        const res = scanLineComment(content, i + 1);
        if (typeof res !== "number") return res;
        i = res;
      }
    } else if (c === "/" && content[i + 1] === "/") {
      FLOOR_DIV_RHS.lastIndex = i + 2;
      if (!lineIsJs && wasFloorLhs && FLOOR_DIV_RHS.test(content)) i += 2;
      else {
        const res = scanLineComment(content, i + 2);
        if (typeof res !== "number") return res;
        i = res;
      }
    } else if ((c === '"' || c === "'") && content[i + 1] === c && content[i + 2] === c) {
      const str = skipTripleQuoted(content, i, c);
      if (str.closed) protectedSpans.push([i, str.next]);
      i = str.next;
    } else {
      const token = skipJsToken(content, i, protectedSpans);
      if (token) {
        if (token.closed) protectedSpans.push([i, token.next]);
        i = token.next;
      } else {
        if (wasLineStart) {
          JS_LINE_START_RE.lastIndex = i;
          if (JS_LINE_START_RE.test(content)) lineIsJs = true;
        }
        JS_OP_RE.lastIndex = i;
        const op = JS_OP_RE.exec(content);
        if (op) {
          lineIsJs = true;
          i += op[0].length;
        } else {
          prevFloorLhs = FLOOR_DIV_LHS.test(c);
          i++;
        }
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
      const res = scanLineComment(content, i + 1);
      if (typeof res !== "number") return res;
      protectedSpans.push([i, res]);
      i = res;
    } else if (c === "'" || c === '"') {
      const str =
        content[i + 1] === c && content[i + 2] === c
          ? skipTripleQuoted(content, i, c)
          : skipLineString(content, i, c);
      if (str.closed) protectedSpans.push([i, str.next]);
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
    } else i++;
  }
  return content.length;
}

function closeInHtml(content: string, from: number, protectedSpans: Span[]): Close | null {
  let i = from;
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
        if (enterScript) i = skipScriptBody(content, i, protectedSpans);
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
    if (end < 0 || protectedSpans.some(([s, e]) => start >= s && start < e)) {
      search = end < 0 ? start + 1 : end;
      continue;
    }
    first ??= { start, end };
    const next = content[end];
    if (next === undefined || !"\"'`\\".includes(next)) return { start, end };
    search = end;
  }
}

export function findClose(content: string, attrs: string, from: number): Close | null {
  const scan = scanFor(attrs, content, from);
  const p: Span[] = [];
  const scanned =
    scan === "js" || scan === "jsx"
      ? closeInJs(content, from, scan === "jsx", p)
      : scan === "python"
        ? closeInPython(content, from, p)
        : scan === "json"
          ? closeInJson(content, from, p)
          : scan === "html"
            ? closeInHtml(content, from, p)
            : scan === "code"
              ? closeInCode(content, from, p)
              : null;
  return scanned ?? closeByHeuristic(content, from, p);
}
