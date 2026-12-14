import type { KbCapabilitiesDto, KbDocumentDto, KbDto } from "@rantai/api-client";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf, useResource } from "../../lib/resource";
import type { DocSubmission } from "./AddDocumentPanel";
import {
  FileTooLargeError,
  type UploadSource,
  patchDoc,
  retryDocument,
  uploadDocument,
} from "./kbUpload";
import { addDocument, removeDocument } from "./knowledge";
import { useKbJobs } from "./useKbJobs";

/** `true` when everything was added, or the files that were not, so only those are sent again. */
export type AddOutcome = boolean | UploadSource[];

/** One knowledge base's documents: the list, its paging, ingest jobs and every change to it. */
export function useKbDocuments(
  api: RantaiApi,
  kb: KbDto,
  caps: KbCapabilitiesDto | null,
  onKbChange: (kb: KbDto) => void,
) {
  const [resource, reload] = useResource((id: string) => api.listKbDocuments(id), kb.id);
  const [docs, setDocs] = useState<KbDocumentDto[] | null>(null);
  const [cursor, setCursor] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [progress, setProgress] = useState<string | null>(null);

  const patch = (id: string, change: Partial<KbDocumentDto>) =>
    setDocs((cur) => (cur ? patchDoc(cur, id, change) : cur));
  const jobs = useKbJobs(api, kb, docs, (settled) => patch(settled.id, settled));

  useEffect(() => {
    setDocs(resource.kind === "ready" ? resource.data.data : null);
    setCursor(resource.kind === "ready" ? (resource.data.nextCursor ?? null) : null);
  }, [resource]);

  const mutate = async <T>(change: () => Promise<T>): Promise<T | null> => {
    setBusy(true);
    try {
      const out = await change();
      setError(null);
      return out;
    } catch (err) {
      setError(failureOf(err).message);
      return null;
    } finally {
      setBusy(false);
    }
  };

  const list = docs ?? [];
  // Jobs settle while an upload runs, so a change goes onto the newest list, never a captured one.
  const prepend = (doc: KbDocumentDto | undefined) => {
    if (doc) setDocs((cur) => [doc, ...(cur ?? []).filter((d) => d.id !== doc.id)]);
  };

  const loadMore = () =>
    mutate(async () => {
      if (!cursor) return;
      const page = await api.listKbDocuments(kb.id, cursor);
      setDocs((cur) => {
        const base = cur ?? [];
        const seen = new Set(base.map((d) => d.id));
        return [...base, ...page.data.filter((d) => !seen.has(d.id))];
      });
      setCursor(page.nextCursor ?? null);
    });

  const upload = async (
    submission: Extract<DocSubmission, { kind: "upload" }>,
  ): Promise<AddOutcome> => {
    const { files, title, version } = submission;
    const failed: UploadSource[] = [];
    const reasons: string[] = [];
    let curKb = kb;
    setBusy(true);
    setError(null);
    for (const [i, file] of files.entries()) {
      setProgress(
        files.length > 1
          ? `Uploading ${i + 1} of ${files.length}: ${file.name}…`
          : `Uploading ${file.name}…`,
      );
      try {
        const name = files.length === 1 ? title : "";
        const out = await uploadDocument(api, curKb, [], file, name, version, caps?.maxFileBytes);
        curKb = out.kb;
        prepend(out.docs[0]);
        onKbChange(curKb);
      } catch (err) {
        failed.push(file);
        const why = err instanceof FileTooLargeError ? err.message : failureOf(err).message;
        reasons.push(files.length > 1 ? `${file.name}: ${why}` : why);
      }
    }
    setProgress(null);
    setBusy(false);
    setError(reasons.length > 0 ? reasons.join("\n") : null);
    return failed.length === 0 ? true : failed;
  };

  const add = async (submission: DocSubmission): Promise<AddOutcome> => {
    if (submission.kind === "upload") return upload(submission);
    const out = await mutate(() => addDocument(api, kb, [], submission.draft, submission.version));
    if (!out) return false;
    prepend(out.docs[0]);
    onKbChange(out.kb);
    return true;
  };

  const remove = async (doc: KbDocumentDto): Promise<boolean> => {
    const out = await mutate(() => removeDocument(api, kb, list, doc.id));
    if (!out) return false;
    setDocs((cur) => (cur ?? []).filter((d) => d.id !== doc.id));
    onKbChange(out.kb);
    return true;
  };

  const retry = async (doc: KbDocumentDto) => {
    const out = await mutate(() => retryDocument(api, kb, [doc], doc));
    if (out?.[0]) patch(doc.id, out[0]);
  };

  return {
    resource,
    reload,
    docs: list,
    jobs,
    busy,
    error,
    clearError: () => setError(null),
    progress,
    hasMore: Boolean(cursor),
    loadMore,
    add,
    remove,
    retry,
    patch,
  };
}

export type KbDocuments = ReturnType<typeof useKbDocuments>;
