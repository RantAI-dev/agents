// One Prism's MP4 export: start a job for a saved version, follow it at the server's pace, cancel
// it and download the file through the authenticated API. The store outlives the popover that
// shows it, so closing the menu never loses a running job; a reload resumes from the job id.

import {
  ApiRequestError,
  type MotionExportDto,
  type MotionExportProfile,
  type RantaiApi,
} from "@rantai/api-client";
import { newKey } from "../composer";
import type { DraftStore } from "../composer";
import { isActive, isExpired } from "./exportModel";

type ExportApi = Pick<
  RantaiApi,
  "createMotionExport" | "getMotionExport" | "cancelMotionExport" | "downloadMotionExport"
>;

export interface ExportDeps {
  api: ExportApi;
  prismId: string;
  schedule: (run: () => void, ms: number) => () => void;
  /** Where the job id is kept so a reload resumes it; the server stays the source of truth. */
  storage: DraftStore | null;
  /** Hands the downloaded file to the browser. */
  save: (blob: Blob, filename: string) => void;
  /** A background tab polls less often. */
  visible: () => boolean;
  now: () => number;
  announce: (message: string) => void;
}

export type ExportProblem =
  | { kind: "quota"; until: number }
  | { kind: "denied" }
  | { kind: "invalid" }
  | { kind: "expired" }
  | { kind: "busy" }
  | { kind: "offline" };

export interface ExportView {
  profile: MotionExportProfile;
  audioFileId: string | null;
  job: MotionExportDto | null;
  busy: "starting" | "cancelling" | "downloading" | null;
  problem: ExportProblem | null;
}

export interface ExportStore {
  getSnapshot: () => ExportView;
  subscribe: (listener: () => void) => () => void;
  attach: () => () => void;
  setProfile: (profile: MotionExportProfile) => void;
  setAudio: (fileId: string | null) => void;
  start: (version: number) => Promise<void>;
  cancel: () => Promise<void>;
  download: () => Promise<void>;
  /** Clears a finished job so another export can start. */
  clear: () => void;
}

const POLL_MIN = 1000;
const POLL_MAX = 15_000;
const HIDDEN_FACTOR = 4;
const slot = (prismId: string) => `rantai.motion-export:${prismId}`;

function problemOf(err: unknown, now: number): ExportProblem {
  if (!(err instanceof ApiRequestError)) return { kind: "offline" };
  if (err.code === "rate_limited")
    return { kind: "quota", until: now + (err.retryAfterMs ?? 30_000) };
  if (err.status === 403) return { kind: "denied" };
  if (err.status === 404) return { kind: "expired" };
  if (err.status === 409) return { kind: "busy" };
  if (err.status === 400) return { kind: "invalid" };
  return { kind: "offline" };
}

export function createExportStore(depsOf: () => ExportDeps): ExportStore {
  let view: ExportView = {
    profile: "proof720",
    audioFileId: null,
    job: null,
    busy: null,
    problem: null,
  };
  const listeners = new Set<() => void>();
  let attached = 0;
  let stopPoll: (() => void) | null = null;
  let stopQuota: (() => void) | null = null;
  let misses = 0;
  let resumed = false;
  /** One key per logical request, reused only to retry that same request after a lost reply. */
  let pending: { body: string; key: string } | null = null;

  const set = (patch: Partial<ExportView>) => {
    view = { ...view, ...patch };
    for (const l of listeners) l();
  };
  const remember = (jobId: string | null) => {
    const { storage, prismId } = depsOf();
    try {
      if (jobId) storage?.setItem(slot(prismId), jobId);
      else storage?.removeItem(slot(prismId));
    } catch {
      // Storage can be full or blocked; the job still runs, only resuming after reload is lost.
    }
  };
  const stopPolling = () => {
    stopPoll?.();
    stopPoll = null;
  };

  const settle = (job: MotionExportDto, before: MotionExportDto | null) => {
    set({ job });
    if (isActive(job)) {
      poll(job.retryAfterMs ?? POLL_MIN);
      return;
    }
    stopPolling();
    if (!isActive(before)) return;
    const d = depsOf();
    if (job.status === "succeeded") d.announce(`MP4 of v${job.version} is ready to download.`);
    else if (job.status === "failed") d.announce(`The MP4 of v${job.version} failed.`);
    else if (job.status === "cancelled") d.announce("Export cancelled.");
  };

  const fetchJob = async (id: string) => {
    const d = depsOf();
    const before = view.job;
    try {
      const job = await d.api.getMotionExport(d.prismId, id);
      misses = 0;
      settle(job, before);
    } catch (err) {
      const problem = problemOf(err, d.now());
      if (problem.kind === "expired" || problem.kind === "denied") {
        // A job that is gone or no longer ours is forgotten, not retried.
        remember(null);
        stopPolling();
        set({ job: null, problem: problem.kind === "denied" ? problem : null });
        return;
      }
      misses += 1;
      if (misses < 5) poll((before?.retryAfterMs ?? POLL_MIN) * 2 ** misses);
      else set({ problem });
    }
  };

  const poll = (wait: number) => {
    stopPolling();
    const id = view.job?.id;
    if (attached === 0 || !id) return;
    const d = depsOf();
    const base = d.visible() ? wait : wait * HIDDEN_FACTOR;
    stopPoll = d.schedule(
      () => {
        stopPoll = null;
        void fetchJob(id);
      },
      Math.min(POLL_MAX, Math.max(POLL_MIN, base)),
    );
  };

  const quotaUntil = (until: number) => {
    stopQuota?.();
    const d = depsOf();
    stopQuota = d.schedule(
      () => {
        stopQuota = null;
        if (view.problem?.kind === "quota") set({ problem: null });
      },
      Math.max(0, until - d.now()),
    );
  };

  const resume = () => {
    if (resumed) return;
    resumed = true;
    const { storage, prismId } = depsOf();
    let id: string | null = null;
    try {
      id = storage?.getItem(slot(prismId)) ?? null;
    } catch {
      id = null;
    }
    if (id && !view.job) void fetchJob(id);
  };

  return {
    getSnapshot: () => view,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    attach: () => {
      attached += 1;
      resume();
      if (attached === 1 && isActive(view.job)) poll(view.job?.retryAfterMs ?? POLL_MIN);
      return () => {
        attached -= 1;
        if (attached === 0) stopPolling();
      };
    },
    setProfile: (profile) => set({ profile }),
    setAudio: (audioFileId) => set({ audioFileId }),
    start: async (version) => {
      if (view.busy || isActive(view.job) || view.problem?.kind === "quota") return;
      const d = depsOf();
      const body = {
        format: "mp4",
        profile: view.profile,
        ...(view.audioFileId ? { audioFileId: view.audioFileId } : {}),
      };
      const sig = JSON.stringify({ version, ...body });
      if (pending?.body !== sig) pending = { body: sig, key: newKey() };
      set({ busy: "starting", problem: null });
      try {
        const job = await d.api.createMotionExport(d.prismId, version, body, pending.key);
        pending = null;
        misses = 0;
        remember(job.id);
        set({ busy: null });
        d.announce(`Exporting v${version}.`);
        settle(job, { ...job, status: "queued" });
      } catch (err) {
        const problem = problemOf(err, d.now());
        set({ busy: null, problem });
        if (problem.kind === "quota") quotaUntil(problem.until);
      }
    },
    cancel: async () => {
      const job = view.job;
      if (!job || !isActive(job) || view.busy) return;
      const d = depsOf();
      set({ busy: "cancelling", problem: null });
      try {
        await d.api.cancelMotionExport(d.prismId, job.id);
      } catch (err) {
        // A job that finished first wins; the refetch below shows which way it went.
        if (!(err instanceof ApiRequestError && err.status === 409)) {
          set({ busy: null, problem: problemOf(err, d.now()) });
          return;
        }
      }
      set({ busy: null });
      await fetchJob(job.id);
    },
    download: async () => {
      const job = view.job;
      if (!job || job.status !== "succeeded" || view.busy) return;
      const d = depsOf();
      if (isExpired(job, d.now())) {
        set({ problem: { kind: "expired" } });
        return;
      }
      set({ busy: "downloading", problem: null });
      try {
        const file = await d.api.downloadMotionExport(d.prismId, job.id);
        d.save(file.blob, file.filename);
        set({ busy: null });
      } catch (err) {
        set({ busy: null, problem: problemOf(err, d.now()) });
      }
    },
    clear: () => {
      if (isActive(view.job)) return;
      remember(null);
      set({ job: null, problem: null });
    },
  };
}

/** One store per Prism for the page's lifetime, so a closed popover keeps following its job. */
const stores = new Map<string, { store: ExportStore; deps: { current: ExportDeps } }>();

export function exportStoreFor(deps: ExportDeps): ExportStore {
  const held = stores.get(deps.prismId);
  if (held) {
    held.deps.current = deps;
    return held.store;
  }
  const ref = { current: deps };
  const store = createExportStore(() => ref.current);
  stores.set(deps.prismId, { store, deps: ref });
  return store;
}
