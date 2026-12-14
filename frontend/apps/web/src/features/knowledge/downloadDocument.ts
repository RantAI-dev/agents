import { ApiRequestError, type KbDocumentDto } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

function save(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}

/** Saves the original file, or the pasted text of a document that never had one. */
export async function downloadDocument(api: RantaiApi, doc: KbDocumentDto): Promise<string | null> {
  try {
    save(await api.getKbDocumentFile(doc.kbId, doc.id), doc.filename);
    return null;
  } catch (err) {
    const noFile = err instanceof ApiRequestError && err.status === 404;
    if (!noFile) return failureOf(err).message;
    if (!doc.contentText.trim()) return "The original file isn't available.";
    save(new Blob([doc.contentText], { type: "text/plain;charset=utf-8" }), doc.filename);
    return null;
  }
}
