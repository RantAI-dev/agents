// "Ask agent to edit…": the instruction and the current source go to the house model in an
// incognito chat (so edits never land in the user's recents), the reply's code block becomes the
// new source, and that is saved as the next version. Only a finished, unaltered reply with exactly
// one document of the right kind is saved.

import type { PrismKind, PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { artifactsIn } from "../workspace/artifacts";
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

/** The one code block of a reply, from its first fence to the last that closes it. */
function fencedBlock(reply: string): string | null {
  const lines = reply.replace(/\r\n?/g, "\n").split("\n");
  const first = lines.findIndex((l) => /^ {0,3}`{3,}[\w-]*\s*$/.test(l));
  if (first < 0) return null;
  const fence = /`{3,}/.exec(lines[first] ?? "")?.[0] ?? "```";
  const closing = new RegExp(`^ {0,3}\`{${fence.length},}\\s*$`);
  let depth = 1;
  for (let i = first + 1; i < lines.length; i++) {
    const line = lines[i] ?? "";
    if (closing.test(line)) depth--;
    else if (new RegExp(`^ {0,3}${fence}[\\w-]`).test(line)) depth++;
    if (depth > 0) continue;
    // A second block means the reply is not one document, and nothing says which one to keep.
    const more = lines.slice(i + 1).some((l) => l.trimStart().startsWith("```"));
    return more ? null : lines.slice(first + 1, i).join("\n");
  }
  return null;
}

function isKind(kind: PrismKind, source: string): boolean {
  if (kind === "deck") return parseDeck(source) !== null;
  if (kind === "svg") return /<svg[\s>][\s\S]*(<\/svg>|\/>)\s*$/i.test(source);
  return kind !== "html" || /<[a-z!]/i.test(source);
}

/** The updated document in a reply, or null when the reply is not exactly one of that kind. */
export function extractSource(kind: PrismKind, reply: string): string | null {
  const tags = artifactsIn(reply, { fences: false });
  const [tag] = tags;
  const source = tag
    ? tags.length === 1 && !tag.incomplete && tag.kind === kind
      ? tag.body
      : null
    : fencedBlock(reply);
  return source?.trim() && isKind(kind, source) ? source : null;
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
): Promise<QuickEditResult> {
  try {
    const chat = await api.createChat({ title: `Edit: ${prism.title}`, isIncognito: true });
    let reply = "";
    let echoed = false;
    let withheld: string | null = null;
    const result = await api.sendChatMessageStream(
      chat.id,
      { content: editPrompt(kind, body, instruction) },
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
      version: await saveVersion(api, prism.id, kind, source, {
        ...(expectedBaseVersion !== undefined ? { expectedBaseVersion } : {}),
      }),
    };
  } catch (err) {
    if (err instanceof PrismConflictError) {
      return { kind: "failed", message: "This Prism changed meanwhile. Reload and try again." };
    }
    return { kind: "failed", message: "Couldn't reach the agent. Try again." };
  }
}
