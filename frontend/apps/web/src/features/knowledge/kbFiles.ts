import type { KbDocumentDto } from "@rantai/api-client";
import type { IconName } from "@rantai/ui";

/** How a document is shown, decided by its extension: the server labels the bytes the same way. */
export type FileKind = "pdf" | "image" | "sheet" | "markdown" | "office" | "text";

const KINDS: Record<string, FileKind> = {
  pdf: "pdf",
  png: "image",
  jpg: "image",
  jpeg: "image",
  gif: "image",
  webp: "image",
  csv: "sheet",
  tsv: "sheet",
  xlsx: "sheet",
  xls: "sheet",
  ods: "sheet",
  md: "markdown",
  markdown: "markdown",
  docx: "office",
  doc: "office",
  odt: "office",
  rtf: "office",
  epub: "office",
  pptx: "office",
  ppt: "office",
  // Formats the browser cannot draw; their extracted text is shown like an office file's.
  heic: "office",
  tif: "office",
  tiff: "office",
};

export function extensionOf(filename: string): string {
  const name = filename.split("/").pop() ?? "";
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
}

type Named = Pick<KbDocumentDto, "filename" | "sourceType">;

export function fileKind(doc: Named): FileKind {
  const byName = KINDS[extensionOf(doc.filename)];
  if (byName) return byName;
  return doc.sourceType === "markdown" || doc.sourceType === "note" ? "markdown" : "text";
}

export function fileIcon(kind: FileKind): IconName {
  if (kind === "image") return "image";
  return kind === "sheet" ? "table" : "doc";
}

/** `PDF`, or `Note` for pasted text that never had a file. */
export function fileLabel(doc: Named): string {
  const ext = extensionOf(doc.filename);
  if (doc.sourceType === "note") return "Note";
  return ext ? ext.toUpperCase() : "Text";
}

/** Only paged formats have a page count worth reading; a CSV is always "1 page". */
export function hasPages(doc: Pick<KbDocumentDto, "filename" | "pageCount">): boolean {
  return doc.pageCount > 0 && ["pdf", "docx", "pptx"].includes(extensionOf(doc.filename));
}

export function formatDay(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
}

/** The quiet line under a title: format, pages when they mean something, date added. */
export function documentFacts(doc: KbDocumentDto): string[] {
  return [
    fileLabel(doc),
    hasPages(doc) ? `${doc.pageCount} ${doc.pageCount === 1 ? "page" : "pages"}` : "",
    formatDay(doc.createdAt),
  ].filter(Boolean);
}

// ---- List controls ----

export type SortKey = "newest" | "name" | "type";
export type StatusFilter = "all" | "ready" | "indexing" | "failed";
export type ViewMode = "grid" | "list";

export function arrangeDocuments(
  docs: readonly KbDocumentDto[],
  opts: { query: string; status: StatusFilter; sort: SortKey },
): KbDocumentDto[] {
  const needle = opts.query.trim().toLowerCase();
  const kept = docs.filter(
    (d) =>
      (opts.status === "all" || d.status === opts.status) &&
      (!needle ||
        `${d.title} ${d.filename} ${d.docKey ?? ""} ${d.docVersion ?? ""}`
          .toLowerCase()
          .includes(needle)),
  );
  const byName = (a: KbDocumentDto, b: KbDocumentDto) =>
    a.title.localeCompare(b.title, undefined, { numeric: true, sensitivity: "base" });
  if (opts.sort === "name") return kept.sort(byName);
  if (opts.sort === "type") {
    return kept.sort((a, b) => fileLabel(a).localeCompare(fileLabel(b)) || byName(a, b));
  }
  return kept.sort((a, b) => b.createdAt.localeCompare(a.createdAt));
}

const VIEW_KEY = "rantai.knowledge.view";

export function readViewMode(): ViewMode {
  try {
    return globalThis.localStorage?.getItem(VIEW_KEY) === "list" ? "list" : "grid";
  } catch {
    return "grid";
  }
}

export function writeViewMode(mode: ViewMode): void {
  try {
    globalThis.localStorage?.setItem(VIEW_KEY, mode);
  } catch {
    // Private windows refuse storage; the choice then lasts for this page only.
  }
}

// ---- Preview content ----

/** Rows of a delimited file, quotes included, up to `maxRows`; enough for a thumbnail. */
export function parseDelimited(text: string, delimiter: string, maxRows: number): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let quoted = false;
  const endRow = () => {
    row.push(cell);
    if (row.some((c) => c.trim())) rows.push(row);
    row = [];
    cell = "";
  };
  for (let i = 0; i < text.length && rows.length < maxRows; i += 1) {
    const ch = text[i];
    if (quoted) {
      if (ch !== '"') cell += ch;
      else if (text[i + 1] === '"') {
        cell += '"';
        i += 1;
      } else quoted = false;
    } else if (ch === '"' && !cell) quoted = true;
    else if (ch === delimiter) {
      row.push(cell);
      cell = "";
    } else if (ch === "\n") endRow();
    else if (ch !== "\r") cell += ch;
  }
  if (rows.length < maxRows && (cell || row.length > 0)) endRow();
  return rows;
}

export interface PageSnippet {
  heading: string | null;
  body: string;
}

const MARKDOWN_MARKS = /^\s{0,3}(?:#{1,6}\s+|[-*+]\s+|>\s?|\|?[\s|:-]+\|?$)|\*\*|__|`/gm;

/** The opening of a document without its markdown marks: a first line to read as the heading. */
export function pageSnippet(text: string): PageSnippet {
  const lines = text
    .slice(0, 900)
    .replace(MARKDOWN_MARKS, "")
    .split(/\r?\n/)
    .map((l) => l.replace(/\s*\|\s*/g, "  ").trim());
  const start = lines.findIndex(Boolean);
  if (start < 0) return { heading: null, body: "" };
  const first = lines[start] ?? "";
  // A long first line is a paragraph, not a heading.
  const heading = first.length <= 80 ? first : null;
  const body = lines
    .slice(heading ? start + 1 : start)
    .join("\n")
    .replace(/\n{2,}/g, "\n")
    .trim();
  return { heading, body };
}
