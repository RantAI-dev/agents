/** Plain-text files the composer can inline into a message; binaries need the KB upload path. */
export const ATTACH_ACCEPT = ".txt,.md,.json,.csv";

const ACCEPTED = ATTACH_ACCEPT.split(",");

/** Inlined text rides in the prompt, so it is capped well below any model's context window. */
export const MAX_ATTACH_BYTES = 200_000;

export interface Attachment {
  name: string;
  size: number;
  text: string;
}

export type AttachResult = { ok: true; attachment: Attachment } | { ok: false; error: string };

export function isAcceptedFile(name: string): boolean {
  const lower = name.toLowerCase();
  return ACCEPTED.some((ext) => lower.endsWith(ext));
}

export async function readAttachment(
  file: Pick<File, "name" | "size" | "text">,
): Promise<AttachResult> {
  if (!isAcceptedFile(file.name)) {
    return { ok: false, error: `Only ${ACCEPTED.join(", ")} files can be attached.` };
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

/** The message actually sent: the attached file as a fenced block, then the typed prompt. */
export function withAttachment(prompt: string, attachment: Attachment | null): string {
  if (!attachment) return prompt;
  const fence = fenceFor(attachment.text);
  const body = attachment.text.replace(/\s+$/, "");
  const block = `Attached file: ${attachment.name}\n${fence}${langFor(attachment.name)}\n${body}\n${fence}`;
  return prompt ? `${block}\n\n${prompt}` : block;
}

export function formatBytes(size: number): string {
  if (size < 1000) return `${size} B`;
  return `${(size / 1000).toFixed(size < 10_000 ? 1 : 0)} KB`;
}
