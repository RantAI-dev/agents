// One Prism's MP4 export: start a job for a saved version, follow it at the server's pace, cancel
// it and download the file through the authenticated API. The store outlives the popover that
// shows it, so closing the menu never loses a running job. The server's export list is the only
// record: a reload resumes whatever it reports as running and shows the recent finished files.

import {
  ApiRequestError,
  type MotionExportDto,
  type MotionExportProfile,
  type RantaiApi,
} from "@rantai/api-client";
import { newKey } from "../composer";
import { pausedBy } from "../switches";
import { isActive, isExpired } from "./exportModel";

type ExportApi = Pick<
  RantaiApi,
  | "createMotionExport"
  | "getMotionExport"
  | "cancelMotionExport"
  | "downloadMotionExport"
  | "listMotionExports"
>;

export interface ExportDeps {
  api: ExportApi;
  prismId: string;
  schedule: (run: () => void, ms: number) => () => void;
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
  | { kind: "audio" }
  | { kind: "busy" }
  | { kind: "offline" }
  /** The server turned export off; finished files stay listed. */
  | { kind: "paused" };

export interface ExportView {
  profile: MotionExportProfile;
  audioFileId: string | null;
  /** The picked file's name, kept so the menu names it even before its page is listed again. */
  audioName: string | null;
  /** The job this tab follows: one it started, or the running one the server's list reported. */
  job: MotionExportDto | null;
  busy: "starting" | "cancelling" | null;
  /** The job whose file is being fetched. */
  downloading: string | null;
  problem: ExportProblem | null;
  /** Finished exports from the server's list, newest first; never the followed `job`. */
  recent: readonly MotionExportDto[];
  history: "idle" | "loading" | "ready" | "error";
}

export interface ExportStore {
  getSnapshot: () => ExportView;
  subscribe: (listener: () => void) => () => void;
  attach: () => () => void;
  setProfile: (profile: MotionExportProfile) => void;
  setAudio: (fileId: string | null, name?: string | null) => void;
  start: (version: number) => Promise<void>;
  cancel: () => Promise<void>;
  download: (jobId: string) => Promise<void>;
  /** Asks the server's list again after it failed to load. */
  reloadHistory: () => Promise<void>;
  /** Clears a finished job so another export can start. */
  clear: () => void;
}

const POLL_MIN = 1000;
const POLL_MAX = 15_000;
const HIDDEN_FACTOR = 4;
/** Recent finished files shown under the panel. */
export const RECENT = 5;

function problemOf(err: unknown, now: number): ExportProblem {
  if (pausedBy(err, "export")) return { kind: "paused" };
  if (!(err instanceof ApiRequestError)) return { kind: "offline" };
  if (err.code === "rate_limited")
    return { kind: "quota", until: now + (err.retryAfterMs ?? 30_000) };
  if (err.status === 403) return { kind: "denied" };
  if (err.status === 404) return { kind: "expired" };
  if (err.status === 409) return { kind: "busy" };
  if (err.status === 400) return { kind: "invalid" };
  return { kind: "offline" };
}

/** Finished jobs worth listing: the caller's cancelled requests never come back from the server. */
const finished = (jobs: readonly MotionExportDto[], except: string | undefined) =>
  jobs.filter((j) => !isActive(j) && j.status !== "cancelled" && j.id !== except).slice(0, RECENT);

export function createExportStore(depsOf: () => ExportDeps): ExportStore {
  let view: ExportView = {
    profile: "proof720",
    audioFileId: null,
    audioName: null,
    job: null,
    busy: null,
    downloading: null,
    problem: null,
    recent: [],
    history: "idle",
  };
  const listeners = new Set<() => void>();
  let attached = 0;
  let stopPoll: (() => void) | null = null;
  let stopQuota: (() => void) | null = null;
  let misses = 0;
  /** One key per logical request, reused only to retry that same request after a lost reply. */
  let pending: { body: string; key: string } | null = null;

  const set = (patch: Partial<ExportView>) => {
    view = { ...view, ...patch };
    for (const l of listeners) l();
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
        // A job that is gone or no longer ours is dropped, not retried.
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

  const loadHistory = async () => {
    const d = depsOf();
    set({ history: "loading" });
    try {
      // One more than shown: at most one of the caller's jobs runs at a time (per-editor quota).
      const page = await d.api.listMotionExports(d.prismId, { limit: RECENT + 1 });
      const running = page.data.find((j) => isActive(j)) ?? null;
      // A job this tab already follows (started while the list loaded) wins over the list's copy.
      if (!view.job && running) {
        misses = 0;
        set({ job: running });
        poll(running.retryAfterMs ?? POLL_MIN);
      }
      set({ recent: finished(page.data, view.job?.id), history: "ready" });
    } catch {
      set({ history: "error" });
    }
  };

  return {
    getSnapshot: () => view,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    attach: () => {
      attached += 1;
      // Reopening the menu asks again after a failed load.
      if (view.history === "idle" || view.history === "error") void loadHistory();
      if (attached === 1 && isActive(view.job)) poll(view.job?.retryAfterMs ?? POLL_MIN);
      return () => {
        attached -= 1;
        if (attached === 0) stopPolling();
      };
    },
    setProfile: (profile) => set({ profile }),
    setAudio: (audioFileId, audioName = null) =>
      set({
        audioFileId,
        audioName: audioFileId ? audioName : null,
        problem: view.problem?.kind === "audio" ? null : view.problem,
      }),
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
        set({ busy: null, recent: view.recent.filter((j) => j.id !== job.id) });
        d.announce(`Exporting v${version}.`);
        settle(job, { ...job, status: "queued" });
      } catch (err) {
        const problem = problemOf(err, d.now());
        if (problem.kind === "expired" && body.audioFileId) {
          // The version on screen exists, so a miss with audio picked is that file: expired or gone.
          set({ busy: null, problem: { kind: "audio" }, audioFileId: null, audioName: null });
          return;
        }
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
    download: async (jobId) => {
      const job = [view.job, ...view.recent].find((j) => j?.id === jobId);
      if (!job || job.status !== "succeeded" || view.downloading) return;
      const d = depsOf();
      if (isExpired(job, d.now())) {
        set({ problem: { kind: "expired" } });
        return;
      }
      set({ downloading: job.id, problem: null });
      try {
        const file = await d.api.downloadMotionExport(d.prismId, job.id);
        d.save(file.blob, file.filename);
        set({ downloading: null });
      } catch (err) {
        set({ downloading: null, problem: problemOf(err, d.now()) });
      }
    },
    reloadHistory: () => loadHistory(),
    clear: () => {
      const job = view.job;
      if (isActive(job)) return;
      // The finished job joins the list it would come back in after a reload.
      const recent = job ? finished([job, ...view.recent], undefined) : view.recent;
      set({ job: null, problem: null, recent });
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
