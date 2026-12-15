// "Ask agent to edit…": the instruction and the current source go to the house model in an
// incognito chat (so edits never land in the user's recents), the reply's code block becomes the
// new source, and that is saved as the next version. Only a finished, unaltered reply with exactly
// one document of the right kind is saved.

import type { PrismKind, PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { artifactsIn, normalizeLanguage } from "../workspace/artifacts";
import { PrismConflictError, parseDeck, saveVersion } from "./prismModel";

const FENCE_LANG: Record<PrismKind, string> = {
  html: "html",
  svg: "svg",
  markdown: "markdown",
  mermaid: "mermaid",
  react: "tsx",
  code: "",
  deck: "json",
};

/** A fence longer than any in the document, so that its own code blocks cannot end it. */
function fenceFor(body: string): string {
  const longest = Math.max(2, ...[...body.matchAll(/`{3,}/g)].map((m) => m[0].length));
  return "`".repeat(longest + 1);
}

export function editPrompt(kind: PrismKind, body: string, instruction: string): string {
  const fence = fenceFor(body);
  return [
    `Edit this ${kind} document. Instruction: ${instruction.trim()}`,
    `Reply with the complete updated document in one code block that opens and closes with ${fence}, and nothing else. Change only what the instruction asks for. If you cannot do it, say why in one sentence without a code block.`,
    `${fence}${FENCE_LANG[kind]}`,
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
  }
}

/** The fence's language, when it names one, must not name another kind. */
function langFits(kind: PrismKind, lang: string): boolean {
  const named = LANG_KIND[lang];
  if (named === undefined) return kind === "code" || lang === "" || !normalizeLanguage(lang);
  // An SVG is often fenced as html, and a deck is JSON that a code Prism may also hold.
  return (
    named === kind || (kind === "svg" && named === "html") || (kind === "code" && named === "deck")
  );
}

/** The updated document in a reply, or null when the reply is not exactly one of that kind. */
export function extractSource(kind: PrismKind, reply: string): string | null {
  const tags = artifactsIn(reply, { fences: false });
  const [tag] = tags;
  const block: Block | null = tag
    ? tags.length === 1 && !tag.incomplete && tag.kind === kind
      ? { body: tag.body, lang: "" }
      : null
    : fencedBlock(reply);
  if (!block?.body.trim() || !langFits(kind, block.lang)) return null;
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
): Promise<QuickEditResult> {
  try {
    const chat = await api.createChat({ title: `Edit: ${prism.title}`, isIncognito: true });
    let reply = "";
    let echoed = false;
    let withheld: string | null = null;
    const result = await api.sendChatMessageStream(
      chat.id,
      { content: editPrompt(kind, body, instruction), ...(model ? { model } : {}) },
      (event) => {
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
    if (withheld) return { kind: "failed", message: `${withheld} Nothing was saved.` };
    if (result.outcome !== "done") {
      return {
        kind: "failed",
        message: "The agent couldn't finish that edit. Nothing was saved.",
      };
    }
    const source = extractSource(kind, reply);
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
    return {
      kind: "saved",
      version: await saveVersion(api, prism.id, source, {
        ...(expectedBaseVersion !== undefined ? { expectedBaseVersion } : {}),
        byAi: true,
      }),
    };
  } catch (err) {
    if (err instanceof PrismConflictError) {
      return { kind: "failed", message: "This Prism changed meanwhile. Reload and try again." };
    }
    return { kind: "failed", message: "Couldn't reach the agent. Try again." };
  }
}
