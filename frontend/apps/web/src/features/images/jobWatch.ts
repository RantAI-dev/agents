// Reads one image job until it ends. It only ever reads: opening a chat, a reload or a remount
// resumes the same job and never asks for a new one.

import { ApiRequestError, type ImageGenerationDto, isImageJobTerminal } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export type JobApi = Pick<RantaiApi, "getImageGeneration">;

export const POLL_MIN_MS = 500;
export const POLL_MAX_MS = 10_000;
const POLL_DEFAULT_MS = 1_000;
/** Network misses tolerated before the card says it lost track of the job. */
const MAX_MISSES = 4;

export function pollDelay(job: Pick<ImageGenerationDto, "retryAfterMs">): number {
  return Math.max(POLL_MIN_MS, Math.min(POLL_MAX_MS, job.retryAfterMs ?? POLL_DEFAULT_MS));
}

export interface JobWatchDeps {
  api: JobApi;
  jobId: string;
  /** The approval response, so the first read waits its `retryAfterMs` instead of going at once. */
  initial?: ImageGenerationDto | null;
  onJob: (job: ImageGenerationDto) => void;
  onError: (message: string) => void;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

/** Starts watching; the returned function stops it (unmount, or a terminal state already did). */
export function watchImageJob(deps: JobWatchDeps): () => void {
  const setTimer = deps.setTimer ?? ((run, ms) => setTimeout(run, ms));
  const clearTimer = deps.clearTimer ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));
  let live = true;
  let timer: unknown = null;
  let misses = 0;

  const later = (ms: number) => {
    timer = setTimer(() => void read(), ms);
  };

  async function read() {
    timer = null;
    if (!live) return;
    try {
      const job = await deps.api.getImageGeneration(deps.jobId);
      if (!live) return;
      misses = 0;
      deps.onJob(job);
      if (!isImageJobTerminal(job.status)) later(pollDelay(job));
    } catch (err) {
      if (!live) return;
      const offline = !(err instanceof ApiRequestError) || err.isNetwork || err.status >= 500;
      if (offline && ++misses < MAX_MISSES) {
        later(POLL_DEFAULT_MS * 2 ** misses);
        return;
      }
      deps.onError(
        err instanceof ApiRequestError && (err.status === 404 || err.isForbidden)
          ? "This image is no longer available."
          : "Lost track of this image. Check again.",
      );
    }
  }

  const first = deps.initial;
  if (first && isImageJobTerminal(first.status)) {
    // Nothing left to read.
  } else if (first) {
    later(pollDelay(first));
  } else {
    void read();
  }
  return () => {
    live = false;
    if (timer !== null) clearTimer(timer);
  };
}

const PHASE_COPY: Record<string, string> = {
  queued: "Waiting to start…",
  generating: "Generating your image…",
  finalizing: "Saving your image…",
  done: "Image ready.",
};

/** One sentence for the live region: progress while it runs, the outcome once it ends. */
export function jobStatusCopy(job: ImageGenerationDto): string {
  if (job.status === "succeeded") return "Image ready.";
  if (job.status === "cancelled") return "Cancelled.";
  if (job.status === "failed") return job.error?.message?.trim() || "The image couldn’t be made.";
  return PHASE_COPY[job.phase] ?? PHASE_COPY.queued ?? "";
}

/** What the person paid for a job that ended without an image. */
export function chargeCopy(job: ImageGenerationDto): string {
  const charged = job.chargedCredits ?? 0;
  if (charged <= 0) return "No credits were charged.";
  return `${charged.toLocaleString("en-US")} ${charged === 1 ? "credit was" : "credits were"} charged.`;
}

export const isJobRunning = (job: ImageGenerationDto) => !isImageJobTerminal(job.status);
