// Chat-native artifacts: `<rantai-artifact id kind title>…</rantai-artifact>` blocks in an
// assistant answer, plus substantial fenced blocks from models that skip the tag. The answer is
// split into Markdown runs and artifact parts so each artifact renders as one inline card.

import type { CodeLanguage, PrismKind } from "@rantai/api-client";
import { startsJsLine, startsTsDecl } from "./artifactCloseLex";
import { nextTag, unfinishedTag } from "./artifactTags";

export interface ParsedArtifact {
  /** Chat-scoped identity: the same slug in a later answer is a new version of the same Prism. */
  slug: string;
  kind: PrismKind;
  title: string;
  body: string;
  /** The closing tag (or fence) has not arrived yet. */
  streaming: boolean;
  /** The answer ended before the closing tag, so the source is cut off. */
  incomplete?: true;
  /** The tag had no id, so a later answer cannot mean this one by it. */
  unnamed?: true;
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
  const name = (value ?? "").trim().toLowerCase();
  return Object.hasOwn(LANGUAGE_ALIASES, name) ? (LANGUAGE_ALIASES[name] ?? null) : null;
}

const JS_MODULE = /^\s*(?:import\s+(?:["'{*]|type\s|[\w$]+\s*(?:,|from\s))|export\s)|\brequire\(/m;
const PYTHON =
  /^\s*(?:import\s+[\w.]+|from\s+[\w.]+\s+import\b|(?:async\s+)?def\s+\w+\()|\bprint\(/m;
const TYPES_ANNOT = /:\s*(?:string|number|boolean)\b/;

function hasTypes(body: string): boolean {
  if (TYPES_ANNOT.test(body)) return true;
  return body.split(/\r?\n/).some((line) => startsTsDecl(line.trimStart(), 0));
}

/** The runtime of a script that names none. Only for old sources: new ones carry their language. */
export function inferLanguage(body: string): CodeLanguage {
  const module = JS_MODULE.test(body);
  if (!module && PYTHON.test(body)) return "python";
  if (hasTypes(body)) return "typescript";
  const jsy =
    body.includes("console.") ||
    body.split(/\r?\n/).some((line) => startsJsLine(line.trimStart(), 0));
  if (module || jsy) return "javascript";
  return "python";
}

const MERMAID =
  /^\s*(?:%%.*\n\s*)*(?:graph|flowchart|sequenceDiagram|classDiagram|stateDiagram|erDiagram|gantt|pie|mindmap|timeline|journey)\b/;

/** Matches the server's `is_deck` / `deck_with_slides`: slide entries must be plain JSON objects. */
function isDeckJson(body: string, requireSlides: boolean): boolean {
  try {
    const deck = JSON.parse(body) as unknown;
    if (typeof deck !== "object" || deck === null || Array.isArray(deck)) return false;
    const record = deck as Record<string, unknown>;
    if (typeof record.title !== "string" || !Array.isArray(record.slides)) return false;
    if (requireSlides && record.slides.length === 0) return false;
    return record.slides.every((s) => typeof s === "object" && s !== null && !Array.isArray(s));
  } catch {
    return false;
  }
}

/** The kind the tag names or, when it names none we have, the one its source plainly is. */
function kindOf(named: string, body: string, language: string | undefined): PrismKind {
  if (Object.hasOwn(KIND_ALIASES, named)) return KIND_ALIASES[named] as PrismKind;
  if (/^\s*<svg[\s>]/i.test(body)) return "svg";
  if (/^\s*(<!doctype html|<html[\s>])/i.test(body)) return "html";
  if (isDeckJson(body, false)) return "deck";
  if (MERMAID.test(body)) return "mermaid";
  if (/^\s*export\s+default\b/m.test(body)) return "react";
  // Never guessed to be a script: a document can be read, and nothing offers to run it.
  return normalizeLanguage(language) ? "code" : "markdown";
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

const FENCE_LINE = /^\s*(`{3,}|~{3,})\s*(.*)$/;

/** Models often wrap the whole body in a fence; a document that merely starts with one keeps it. */
export function unwrapFence(body: string): string {
  const text = body.replace(/\r\n?/g, "\n").replace(/^(?:[ \t]*\n)+|\s+$/g, "");
  const lines = text.split("\n");
  if (!FENCE_LINE.test(lines[0] ?? "")) return text;
  let depth = 0;
  for (let i = 0; i < lines.length; i++) {
    const fence = FENCE_LINE.exec(lines[i] ?? "");
    if (!fence) continue;
    // A fence with an info string opens a block, also inside another; a bare one ends the last.
    depth += i === 0 || fence[2] ? 1 : -1;
    if (depth === 0) return i === lines.length - 1 ? lines.slice(1, -1).join("\n") : text;
  }
  // An opening fence with no close is source, not a wrapper to strip.
  return text;
}

function artifactFromTag(
  rawAttrs: string,
  rawBody: string,
  open: Pick<ParsedArtifact, "streaming" | "incomplete">,
  ordinal: number,
): ParsedArtifact {
  const attrs = parseAttributes(rawAttrs);
  const body = unwrapFence(rawBody);
  const fenceLang = /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/.exec(rawBody)?.[1];
  const named = (attrs.kind ?? attrs.type ?? "").trim().toLowerCase();
  const kind = kindOf(named, body, attrs.language ?? fenceLang);
  const language =
    kind === "code"
      ? (normalizeLanguage(attrs.language) ??
        normalizeLanguage(named) ??
        normalizeLanguage(fenceLang) ??
        inferLanguage(body))
      : null;
  const id = slugify(attrs.id ?? "");
  const title = (attrs.title ?? "").trim() || DEFAULT_TITLES[kind];
  return {
    slug: id || `${kind}-${ordinal + 1}`,
    kind,
    title,
    body,
    ...open,
    ...(id ? {} : { unnamed: true }),
    origin: "tag",
    language,
  };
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
  const text = live ? content.slice(0, content.length - unfinishedTag(content)) : content;
  const parts: MessagePart[] = [];
  let ordinal = 0;
  let pos = 0;
  for (let tag = nextTag(text, 0); tag; tag = nextTag(text, pos)) {
    pushMarkdown(parts, text.slice(pos, tag.start));
    const open = tag.closed
      ? { streaming: false }
      : live
        ? { streaming: true }
        : { streaming: false, incomplete: true as const };
    const artifact = artifactFromTag(tag.attrs, tag.body, open, ordinal);
    // An empty closed tag keeps its place in the count, as on the server, but is no card.
    if (!(tag.closed && artifact.body.trim() === "")) {
      parts.push({ type: "artifact", artifact, ordinal });
    }
    ordinal++;
    pos = tag.end;
  }
  if (ordinal === 0 && fences) return splitFences(text, live);
  pushMarkdown(parts, text.slice(pos));
  return parts;
}

const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})[ \t]*([\w+-]*)[^\n]*$/;
const SCRIPT_LINES = 15;
const MAKES_PLOT = /\b(savefig|plt\.show)\(/;
const SHORT_SCRIPT_LINES = 5;
const PY_OUTPUT = /\bprint\(|\.to_csv\(|\bopen\([^)]*["'][wa]["']/;
const JS_OUTPUT = /\bconsole\.\w+\(|\bwriteFile(Sync)?\(/;
/** Page code shown for someone's own site; the sandbox has no DOM to run it against. */
const BROWSER_CODE = /\b(document|window)\./;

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
  if (["tsx", "jsx", "react"].includes(l) && /export\s+default\b/.test(text)) {
    return { kind: "react", language: null };
  }
  if (l === "json" && isDeckJson(text, true)) return { kind: "deck", language: null };
  const lines = text.split("\n").length;
  if (["markdown", "md"].includes(l)) {
    return lines >= SCRIPT_LINES && /^#{1,3} \S/m.test(text)
      ? { kind: "markdown", language: null }
      : null;
  }
  const language = normalizeLanguage(l);
  const substantial = lines >= SCRIPT_LINES;
  // A short script still earns a card when running it shows something.
  const shortScript = lines >= SHORT_SCRIPT_LINES;
  if (language === "python") {
    const shows = MAKES_PLOT.test(text) || (shortScript && PY_OUTPUT.test(text));
    return substantial || shows ? { kind: "code", language } : null;
  }
  if (language && (substantial || shortScript) && JS_OUTPUT.test(text)) {
    return BROWSER_CODE.test(text) ? null : { kind: "code", language };
  }
  return null;
}

function fenceTitle(kind: PrismKind, language: CodeLanguage | null, body: string): string {
  const htmlTitle = /<title>([^<]{1,80})<\/title>/i.exec(body)?.[1]?.trim();
  if (kind === "markdown") {
    const heading = /^#{1,3} (.{1,80})$/m.exec(body)?.[1]?.trim();
    if (heading) return heading;
  }
  return htmlTitle || (language ? `${LANGUAGE_NAMES[language]} Script` : DEFAULT_TITLES[kind]);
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
        title: fenceTitle(match.kind, match.language, source),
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
