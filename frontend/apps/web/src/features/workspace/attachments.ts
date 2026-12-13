import {
  ApiRequestError,
  type ChatAttachmentDto,
  type UploadFileRequest,
} from "@rantai/api-client";

/** Plain-text files that can be inlined into a message when no upload API is available. */
export const INLINE_EXTENSIONS = [
  ".txt",
  ".md",
  ".json",
  ".csv",
  ".ts",
  ".tsx",
  ".js",
  ".py",
  ".html",
  ".css",
  ".sql",
  ".yaml",
  ".yml",
  ".xml",
] as const;

export const IMAGE_EXTENSIONS = [".png", ".jpg", ".jpeg", ".webp", ".gif"] as const;
export const DOCUMENT_EXTENSIONS = [".pdf", ".docx", ".xlsx", ".pptx"] as const;

/** Everything `POST /v1/files` accepts: images, PDF, Office documents, then text and code. */
export const ATTACH_EXTENSIONS = [
  ...IMAGE_EXTENSIONS,
  ...DOCUMENT_EXTENSIONS,
  ...INLINE_EXTENSIONS,
] as const;

export const ATTACH_ACCEPT = ATTACH_EXTENSIONS.join(",");

/** Matches the server's `MAX_FILE_BYTES`; larger files are refused before any upload starts. */
export const MAX_ATTACH_BYTES = 15 * 1024 * 1024;
export const MAX_ATTACH_MB = MAX_ATTACH_BYTES / (1024 * 1024);
/** Inlined text rides in the prompt, so it is capped well below any model's context window. */
export const MAX_INLINE_BYTES = 200_000;
export const MAX_ATTACH_FILES = 5;

export interface Attachment {
  name: string;
  size: number;
  text: string;
}

export type AttachResult = { ok: true; attachment: Attachment } | { ok: false; error: string };

type ReadableFile = Pick<File, "name" | "size" | "text">;

function hasExtension(name: string, list: readonly string[]): boolean {
  const lower = name.toLowerCase();
  return list.some((ext) => lower.endsWith(ext));
}

export function isAcceptedFile(name: string): boolean {
  return hasExtension(name, ATTACH_EXTENSIONS);
}

export function isInlineFile(name: string): boolean {
  return hasExtension(name, INLINE_EXTENSIONS);
}

export async function readAttachment(file: ReadableFile): Promise<AttachResult> {
  if (!isInlineFile(file.name)) {
    return { ok: false, error: `${file.name}: only text and code files can be attached.` };
  }
  if (file.size > MAX_INLINE_BYTES) {
    return { ok: false, error: `${file.name} is larger than ${MAX_INLINE_BYTES / 1000} KB.` };
  }
  try {
    return { ok: true, attachment: { name: file.name, size: file.size, text: await file.text() } };
  } catch {
    return { ok: false, error: `${file.name} could not be read.` };
  }
}

export interface AddFilesResult {
  files: Attachment[];
  errors: string[];
}

/**
 * Reads `incoming` onto `current`, keeping at most `MAX_ATTACH_FILES`. A file with the same name
 * replaces the earlier one, so re-dropping an edited file does not double it.
 */
export async function addAttachments(
  current: readonly Attachment[],
  incoming: readonly ReadableFile[],
): Promise<AddFilesResult> {
  const files = [...current];
  const errors: string[] = [];
  for (const file of incoming) {
    const result = await readAttachment(file);
    if (!result.ok) {
      errors.push(result.error);
      continue;
    }
    const at = files.findIndex((f) => f.name === result.attachment.name);
    if (at >= 0) files[at] = result.attachment;
    else if (files.length < MAX_ATTACH_FILES) files.push(result.attachment);
    else errors.push(`Up to ${MAX_ATTACH_FILES} files per message; ${file.name} was skipped.`);
  }
  return { files, errors };
}

/** Longest backtick run in `text` plus one, so file content can never close its own fence. */
function fenceFor(text: string): string {
  let longest = 2;
  for (const run of text.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
  return "`".repeat(longest + 1);
}

function langFor(name: string): string {
  const ext = name.toLowerCase().split(".").pop() ?? "";
  return ext === "md" ? "markdown" : ext === "txt" ? "text" : ext;
}

function block(file: Attachment): string {
  const fence = fenceFor(file.text);
  const body = file.text.replace(/\s+$/, "");
  return `Attached file: ${file.name}\n${fence}${langFor(file.name)}\n${body}\n${fence}`;
}

/** The message actually sent: each attached file as a fenced block, then the typed prompt. */
export function withAttachments(prompt: string, files: readonly Attachment[]): string {
  if (files.length === 0) return prompt;
  const blocks = files.map(block).join("\n\n");
  return prompt ? `${blocks}\n\n${prompt}` : blocks;
}

export function withAttachment(prompt: string, attachment: Attachment | null): string {
  return withAttachments(prompt, attachment ? [attachment] : []);
}

export interface ParsedFile {
  name: string;
  lang: string;
  text: string;
  /** UTF-8 bytes of the inlined text; the original size is not carried in the message. */
  size: number;
}

export interface ParsedMessage {
  files: ParsedFile[];
  prompt: string;
}

const HEADER = /^Attached file: ([^\n]+)\n(`{3,})([^\n`]*)\n/;

/** Splits a sent user message back into its attached files and the typed prompt. */
export function parseAttachments(content: string): ParsedMessage {
  const files: ParsedFile[] = [];
  let rest = content;
  for (;;) {
    const head = HEADER.exec(rest);
    if (!head) break;
    const [whole, name = "", fence = "```", lang = ""] = head;
    const after = rest.slice(whole.length);
    // The closing fence is the same run on its own line; content never holds a run that long.
    let text = "";
    let end = fence.length;
    if (!after.startsWith(fence)) {
      const close = after.indexOf(`\n${fence}`);
      if (close < 0) break;
      text = after.slice(0, close);
      end = close + 1 + fence.length;
    }
    if (after[end] !== undefined && after[end] !== "\n") break;
    files.push({ name, lang, text, size: new TextEncoder().encode(text).byteLength });
    rest = after.slice(end).replace(/^\n+/, "");
  }
  return files.length === 0 ? { files, prompt: content } : { files, prompt: rest };
}

const KIB = 1024;
const MIB = 1024 * 1024;

/**
 * Binary units, matching the 15 MB (15 × 1024²) cap, one decimal below ten:
 * `512 B`, `2.4 KB`, `48 KB`, `2.4 MB`.
 */
export function formatBytes(size: number): string {
  if (size < KIB) return `${size} B`;
  const [value, unit] = size < MIB ? [size / KIB, "KB"] : [size / MIB, "MB"];
  // 1,048,000 B rounds to "1023 KB"; promote it so the label never reads four digits of KB.
  if (unit === "KB" && Math.round(value) >= 1000) return "1.0 MB";
  return `${value.toFixed(value < 10 ? 1 : 0)} ${unit}`;
}

/* ---- Multimodal uploads through `POST /v1/files` ---- */

export type AttachmentKind = "image" | "pdf" | "document" | "text";
export type AttachmentStatus = "uploading" | "ready" | "error";

/** One file staged for the next turn, from the moment it is picked until it is sent. */
export interface StagedFile {
  /** Local key; the server id lives on `uploaded`. */
  id: string;
  name: string;
  size: number;
  mimeType: string;
  kind: AttachmentKind;
  status: AttachmentStatus;
  error?: string;
  /** `blob:` URL for an instant image thumbnail; whoever drops the file revokes it. */
  previewUrl?: string;
  uploaded?: ChatAttachmentDto;
  /** Inlined text, only when there is no upload API (offline previews and unit tests). */
  text?: string;
}

const MIME_BY_EXT: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  webp: "image/webp",
  gif: "image/gif",
  pdf: "application/pdf",
  docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  xlsx: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  pptx: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  json: "application/json",
  csv: "text/csv",
  md: "text/markdown",
  html: "text/html",
  css: "text/css",
  xml: "application/xml",
};

export function extensionOf(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot < 0 ? "" : name.slice(dot + 1).toLowerCase();
}

/** The browser's type when it has one; pasted screenshots and some OSes leave it blank. */
export function mimeOf(name: string, browserType = ""): string {
  return browserType || MIME_BY_EXT[extensionOf(name)] || "text/plain";
}

export function kindOf(name: string, mimeType = ""): AttachmentKind {
  if (mimeType.startsWith("image/") || hasExtension(name, IMAGE_EXTENSIONS)) return "image";
  if (mimeType === "application/pdf" || extensionOf(name) === "pdf") return "pdf";
  if (hasExtension(name, DOCUMENT_EXTENSIONS)) return "document";
  return "text";
}

/** Short type badge for tiles and cards: `PDF`, `DOCX`, `PNG`, `CSV`, falling back to `TXT`. */
export function fileBadge(name: string, kind: AttachmentKind | string): string {
  const ext = extensionOf(name);
  if (kind === "pdf") return "PDF";
  if (kind === "image") return ext === "jpeg" ? "JPG" : ext ? ext.toUpperCase() : "IMG";
  if (kind === "document") return ext ? ext.toUpperCase() : "DOC";
  return ext && ext.length <= 4 && ext !== "txt" ? ext.toUpperCase() : "TXT";
}

/** Whether a file has real pages; the server reports `pageCount: 1` for images and text too. */
export function hasPages(kind: string): boolean {
  return kind === "pdf" || kind === "document";
}

/** Page facts for a compact chip: `3p · 2 visual`, empty for files without pages. */
export function pageMeta(
  dto: Pick<ChatAttachmentDto, "kind" | "pageCount" | "visualPageCount">,
): string {
  const parts: string[] = [];
  if (hasPages(dto.kind) && dto.pageCount > 0) parts.push(`${dto.pageCount}p`);
  if ((dto.visualPageCount ?? 0) > 0) parts.push(`${dto.visualPageCount} visual`);
  return parts.join(" · ");
}

/** Why `file` cannot be attached, or null. Offline only text files can ride in the prompt. */
export function rejectReason(file: Pick<File, "name" | "size">, online: boolean): string | null {
  if (!isAcceptedFile(file.name)) {
    return `${file.name}: images, PDF, Office documents and text files only.`;
  }
  if (!online && !isInlineFile(file.name)) {
    return `${file.name}: only text and code files can be attached offline.`;
  }
  if (file.size === 0) return `${file.name} is empty.`;
  const cap = online ? MAX_ATTACH_BYTES : MAX_INLINE_BYTES;
  if (file.size > cap) {
    const label = online ? `${MAX_ATTACH_MB} MB` : `${MAX_INLINE_BYTES / 1000} KB`;
    return `${file.name} is larger than ${label}.`;
  }
  return null;
}

const CHUNK = 0x8000;

/** Base64 without spreading a 15 MB buffer into one call, which overflows the stack. */
export function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let at = 0; at < bytes.length; at += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(at, at + CHUNK));
  }
  return btoa(binary);
}

export async function fileToBase64(file: Pick<Blob, "arrayBuffer">): Promise<string> {
  return bytesToBase64(new Uint8Array(await file.arrayBuffer()));
}

export interface FileUploader {
  uploadFile: (body: UploadFileRequest) => Promise<ChatAttachmentDto>;
  deleteFile: (id: string) => Promise<void>;
}

export type UploadableFile = Pick<File, "name" | "size" | "type" | "arrayBuffer">;

/** Uploads one staged file; never throws, the failure lands on the returned file instead. */
export async function uploadStaged(
  api: Pick<FileUploader, "uploadFile">,
  staged: StagedFile,
  file: UploadableFile,
  incognito: boolean,
): Promise<StagedFile> {
  try {
    const uploaded = await api.uploadFile({
      filename: staged.name,
      mimeType: staged.mimeType,
      dataBase64: await fileToBase64(file),
      isIncognito: incognito,
    });
    return {
      ...staged,
      status: "ready",
      kind: kindOf(uploaded.filename, uploaded.mimeType),
      uploaded,
    };
  } catch (err) {
    const message = err instanceof ApiRequestError ? err.detail : (err as Error | null)?.message;
    const reason = message || "Upload failed";
    return { ...staged, status: "error", error: reason };
  }
}

/** Deletes a server file nobody will send. Fire-and-forget: a stray file expires server-side. */
export function discardUpload(api: Pick<FileUploader, "deleteFile"> | undefined, f: StagedFile) {
  if (api && f.uploaded) void api.deleteFile(f.uploaded.id).catch(() => undefined);
}

export function revokePreview(f: StagedFile) {
  if (f.previewUrl) globalThis.URL?.revokeObjectURL?.(f.previewUrl);
}

let stagedSeq = 0;

/** A fresh `uploading` entry for `file`, with an object URL thumbnail when it is an image. */
export function stageFile(file: Pick<File, "name" | "size" | "type">, blob?: Blob): StagedFile {
  stagedSeq += 1;
  const mimeType = mimeOf(file.name, file.type);
  const kind = kindOf(file.name, mimeType);
  const previewUrl = kind === "image" && blob ? globalThis.URL?.createObjectURL?.(blob) : undefined;
  return {
    id: `f-${stagedSeq}`,
    name: file.name,
    size: file.size,
    mimeType,
    kind,
    status: "uploading",
    ...(previewUrl ? { previewUrl } : {}),
  };
}

/** The attachments a sent turn carries: only files the server accepted. */
export function uploadedOf(files: readonly StagedFile[]): ChatAttachmentDto[] {
  return files.flatMap((f) => (f.status === "ready" && f.uploaded ? [f.uploaded] : []));
}

/** Offline text files, inlined into the prompt by `withAttachments`. */
export function inlinedOf(files: readonly StagedFile[]): Attachment[] {
  return files.flatMap((f) =>
    f.status === "ready" && !f.uploaded && f.text !== undefined
      ? [{ name: f.name, size: f.size, text: f.text }]
      : [],
  );
}

/** The `PDF · 4p` style label a staged file shows once it settles. */
export function stagedMeta(f: StagedFile): string {
  if (f.status === "uploading") return "Uploading…";
  if (f.status === "error") return f.error ?? "Upload failed";
  const pages = f.uploaded ? pageMeta(f.uploaded) : "";
  return [fileBadge(f.name, f.kind), formatBytes(f.size), pages].filter(Boolean).join(" · ");
}
