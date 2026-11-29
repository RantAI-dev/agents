// Chat-native artifacts: `<rantai-artifact id kind title>…</rantai-artifact>` blocks in an
// assistant answer, plus substantial fenced blocks from models that skip the tag. The answer is
// split into Markdown runs and artifact parts so each artifact renders as one inline card.

import type { CodeLanguage, PrismKind } from "@rantai/api-client";

export interface ParsedArtifact {
  /** Chat-scoped identity: the same slug in a later answer is a new version of the same Prism. */
  slug: string;
  kind: PrismKind;
  title: string;
  body: string;
  /** The closing tag (or fence) has not arrived yet. */
  streaming: boolean;
  origin: "tag" | "fence";
  /** Runtime for `code` artifacts; null for every other kind. */
  language: CodeLanguage | null;
}

export type MessagePart =
  | { type: "markdown"; text: string }
  | { type: "artifact"; artifact: ParsedArtifact; ordinal: number };

export interface SplitOptions {
  /** The message is still streaming: hide a half-typed tag instead of showing it as text. */
  live?: boolean;
  /** Turn substantial raw fences into cards when the answer has no artifact tags. */
  fences?: boolean;
}

const OPEN_TAG = "<rantai-artifact";
const CLOSE_TAG = "</rantai-artifact>";
const ATTR = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))/g;

const KIND_ALIASES: Record<string, PrismKind> = {
  react: "react",
  tsx: "react",
  jsx: "react",
  html: "html",
  svg: "svg",
  mermaid: "mermaid",
  deck: "deck",
  slides: "deck",
  presentation: "deck",
  markdown: "markdown",
  md: "markdown",
  document: "markdown",
  code: "code",
  python: "code",
  py: "code",
  javascript: "code",
  js: "code",
  typescript: "code",
  ts: "code",
};

const LANGUAGE_ALIASES: Record<string, CodeLanguage> = {
  python: "python",
  py: "python",
  javascript: "javascript",
  js: "javascript",
  mjs: "javascript",
  typescript: "typescript",
  ts: "typescript",
};

export const DEFAULT_TITLES: Record<PrismKind, string> = {
  react: "React App",
  html: "HTML Page",
  svg: "SVG Graphic",
  mermaid: "Mermaid Diagram",
  deck: "Slide Deck",
  markdown: "Document",
  code: "Code",
};

const LANGUAGE_NAMES: Record<CodeLanguage, string> = {
  python: "Python",
  javascript: "JavaScript",
  typescript: "TypeScript",
};

/** The card's second line, e.g. "Interactive React App" or "Python · Runnable". */
export function artifactSubtitle(kind: PrismKind, language: CodeLanguage | null): string {
  switch (kind) {
    case "react":
      return "Interactive React App";
    case "html":
      return "Interactive HTML Page";
    case "svg":
      return "SVG Graphic";
    case "mermaid":
      return "Mermaid Diagram";
    case "deck":
      return "Slide Deck";
    case "markdown":
      return "Document";
    case "code":
      return `${LANGUAGE_NAMES[language ?? "python"]} · Runnable`;
  }
}

export function languageName(language: CodeLanguage): string {
  return LANGUAGE_NAMES[language];
}

export function normalizeLanguage(value: string | undefined): CodeLanguage | null {
  return LANGUAGE_ALIASES[(value ?? "").trim().toLowerCase()] ?? null;
}

/** Mirrors the server's guess when neither the tag nor the entry file names a runtime. */
export function inferLanguage(body: string): CodeLanguage {
  const src = body.trimStart();
  if (/^\s*(import|from)\s+[\w.]+|^\s*def\s+\w+\(|\bprint\(/m.test(src)) return "python";
  if (/:\s*(string|number|boolean)\b|\binterface\s+\w+/.test(src)) return "typescript";
  if (/console\.log\(|^\s*(const|let|function)\s/m.test(src)) return "javascript";
  return "python";
}

function decodeEntities(text: string): string {
  return text
    .replaceAll("&quot;", '"')
    .replaceAll("&#39;", "'")
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&amp;", "&");
}

export function parseAttributes(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const m of raw.matchAll(ATTR)) {
    const name = (m[1] ?? "").toLowerCase();
    out[name] = decodeEntities(m[2] ?? m[3] ?? m[4] ?? "");
  }
  return out;
}

export function slugify(value: string): string {
  return value
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

/** Models often wrap the tag body in a fence; the Prism stores the source without it. */
export function unwrapFence(body: string): string {
  const lines = body.replace(/\r\n?/g, "\n").split("\n");
  while (lines.length > 0 && (lines[0] ?? "").trim() === "") lines.shift();
  const open = /^\s*(`{3,}|~{3,})[^\n]*$/.exec(lines[0] ?? "");
  if (open) {
    lines.shift();
    const marker = open[1] ?? "```";
    let end = lines.length - 1;
    while (end >= 0 && (lines[end] ?? "").trim() === "") end--;
    if (end >= 0 && (lines[end] ?? "").trim().startsWith(marker)) lines.splice(end);
  }
  return lines.join("\n").replace(/\s+$/, "");
}

/** Length of the longest suffix of `text` that is a proper prefix of `token`. */
function partialSuffix(text: string, token: string): number {
  for (let n = Math.min(token.length - 1, text.length); n > 0; n--) {
    if (token.startsWith(text.slice(text.length - n))) return n;
  }
  return 0;
}

function artifactFromTag(
  attrs: Record<string, string>,
  rawBody: string,
  streaming: boolean,
  ordinal: number,
): ParsedArtifact {
  const kindAttr = (attrs.kind ?? attrs.type ?? "").trim().toLowerCase();
  const kind = KIND_ALIASES[kindAttr] ?? "code";
  const body = unwrapFence(rawBody);
  const fenceLang = /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/.exec(rawBody)?.[1];
  const language =
    kind === "code"
      ? (normalizeLanguage(attrs.language) ??
        normalizeLanguage(kindAttr) ??
        normalizeLanguage(fenceLang) ??
        inferLanguage(body))
      : null;
  const slug = slugify(attrs.id ?? "") || `${kind}-${ordinal + 1}`;
  const title = (attrs.title ?? "").trim() || DEFAULT_TITLES[kind];
  return { slug, kind, title, body, streaming, origin: "tag", language };
}

function pushMarkdown(parts: MessagePart[], text: string) {
  if (text.trim() === "") return;
  const last = parts[parts.length - 1];
  if (last?.type === "markdown") last.text += text;
  else parts.push({ type: "markdown", text });
}

/** Splits an answer into Markdown and artifact parts, in order. */
export function splitArtifacts(content: string, options: SplitOptions = {}): MessagePart[] {
  const { live = false, fences = true } = options;
  const parts: MessagePart[] = [];
  let ordinal = 0;
  let pos = 0;
  const lower = content.toLowerCase();
  while (pos < content.length) {
    const open = lower.indexOf(OPEN_TAG, pos);
    if (open < 0) {
      let rest = content.slice(pos);
      if (live) rest = rest.slice(0, rest.length - partialSuffix(rest, OPEN_TAG));
      pushMarkdown(parts, rest);
      break;
    }
    pushMarkdown(parts, content.slice(pos, open));
    const tagEnd = content.indexOf(">", open + OPEN_TAG.length);
    if (tagEnd < 0) {
      // The opening tag itself is still arriving: show a placeholder card, never the raw text.
      const attrs = parseAttributes(content.slice(open + OPEN_TAG.length));
      parts.push({
        type: "artifact",
        artifact: artifactFromTag(attrs, "", true, ordinal),
        ordinal,
      });
      ordinal++;
      break;
    }
    const attrs = parseAttributes(content.slice(open + OPEN_TAG.length, tagEnd));
    const close = lower.indexOf(CLOSE_TAG, tagEnd + 1);
    let raw = content.slice(tagEnd + 1, close < 0 ? content.length : close);
    if (close < 0) raw = raw.slice(0, raw.length - partialSuffix(raw, CLOSE_TAG));
    parts.push({
      type: "artifact",
      artifact: artifactFromTag(attrs, raw, close < 0, ordinal),
      ordinal,
    });
    ordinal++;
    if (close < 0) break;
    pos = close + CLOSE_TAG.length;
  }
  if (ordinal === 0 && fences) {
    return splitFences(
      live ? content.slice(0, content.length - partialSuffix(content, OPEN_TAG)) : content,
      live,
    );
  }
  return parts;
}

const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})[ \t]*([\w+-]*)[^\n]*$/;
const PY_PLOTTING = /\b(matplotlib|pyplot|plt\.|PIL|savefig|numpy)\b/;

/** Which fenced blocks are substantial enough to be an artifact rather than a snippet. */
export function fenceArtifactKind(
  lang: string,
  body: string,
): { kind: PrismKind; language: CodeLanguage | null } | null {
  const l = lang.toLowerCase();
  const text = body.trim();
  if (!text) return null;
  if (l === "mermaid") return { kind: "mermaid", language: null };
  if (l === "svg" || ((l === "xml" || l === "html") && /^<svg[\s>]/i.test(text))) {
    return { kind: "svg", language: null };
  }
  if (l === "html" && /<!doctype html|<html[\s>]|<body[\s>]/i.test(text)) {
    return { kind: "html", language: null };
  }
  if (["tsx", "jsx", "react"].includes(l) && /export\s+default|function\s+App\b/.test(text)) {
    return { kind: "react", language: null };
  }
  if ((l === "python" || l === "py") && (text.split("\n").length >= 15 || PY_PLOTTING.test(text))) {
    return { kind: "code", language: "python" };
  }
  return null;
}

function fenceTitle(kind: PrismKind, body: string): string {
  const htmlTitle = /<title>([^<]{1,80})<\/title>/i.exec(body)?.[1]?.trim();
  return htmlTitle || (kind === "code" ? "Python Script" : DEFAULT_TITLES[kind]);
}

function splitFences(content: string, live: boolean): MessagePart[] {
  const lines = content.replace(/\r\n?/g, "\n").split("\n");
  const parts: MessagePart[] = [];
  let text: string[] = [];
  let ordinal = 0;
  let i = 0;
  while (i < lines.length) {
    const open = FENCE_OPEN.exec(lines[i] ?? "");
    if (!open) {
      text.push(lines[i++] ?? "");
      continue;
    }
    const marker = open[1] ?? "```";
    const body: string[] = [];
    let j = i + 1;
    while (j < lines.length && !(lines[j] ?? "").trim().startsWith(marker))
      body.push(lines[j++] ?? "");
    const closed = j < lines.length;
    const match = fenceArtifactKind(open[2] ?? "", body.join("\n"));
    if (!match || (!closed && !live)) {
      text.push(...lines.slice(i, closed ? j + 1 : j));
      i = closed ? j + 1 : j;
      continue;
    }
    pushMarkdown(parts, `${text.join("\n")}\n`);
    text = [];
    const source = body.join("\n").replace(/\s+$/, "");
    parts.push({
      type: "artifact",
      ordinal,
      artifact: {
        slug: `fence-${match.kind}-${ordinal + 1}`,
        kind: match.kind,
        title: fenceTitle(match.kind, source),
        body: source,
        streaming: !closed,
        origin: "fence",
        language: match.language,
      },
    });
    ordinal++;
    i = closed ? j + 1 : j;
  }
  pushMarkdown(parts, text.join("\n"));
  return parts;
}

/** Only the artifacts, in order. */
export function artifactsIn(content: string, options: SplitOptions = {}): ParsedArtifact[] {
  return splitArtifacts(content, options).flatMap((p) =>
    p.type === "artifact" ? [p.artifact] : [],
  );
}

/** The answer's prose with every artifact removed (for "Open in Prism" fence detection). */
export function proseOf(parts: readonly MessagePart[]): string {
  return parts.map((p) => (p.type === "markdown" ? p.text : "\n")).join("");
}
