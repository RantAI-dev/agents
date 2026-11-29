/** Plain-text files the composer can inline into a message; binaries need the KB upload path. */
export const ATTACH_EXTENSIONS = [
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

export const ATTACH_ACCEPT = ATTACH_EXTENSIONS.join(",");

/** Inlined text rides in the prompt, so it is capped well below any model's context window. */
export const MAX_ATTACH_BYTES = 200_000;
export const MAX_ATTACH_FILES = 5;

export interface Attachment {
  name: string;
  size: number;
  text: string;
}

export type AttachResult = { ok: true; attachment: Attachment } | { ok: false; error: string };

type ReadableFile = Pick<File, "name" | "size" | "text">;

export function isAcceptedFile(name: string): boolean {
  const lower = name.toLowerCase();
  return ATTACH_EXTENSIONS.some((ext) => lower.endsWith(ext));
}

export async function readAttachment(file: ReadableFile): Promise<AttachResult> {
  if (!isAcceptedFile(file.name)) {
    return { ok: false, error: `${file.name}: only text and code files can be attached.` };
  }
  if (file.size > MAX_ATTACH_BYTES) {
    return { ok: false, error: `${file.name} is larger than ${MAX_ATTACH_BYTES / 1000} KB.` };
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

export function formatBytes(size: number): string {
  if (size < 1000) return `${size} B`;
  return `${(size / 1000).toFixed(size < 10_000 ? 1 : 0)} KB`;
}
