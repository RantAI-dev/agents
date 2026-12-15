import { ApiRequestError } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export type PrismBlockKind = "html" | "svg" | "mermaid";

export interface PrismBlock {
  kind: PrismBlockKind;
  body: string;
}

const FENCE = /^(`{3,}|~{3,})[ \t]*(html|svg|mermaid)\b[^\n]*\n([\s\S]*?)\n\1[ \t]*$/im;

/** The first fenced `html`, `svg` or `mermaid` block in an answer, if any. */
export function findPrismBlock(markdown: string): PrismBlock | null {
  const match = FENCE.exec(markdown);
  if (!match) return null;
  const kind = (match[2] ?? "").toLowerCase() as PrismBlockKind;
  const body = match[3] ?? "";
  return body.trim() ? { kind, body: body.endsWith("\n") ? body : `${body}\n` } : null;
}

const KIND_NAMES: Record<PrismBlockKind, string> = {
  html: "HTML page",
  svg: "SVG graphic",
  mermaid: "Mermaid diagram",
};

/**
 * Where a prose block sits among the answer's saved occurrences. Cards count from 0, and only the
 * first prose block is offered, so it takes a slot no card can reach.
 */
export const PROSE_BLOCK_ORDINAL = 1000;

export interface OpenedBlock {
  prismId: string;
  version: number;
}

/**
 * Saves the block as the answer's occurrence. The server keeps that row, so pressing again (after
 * a reload, or on another device) opens the same Prism instead of making a new one.
 */
async function saveBlock(
  api: RantaiApi,
  chatId: string,
  messageId: string,
  block: PrismBlock,
  chatTitle?: string | null,
): Promise<OpenedBlock> {
  const title = chatTitle?.trim() || `${KIND_NAMES[block.kind]} from chat`;
  try {
    const saved = await api.saveChatPrism(chatId, {
      messageId,
      ordinal: PROSE_BLOCK_ORDINAL,
      fence: { kind: block.kind, language: null, title, body: block.body },
    });
    return { prismId: saved.occurrence.prismId, version: saved.occurrence.version };
  } catch (err) {
    // Edited since it was saved: open the Prism as it is now rather than fail.
    if (!(err instanceof ApiRequestError) || err.status !== 409) throw err;
    const { prismId, latestVersion } = err.details;
    if (typeof prismId !== "string" || typeof latestVersion !== "number") throw err;
    return { prismId, version: latestVersion };
  }
}

/** Blocks opened in this session, per client and so per sign-in. */
const opened = new WeakMap<RantaiApi, Map<string, Promise<OpenedBlock>>>();

/** The Prism of a block: made the first time, the same one each time it is opened again. */
export function openBlock(
  api: RantaiApi,
  chatId: string,
  messageId: string,
  block: PrismBlock,
  chatTitle?: string | null,
): Promise<OpenedBlock> {
  const known = opened.get(api) ?? new Map<string, Promise<OpenedBlock>>();
  opened.set(api, known);
  const key = `${chatId}\n${messageId}`;
  const hit = known.get(key);
  if (hit) return hit;
  const made = saveBlock(api, chatId, messageId, block, chatTitle);
  known.set(key, made);
  made.catch(() => known.delete(key));
  return made;
}
