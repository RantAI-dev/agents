// "Ask agent to edit…": the instruction and the current source go to the house model in an
// incognito chat (so edits never land in the user's recents), the reply's code block becomes the
// new source, and that is saved as the next version. Only a finished, unaltered reply with exactly
// one document of the right kind is saved.

import {
  ApiRequestError,
  type CodeLanguage,
  type CreatePrismVersionRequest,
  type PrismKind,
  type PrismVersionDto,
  type RantaiApi,
} from "@rantai/api-client";
import { type TagSpan, findTagSpans } from "../workspace/artifactTags";
import {
  artifactsIn,
  normalizeLanguage,
  parseAttributes,
  unwrapFence,
} from "../workspace/artifacts";
import { checkNow, savedScene } from "./motion/engine";
import { PrismConflictError, parseDeck } from "./prismModel";

const FENCE_LANG: Record<PrismKind, string> = {
  html: "html",
  svg: "svg",
  markdown: "markdown",
  mermaid: "mermaid",
  react: "tsx",
  code: "",
  deck: "json",
  motion: "json",
};

/** A fence longer than any in the document, so that its own code blocks cannot end it. */
function fenceFor(body: string): string {
  const longest = Math.max(2, ...[...body.matchAll(/`{3,}/g)].map((m) => m[0].length));
  return "`".repeat(longest + 1);
}

export function editPrompt(
  kind: PrismKind,
  body: string,
  instruction: string,
  language?: CodeLanguage | null,
): string {
  const fence = fenceFor(body);
  const lang = kind === "code" && language ? language : FENCE_LANG[kind];
  return [
    `Edit this ${kind} document. Instruction: ${instruction.trim()}`,
    `Reply with the complete updated document in one code block that opens and closes with ${fence}, and nothing else. Change only what the instruction asks for. If you cannot do it, say why in one sentence without a code block.`,
    `${fence}${lang}`,
    body,
    fence,
  ].join("\n");
}

interface Block {
  body: string;
  /** The language the fence names, lower-cased; empty when it names none. */
  lang: string;
}

/** The one code block of a reply, from its first fence to the last that closes it. */
function fencedBlock(reply: string): Block | null {
  const lines = reply.replace(/\r\n?/g, "\n").split("\n");
  const first = lines.findIndex((l) => /^ {0,3}`{3,}[\w-]*\s*$/.test(l));
  if (first < 0) return null;
  const open = /(`{3,})([\w-]*)/.exec(lines[first] ?? "");
  const fence = open?.[1] ?? "```";
  const closing = new RegExp(`^ {0,3}\`{${fence.length},}\\s*$`);
  let depth = 1;
  for (let i = first + 1; i < lines.length; i++) {
    const line = lines[i] ?? "";
    if (closing.test(line)) depth--;
    else if (new RegExp(`^ {0,3}${fence}[\\w-]`).test(line)) depth++;
    if (depth > 0) continue;
    // A second block means the reply is not one document, and nothing says which one to keep.
    const more = lines.slice(i + 1).some((l) => l.trimStart().startsWith("```"));
    if (more) return null;
    return { body: lines.slice(first + 1, i).join("\n"), lang: (open?.[2] ?? "").toLowerCase() };
  }
  return null;
}

/** Fence languages that name some other kind than the one being edited. */
const LANG_KIND: Record<string, PrismKind> = {
  html: "html",
  svg: "svg",
  markdown: "markdown",
  md: "markdown",
  mermaid: "mermaid",
  tsx: "react",
  jsx: "react",
  react: "react",
  json: "deck",
};

const MERMAID_START =
  /^(graph|flowchart|sequenceDiagram|classDiagram|stateDiagram(-v2)?|erDiagram|journey|gantt|pie|quadrantChart|requirementDiagram|gitGraph|mindmap|timeline|sankey(-beta)?|xychart(-beta)?|block(-beta)?|packet(-beta)?|architecture(-beta)?|kanban|radar(-beta)?|C4(Context|Container|Component|Dynamic|Deployment))\b/;

/** The first line of a diagram that is not front matter, a directive or a comment. */
function mermaidHead(source: string): string {
  const text = source.trim().replace(/^---\n[\s\S]*?\n---\n/, "");
  const lines = text.split("\n").map((l) => l.trim());
  return lines.find((l) => l !== "" && !l.startsWith("%%")) ?? "";
}

const WHOLE_PAGE = /^\s*(<!doctype html|<html[\s>])/i;
const PROSE_FENCE_LANGS = new Set(["text", "txt", "plain", "plaintext", "prose"]);
const JS_ONLY_SYNTAX =
  /^\s*(?:const|let|var|(?:async\s+)?function|export\s+(?:default|const|let|function|class|type|interface)|interface|type)\s+\w+|\bconsole\.\w+\(|=>\s*\{/m;
const TS_ONLY_SYNTAX =
  /:\s*(?:string|number|boolean|unknown|void|never)\b|^\s*(?:export\s+)?(?:interface|type)\s+\w+/m;
const PY_ONLY_SYNTAX =
  /^\s*(?:(?:async\s+)?def\s+\w+\s*\(|from\s+[\w.]+\s+import\b|elif\b)|\bprint\(/m;
const CODE_EVIDENCE =
  /(?:^\s*(?:import\s|from\s+\S+\s+import\b|export\s|(?:async\s+)?def\s+\w+\s*\(|class\s+\w+|(?:async\s+)?function\s+\w*\s*\(|(?:const|let|var)\s+\w+|interface\s+\w+|type\s+\w+\s*=|if\s*\(|if\s+.+:|for\s*\(|for\s+\w+\s+in\b|while\s*\(|while\s+.+:|try\s*[:{]|return\b|#|\/\/|\/\*)|=>|\b(?:console|Math|JSON|Object|Array|Promise)\.\w+\(|\b\w+\s*\([^)\n]*\)\s*(?:;|$|:)|\b[a-zA-Z_$][\w$]*\s*=\s*[^=\n])/m;

/** Positive runtime detection from existing code; returns null when the source is ambiguous. */
function detectExistingCodeLanguage(body: string): CodeLanguage | null {
  const py = PY_ONLY_SYNTAX.test(body);
  const js = JS_ONLY_SYNTAX.test(body);
  if (py && !js) return "python";
  if (TS_ONLY_SYNTAX.test(body)) return "typescript";
  if (js && !py) return "javascript";
  return null;
}

/** Positive evidence that an unlabelled block is runnable script content matching `language`. */
function looksLikeCode(source: string, language?: CodeLanguage | null): boolean {
  if (!CODE_EVIDENCE.test(source)) return false;
  if (language === "python" && JS_ONLY_SYNTAX.test(source) && !PY_ONLY_SYNTAX.test(source)) {
    return false;
  }
  if (
    (language === "javascript" || language === "typescript") &&
    PY_ONLY_SYNTAX.test(source) &&
    !JS_ONLY_SYNTAX.test(source)
  ) {
    return false;
  }
  return true;
}

function isKind(kind: PrismKind, source: string): boolean {
  switch (kind) {
    case "deck":
      return parseDeck(source) !== null;
    case "svg":
      return /^\s*(<\?xml[^>]*>\s*)?<svg[\s>][\s\S]*(<\/svg>|\/>)\s*$/i.test(source);
    case "html":
      // A page, or at least one element that opens and closes; a stray "<" is not markup.
      return WHOLE_PAGE.test(source) || /<([a-z][\w-]*)[\s>][\s\S]*<\/\1\s*>/i.test(source);
    case "react":
      return /\bexport\s+default\b/.test(source);
    case "mermaid":
      return MERMAID_START.test(mermaidHead(source));
    case "markdown":
      return !WHOLE_PAGE.test(source);
    case "code":
      return !WHOLE_PAGE.test(source) && !/^\s*<svg[\s>]/i.test(source);
    case "motion":
      // Before the engine loads, the shape is enough to recognize a film: saving re-validates it.
      return checkNow(source)?.ok ?? savedScene(source) !== null;
  }
}

/** The fence's language, when it names one, must not name another kind or conflicting code runtime. */
function langFits(kind: PrismKind, lang: string, language?: CodeLanguage | null): boolean {
  if (kind === "code") {
    if (lang === "") return true;
    if (PROSE_FENCE_LANGS.has(lang)) return false;
    const named = LANG_KIND[lang];
    if (named !== undefined) return !language && named === "deck";
    const codeLang = normalizeLanguage(lang);
    if (language) return codeLang === language;
    return true;
  }
  const named = LANG_KIND[lang];
  if (named === undefined) return lang === "" || !normalizeLanguage(lang);
  // An SVG is often fenced as html.
  return named === kind || (kind === "svg" && named === "html");
}

const LANG_FROM_EXT: Record<string, CodeLanguage> = {
  py: "python",
  js: "javascript",
  mjs: "javascript",
  ts: "typescript",
};

function languageFromEntryFile(entryFile?: string | null): CodeLanguage | null {
  const ext = (entryFile ?? "").split(".").pop()?.toLowerCase() ?? "";
  return LANG_FROM_EXT[ext] ?? null;
}

/** Explicit languages declared on a parsed `<rantai-artifact>` span or its inner code fence. */
function declaredTagLanguages(span: TagSpan): {
  attrLang: CodeLanguage | null;
  innerFenceLang: string | null;
} {
  const attrs = parseAttributes(span.attrs);
  const named = (attrs.kind ?? attrs.type ?? "").trim().toLowerCase();
  const attrLang = normalizeLanguage(attrs.language) ?? normalizeLanguage(named);
  const rawBody = span.body.replace(/\r\n?/g, "\n").replace(/^(?:[ \t]*\n)+|\s+$/g, "");
  const firstLine = rawBody.split("\n", 1)[0] ?? "";
  const innerFenceLang =
    /^\s*(?:`{3,}|~{3,})\s*([\w+-]+)/.exec(firstLine)?.[1]?.toLowerCase() ?? null;
  return { attrLang, innerFenceLang };
}

function modelOf(value: unknown): string | null {
  if (typeof value !== "object" || value === null || !("model" in value)) return null;
  const m = (value as { model?: unknown }).model;
  return typeof m === "string" && m.trim() ? m.trim() : null;
}

/** The updated document in a reply, or null when the reply is not exactly one of that kind. */
export function extractSource(
  kind: PrismKind,
  reply: string,
  language?: CodeLanguage | null,
): string | null {
  const tags = artifactsIn(reply, { fences: false });
  const [tag] = tags;
  if (tag) {
    if (tags.length !== 1 || tag.incomplete || tag.kind !== kind || !tag.body.trim()) return null;
    if (kind === "code") {
      const spans = findTagSpans(reply).filter((s) => !(s.closed && !unwrapFence(s.body).trim()));
      const [span] = spans;
      if (!span || spans.length !== 1) return null;
      const { attrLang, innerFenceLang } = declaredTagLanguages(span);
      if (language && attrLang && attrLang !== language) return null;
      if (innerFenceLang && !langFits("code", innerFenceLang, language ?? attrLang)) return null;
      const declared = attrLang ?? (innerFenceLang ? normalizeLanguage(innerFenceLang) : null);
      if (!looksLikeCode(tag.body, language ?? declared)) return null;
    }
    return isKind(kind, tag.body) ? tag.body : null;
  }
  const block = fencedBlock(reply);
  if (!block?.body.trim() || !langFits(kind, block.lang, language)) return null;
  const fenceLang = block.lang ? normalizeLanguage(block.lang) : null;
  if (kind === "code" && !looksLikeCode(block.body, language ?? fenceLang)) return null;
  return isKind(kind, block.body) ? block.body : null;
}

export type QuickEditResult =
  | { kind: "saved"; version: PrismVersionDto }
  | { kind: "unchanged" }
  | { kind: "failed"; message: string };

export async function askAgentToEdit(
  api: RantaiApi,
  prism: { id: string; title: string },
  kind: PrismKind,
  body: string,
  instruction: string,
  signal?: AbortSignal,
  /** The latest version the editor saw; a newer save meanwhile fails the edit with 409. */
  expectedBaseVersion?: number,
  /** The model that wrote the version being edited; the edit asks for the same one. */
  model?: string | null,
  /** Existing runtime language for `code` Prisms, so replies in another runtime are rejected. */
  language?: CodeLanguage | null,
  /** Stored entry file (e.g. `main.py`) used when `language` is absent. */
  entryFile?: string | null,
): Promise<QuickEditResult> {
  const effectiveLanguage =
    kind === "code"
      ? (language ?? languageFromEntryFile(entryFile) ?? detectExistingCodeLanguage(body))
      : null;
  try {
    const chat = await api.createChat({ title: `Edit: ${prism.title}`, isIncognito: true });
    let reply = "";
    let echoed = false;
    let withheld: string | null = null;
    let resolvedModel: string | null = null;
    const result = await api.sendChatMessageStream(
      chat.id,
      {
        content: editPrompt(kind, body, instruction, effectiveLanguage),
        ...(model ? { model } : {}),
      },
      (event) => {
        const eventModel = modelOf(event);
        if (eventModel) resolvedModel = eventModel;
        if (event.type === "delta") {
          // The run's first delta is the server's persisted copy of the user turn.
          if (!echoed) {
            echoed = true;
            return;
          }
          reply += event.text;
        }
        if (event.type === "retract") withheld = "A safety check withdrew that edit.";
        // The masked text would replace what the document says, so the rest is no use either.
        if (event.type === "redact") withheld ??= "A privacy rule masked part of that edit.";
      },
      signal,
    );
    resolvedModel ??= modelOf(result);
    if (withheld) return { kind: "failed", message: `${withheld} Nothing was saved.` };
    if (result.outcome !== "done") {
      return {
        kind: "failed",
        message: "The agent couldn't finish that edit. Nothing was saved.",
      };
    }
    const source = extractSource(kind, reply, effectiveLanguage);
    if (source === null) {
      const said = reply.trim();
      // Often the agent asks something back; that answer is worth more than "no document".
      const short = said !== "" && said.length <= 300 && !said.includes("```");
      return {
        kind: "failed",
        message: short ? said : "The agent didn't return a whole document. Nothing was saved.",
      };
    }
    if (source === body) return { kind: "unchanged" };
    const savedModel = resolvedModel ?? (model?.trim() || null);
    const versionBody: CreatePrismVersionRequest & { model?: string | null } = {
      bodyContent: source,
      ...(expectedBaseVersion !== undefined ? { expectedBaseVersion } : {}),
      origin: "ai" as const,
      ...(savedModel ? { model: savedModel } : {}),
    };
    return { kind: "saved", version: await api.createPrismVersion(prism.id, versionBody) };
  } catch (err) {
    if (
      err instanceof PrismConflictError ||
      (err instanceof ApiRequestError && err.status === 409 && expectedBaseVersion !== undefined)
    ) {
      return { kind: "failed", message: "This Prism changed meanwhile. Reload and try again." };
    }
    return { kind: "failed", message: "Couldn't reach the agent. Try again." };
  }
}
