// "Ask agent to edit…": the instruction and the current source go to the house model in an
// incognito chat (so edits never land in the user's recents), the reply's code block becomes the
// new source, and that is saved as the next version. Nothing is saved if the reply has no source.

import type { PrismKind, PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { PrismConflictError, saveVersion } from "./prismModel";

const FENCE_LANG: Record<PrismKind, string> = {
  html: "html",
  svg: "svg",
  markdown: "markdown",
  mermaid: "mermaid",
  react: "tsx",
  code: "",
  deck: "json",
};

export function editPrompt(kind: PrismKind, body: string, instruction: string): string {
  const lang = FENCE_LANG[kind];
  return [
    `Edit this ${kind} document. Instruction: ${instruction.trim()}`,
    "Reply with the complete updated document in one fenced code block and nothing else.",
    `\`\`\`${lang}`,
    body,
    "```",
  ].join("\n");
}

/** The first fenced block's contents, or the whole reply when the model skipped the fence. */
export function extractSource(reply: string): string | null {
  const fenced = /```[\w-]*\n([\s\S]*?)```/.exec(reply);
  const text = (fenced?.[1] ?? reply).replace(/\n$/, "");
  return text.trim() ? text : null;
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
    let failed = false;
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
        if (event.type === "failed") failed = true;
      },
      signal,
    );
    if (failed || result.outcome === "failed") {
      return { kind: "failed", message: "The agent couldn't finish that edit." };
    }
    const source = extractSource(reply);
    if (source === null) return { kind: "failed", message: "The agent didn't return a document." };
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
