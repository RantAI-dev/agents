import type { KbDocumentDto, KbDto } from "@rantai/api-client";
import { useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { type JobView, jobSettled } from "./kbUpload";

export const JOB_POLL_MS = 1500;

/**
 * Polls `GET /v1/kb/{id}/jobs/{jobId}` for every indexing document with a job, every 1.5s, until
 * it settles; the settled document is re-read so its page count and status come from the server.
 */
export function useKbJobs(
  api: RantaiApi,
  kb: KbDto,
  docs: readonly KbDocumentDto[] | null,
  onSettled: (doc: Partial<KbDocumentDto> & { id: string }) => void,
): Record<string, JobView> {
  const [jobs, setJobs] = useState<Record<string, JobView>>({});
  const settledRef = useRef(onSettled);
  settledRef.current = onSettled;
  const watched = (docs ?? [])
    .filter((d) => d.status === "indexing" && d.ingestJobId)
    .map((d) => `${d.id}:${d.ingestJobId}`)
    .join(",");

  useEffect(() => {
    if (!watched) return;
    // Doc ids are UUIDs, so the first ":" splits the pair even if a job id carries one.
    const pairs = watched.split(",").map((p) => {
      const at = p.indexOf(":");
      return [p.slice(0, at), p.slice(at + 1)] as const;
    });
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      await Promise.all(
        pairs.map(async ([docId, jobId]) => {
          try {
            const res = await api.getKbJob(kb.id, jobId);
            if (!alive) return;
            setJobs((cur) => ({ ...cur, [docId]: res.job }));
            if (!jobSettled(res)) return;
            const doc = await api.getKbDocument(kb.id, docId).catch(() => null);
            if (!alive) return;
            const failed = res.documentStatus === "failed" || res.job.status === "failed";
            // A row the server still reports as indexing would be polled forever; the job wins.
            const status =
              doc && doc.status !== "indexing" ? doc.status : failed ? "failed" : "ready";
            settledRef.current({
              id: docId,
              ...doc,
              status,
              errorMessage: doc?.errorMessage ?? res.job.error ?? null,
            });
          } catch {
            // A transient poll failure keeps the row indexing; the next tick tries again.
          }
        }),
      );
      if (alive) timer = setTimeout(() => void tick(), JOB_POLL_MS);
    };
    timer = setTimeout(() => void tick(), JOB_POLL_MS);
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [api, kb.id, watched]);

  return jobs;
}
