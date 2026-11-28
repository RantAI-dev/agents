import type {
  ChatCitationDto,
  CreateKbDocumentRequest,
  KbDocumentDto,
  KbDto,
} from "@rantai/api-client";
import type { BadgeTone } from "@rantai/ui";
import type { RantaiApi } from "../../lib/api";

export interface KbDraft {
  name: string;
  description: string;
}

export interface DocDraft {
  title: string;
  filename: string;
  sourceType: string;
  pageCount: string;
  contentText: string;
}

export const EMPTY_KB_DRAFT: KbDraft = { name: "", description: "" };
export const EMPTY_DOC_DRAFT: DocDraft = {
  title: "",
  filename: "",
  sourceType: "text",
  pageCount: "1",
  contentText: "",
};

export const SOURCE_TYPES = ["text", "markdown", "json", "csv"] as const;
/** Plain-text formats read in the browser; binary formats need server-side parsing. */
export const UPLOAD_ACCEPT = ".txt,.md,.markdown,.json,.csv,text/plain,text/markdown";

export function statusOf(status: string): { label: string; tone: BadgeTone } {
  switch (status) {
    case "ready":
      return { label: "Ready", tone: "success" };
    case "indexing":
      return { label: "Indexing", tone: "warning" };
    case "failed":
      return { label: "Failed", tone: "danger" };
    default:
      return { label: status || "Unknown", tone: "neutral" };
  }
}

export function snippetOf(text: string, max = 160): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > max ? `${flat.slice(0, max - 1).trimEnd()}…` : flat;
}

export function sourceTypeFor(filename: string): string {
  const ext = filename.toLowerCase().split(".").pop() ?? "";
  if (ext === "md" || ext === "markdown") return "markdown";
  if (ext === "json") return "json";
  if (ext === "csv") return "csv";
  return "text";
}

function titleFromFilename(filename: string): string {
  const base = filename
    .replace(/\.[^.]+$/, "")
    .replace(/[_-]+/g, " ")
    .trim();
  return base || filename;
}

/** Turns an uploaded text file into a draft; the user can still edit before ingesting. */
export async function draftFromFile(file: {
  name: string;
  text: () => Promise<string>;
}): Promise<DocDraft> {
  const contentText = await file.text();
  return {
    title: titleFromFilename(file.name),
    filename: file.name,
    sourceType: sourceTypeFor(file.name),
    pageCount: "1",
    contentText,
  };
}

/** The create body, or null when the draft is not ingestible yet. */
export function documentRequest(draft: DocDraft): CreateKbDocumentRequest | null {
  const title = draft.title.trim();
  const contentText = draft.contentText.trim();
  if (!title || !contentText) return null;
  const pages = Number.parseInt(draft.pageCount, 10);
  const filename = draft.filename.trim();
  return {
    title,
    contentText,
    sourceType: draft.sourceType || "text",
    pageCount: Number.isFinite(pages) && pages > 0 ? pages : 1,
    ...(filename ? { filename } : {}),
  };
}

export async function createKnowledgeBase(
  api: RantaiApi,
  list: readonly KbDto[],
  draft: KbDraft,
): Promise<{ list: KbDto[]; created: KbDto | null }> {
  const name = draft.name.trim();
  if (!name) return { list: [...list], created: null };
  const description = draft.description.trim();
  const created = await api.createKb({ name, ...(description ? { description } : {}) });
  return { list: [created, ...list.filter((k) => k.id !== created.id)], created };
}

export async function removeKnowledgeBase(
  api: RantaiApi,
  list: readonly KbDto[],
  id: string,
): Promise<KbDto[]> {
  await api.deleteKb(id);
  return list.filter((k) => k.id !== id);
}

/** Ingests one document; the KB's badge count moves with it so the strip stays honest. */
export async function addDocument(
  api: RantaiApi,
  kb: KbDto,
  docs: readonly KbDocumentDto[],
  draft: DocDraft,
): Promise<{ docs: KbDocumentDto[]; kb: KbDto } | null> {
  const body = documentRequest(draft);
  if (!body) return null;
  const doc = await api.createKbDocument(kb.id, body);
  return { docs: [doc, ...docs], kb: { ...kb, documentCount: kb.documentCount + 1 } };
}

export async function removeDocument(
  api: RantaiApi,
  kb: KbDto,
  docs: readonly KbDocumentDto[],
  docId: string,
): Promise<{ docs: KbDocumentDto[]; kb: KbDto }> {
  await api.deleteKbDocument(kb.id, docId);
  return {
    docs: docs.filter((d) => d.id !== docId),
    kb: { ...kb, documentCount: Math.max(0, kb.documentCount - 1) },
  };
}

/** Ranked passages for a query; blank queries skip the request. */
export async function searchPassages(
  api: RantaiApi,
  query: string,
  kbIds?: readonly string[],
): Promise<ChatCitationDto[]> {
  const q = query.trim();
  if (!q) return [];
  const res = await api.searchKb({
    query: q,
    ...(kbIds && kbIds.length > 0 ? { kbIds: [...kbIds] } : {}),
  });
  return [...res.hits].sort((a, b) => b.score - a.score);
}

export function replaceKb(list: readonly KbDto[], kb: KbDto): KbDto[] {
  return list.map((k) => (k.id === kb.id ? kb : k));
}
