import type { ChatCitationDto } from "@rantai/api-client";

/** A run of plain answer text, or an inline `[N]` marker that resolved to a known citation. */
export type AnswerSegment =
  | { kind: "text"; text: string }
  | { kind: "cite"; citation: ChatCitationDto; raw: string };

const MARKER = /\[(\d{1,3})\]/g;

/**
 * Splits answer text on `[N]` markers. Markers without a matching citation stay as text, so a
 * literal "[3]" in prose is never turned into a dead link.
 */
export function parseCitedText(
  text: string,
  citations: readonly ChatCitationDto[],
): AnswerSegment[] {
  if (citations.length === 0) return text ? [{ kind: "text", text }] : [];
  const byIndex = new Map(citations.map((c) => [c.index, c]));
  const out: AnswerSegment[] = [];
  let last = 0;
  for (const match of text.matchAll(MARKER)) {
    const at = match.index;
    const citation = byIndex.get(Number(match[1]));
    if (!citation) continue;
    if (at > last) out.push({ kind: "text", text: text.slice(last, at) });
    out.push({ kind: "cite", citation, raw: match[0] });
    last = at + match[0].length;
  }
  if (last < text.length) out.push({ kind: "text", text: text.slice(last) });
  return out;
}

/** The reader may no longer open this source, so the server sent its number and nothing else. */
export function isWithheld(citation: ChatCitationDto): boolean {
  return citation.available === false;
}

/**
 * Empties the citations of documents the server refused while this page was open, the way the server
 * does on the next load, so no marker or list keeps a quote of them.
 */
export function withhold(
  citations: readonly ChatCitationDto[],
  deniedDocs: ReadonlySet<string>,
): readonly ChatCitationDto[] {
  if (!citations.some((c) => deniedDocs.has(c.docId))) return citations;
  return citations.map((c) =>
    deniedDocs.has(c.docId)
      ? {
          ...c,
          available: false,
          title: "",
          filename: "",
          snippet: "",
          score: 0,
          evidenceId: null,
        }
      : c,
  );
}

export const WITHHELD_TITLE = "Source unavailable";
export const WITHHELD_NOTE = "It was removed, or you no longer have access.";

/** Sources in citation order, one row per index (the server may repeat a passage). */
export function orderedSources(citations: readonly ChatCitationDto[]): ChatCitationDto[] {
  const seen = new Map<number, ChatCitationDto>();
  for (const c of citations) if (!seen.has(c.index)) seen.set(c.index, c);
  return [...seen.values()].sort((a, b) => a.index - b.index);
}

/** Indices actually referenced inline; the rest were retrieved but not used in the answer. */
export function citedIndices(text: string, citations: readonly ChatCitationDto[]): Set<number> {
  const used = new Set<number>();
  for (const seg of parseCitedText(text, citations)) {
    if (seg.kind === "cite") used.add(seg.citation.index);
  }
  return used;
}

/** Prev/next in the viewer; clamps at the ends instead of wrapping so position stays legible. */
export function stepSource(
  sources: readonly ChatCitationDto[],
  activeIndex: number,
  direction: -1 | 1,
): number {
  const at = sources.findIndex((s) => s.index === activeIndex);
  if (at < 0) return sources[0]?.index ?? activeIndex;
  const next = sources[Math.min(sources.length - 1, Math.max(0, at + direction))];
  return next?.index ?? activeIndex;
}

/** How many sources come from the same document as the active one (the viewer's match pill). */
export function matchesInDocument(
  sources: readonly ChatCitationDto[],
  active: ChatCitationDto,
): number {
  return sources.filter((s) => s.docId === active.docId).length;
}

/** Raw retrieval score: its scale is the ranker's, so it is shown as-is rather than as a percent. */
export function formatScore(score: number): string {
  return Number.isFinite(score) ? score.toFixed(2) : "—";
}

/** A page split around the quoted passage, so the viewer can mark it in place. */
export interface HighlightedPage {
  before: string;
  match: string;
  after: string;
}

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Finds `snippet` in `page`, tolerating the whitespace and case drift between a chunk and the
 * stored document text. Null when the passage is not on this page.
 */
export function highlightPassage(page: string, snippet: string): HighlightedPage | null {
  const words = snippet.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return null;
  const exact = page.indexOf(snippet.trim());
  if (exact >= 0) {
    const end = exact + snippet.trim().length;
    return { before: page.slice(0, exact), match: page.slice(exact, end), after: page.slice(end) };
  }
  const found = new RegExp(words.map(escapeRegExp).join("\\s+"), "i").exec(page);
  if (!found) return null;
  const end = found.index + found[0].length;
  return { before: page.slice(0, found.index), match: found[0], after: page.slice(end) };
}

/** Citation pages are 1-based; clamp into the document so a stale page never shows blank. */
export function clampPage(page: number, pageCount: number): number {
  if (pageCount <= 0) return 1;
  return Math.min(pageCount, Math.max(1, Math.trunc(page) || 1));
}

/** `contract.pdf` → `contract.txt`: the download is the extracted text, not the original file. */
export function textFilename(filename: string): string {
  const base = filename.replace(/\.[^./\\]+$/, "") || "document";
  return `${base}.txt`;
}

/** Whole-document text for download: pages in order, or the raw text when unpaged. */
export function documentText(doc: { pages: readonly string[]; contentText: string }): string {
  return doc.pages.length > 0 ? doc.pages.join("\n\n") : doc.contentText;
}
