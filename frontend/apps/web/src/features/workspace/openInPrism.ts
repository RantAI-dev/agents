import type { PrismDto } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import { entryFileFor, manifestFor } from "../prisms/prismModel";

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

/** Saves the block as a new prism, titled after the chat when it has one. */
async function createPrismFromBlock(
  api: RantaiApi,
  block: PrismBlock,
  chatTitle?: string | null,
): Promise<PrismDto> {
  const title = chatTitle?.trim() || `${KIND_NAMES[block.kind]} from chat`;
  return api.createPrism({
    title,
    kind: block.kind,
    bodyContent: block.body,
    entryFile: entryFileFor(block.kind),
    files: await manifestFor(block.kind, block.body),
  });
}

/** Blocks saved in this session, per client and so per sign-in. */
const opened = new WeakMap<RantaiApi, Map<string, Promise<PrismDto>>>();

/** The Prism of a block: made the first time, the same one each time it is opened again. */
export function openBlock(
  api: RantaiApi,
  chatId: string | null,
  block: PrismBlock,
  chatTitle?: string | null,
): Promise<PrismDto> {
  const known = opened.get(api) ?? new Map<string, Promise<PrismDto>>();
  opened.set(api, known);
  const key = `${chatId}\n${block.kind}\n${block.body}`;
  const hit = known.get(key);
  if (hit) return hit;
  const made = createPrismFromBlock(api, block, chatTitle);
  known.set(key, made);
  made.catch(() => known.delete(key));
  return made;
}
