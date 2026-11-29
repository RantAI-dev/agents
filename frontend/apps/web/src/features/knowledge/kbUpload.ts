import type {
  KbCapabilitiesDto,
  KbDocumentDto,
  KbDto,
  KbJobDto,
  UploadKbFileRequest,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

/** Optional version metadata shared by paste and upload; blank fields are left out. */
export interface VersionDraft {
  docKey: string;
  version: string;
  /** `YYYY-MM-DD` from a date input. */
  effectiveFrom: string;
  effectiveTo: string;
}

export const EMPTY_VERSION_DRAFT: VersionDraft = {
  docKey: "",
  version: "",
  effectiveFrom: "",
  effectiveTo: "",
};

/** Used while capabilities are loading or the engine is local: the text formats every backend reads. */
export const FALLBACK_EXTENSIONS = ["txt", "md", "markdown", "json", "csv", "pdf", "docx"];

export function acceptFor(caps: Pick<KbCapabilitiesDto, "extensions"> | null): string {
  const exts = caps && caps.extensions.length > 0 ? caps.extensions : FALLBACK_EXTENSIONS;
  return exts.map((e) => (e.startsWith(".") ? e : `.${e}`)).join(",");
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let n = bytes / 1024;
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i += 1;
  }
  return `${n < 10 ? n.toFixed(1) : Math.round(n).toString()} ${units[i]}`;
}

/** Chunked so large files never hit the argument limit of `String.fromCharCode`. */
export function bytesToBase64(bytes: Uint8Array): string {
  const CHUNK = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK));
  }
  return btoa(binary);
}

/** The server parses RFC 3339; a bare date means the start of that day in UTC. */
export function isoDate(value: string): string | null {
  const v = value.trim();
  if (!v) return null;
  return /^\d{4}-\d{2}-\d{2}$/.test(v) ? `${v}T00:00:00Z` : v;
}

/** Version fields for either request; `versionKey` differs between upload and create. */
export function versionFields<K extends "version" | "docVersion">(
  v: VersionDraft,
  versionKey: K,
): Partial<Record<"docKey" | "effectiveFrom" | "effectiveTo" | K, string>> {
  const out: Partial<Record<string, string>> = {};
  if (v.docKey.trim()) out.docKey = v.docKey.trim();
  if (v.version.trim()) out[versionKey] = v.version.trim();
  const from = isoDate(v.effectiveFrom);
  const to = isoDate(v.effectiveTo);
  if (from) out.effectiveFrom = from;
  if (to) out.effectiveTo = to;
  return out;
}

export interface UploadSource {
  name: string;
  size: number;
  arrayBuffer: () => Promise<ArrayBuffer>;
}

/** Pure request builder: the file's bytes go as base64 so binary formats survive intact. */
export function uploadRequest(
  filename: string,
  dataBase64: string,
  title: string,
  version: VersionDraft = EMPTY_VERSION_DRAFT,
): UploadKbFileRequest {
  const t = title.trim();
  return {
    filename,
    dataBase64,
    ...(t ? { title: t } : {}),
    ...versionFields(version, "version"),
  };
}

export class FileTooLargeError extends Error {
  constructor(size: number, max: number) {
    super(`That file is ${formatBytes(size)}; the limit is ${formatBytes(max)}.`);
    this.name = "FileTooLargeError";
  }
}

/** Reads the file, uploads it, and returns the list with the new document first. */
export async function uploadDocument(
  api: RantaiApi,
  kb: KbDto,
  docs: readonly KbDocumentDto[],
  file: UploadSource,
  title: string,
  version: VersionDraft,
  maxFileBytes?: number,
): Promise<{ docs: KbDocumentDto[]; kb: KbDto }> {
  if (maxFileBytes && maxFileBytes > 0 && file.size > maxFileBytes) {
    throw new FileTooLargeError(file.size, maxFileBytes);
  }
  const bytes = new Uint8Array(await file.arrayBuffer());
  const doc = await api.uploadKbFile(
    kb.id,
    uploadRequest(file.name, bytesToBase64(bytes), title, version),
  );
  return { docs: [doc, ...docs], kb: { ...kb, documentCount: kb.documentCount + 1 } };
}

// ---- Ingest jobs ----

export type JobView = KbJobDto["job"];

const TERMINAL = new Set(["ready", "failed", "completed", "succeeded", "done", "error"]);

/** True once the job or its document has settled; polling stops here. */
export function jobSettled(res: KbJobDto): boolean {
  return TERMINAL.has(res.documentStatus) || TERMINAL.has(res.job.status);
}

/** Progress as 0–100; the engine may report a fraction or a percentage. */
export function jobPercent(job: JobView): number | null {
  if (typeof job.progress === "number" && Number.isFinite(job.progress)) {
    const pct = job.progress <= 1 ? job.progress * 100 : job.progress;
    return Math.max(0, Math.min(100, Math.round(pct)));
  }
  if (job.stepCurrent && job.stepTotal) {
    return Math.round((job.stepCurrent / job.stepTotal) * 100);
  }
  return null;
}

/** `chunking · 66%`, or the bare status when the engine gives no step. */
export function jobLabel(job: JobView): string {
  const step = (job.step || job.status || "queued").replace(/_/g, " ");
  const pct = jobPercent(job);
  return pct === null ? step : `${step} · ${pct}%`;
}

/** Patches one document in place, leaving the rest of the list untouched. */
export function patchDoc(
  docs: readonly KbDocumentDto[],
  id: string,
  change: Partial<KbDocumentDto>,
): KbDocumentDto[] {
  return docs.map((d) => (d.id === id ? { ...d, ...change } : d));
}

/** Starts the failed job again; the row goes back to indexing under the new job id. */
export async function retryDocument(
  api: RantaiApi,
  kb: KbDto,
  docs: readonly KbDocumentDto[],
  doc: KbDocumentDto,
): Promise<KbDocumentDto[]> {
  if (!doc.ingestJobId) return [...docs];
  const res = await api.retryKbJob(kb.id, doc.ingestJobId);
  return patchDoc(docs, doc.id, {
    status: "indexing",
    ingestJobId: res.jobId || doc.ingestJobId,
    errorMessage: null,
  });
}

/** `v2026.1` for a document with a version, never `vv2026.1`. */
export function versionPill(version: string | null | undefined): string | null {
  const v = version?.trim();
  if (!v) return null;
  return /^v/i.test(v) ? v : `v${v}`;
}
