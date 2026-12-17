// One storyboard card's controller: load the saved storyboard for a chat turn, edit it with the
// server's revision as the guard, and build the draft, polling at the server's pace. A plain store,
// so tests drive it without a DOM.

import { ApiRequestError, type MotionStoryboardDto, type RantaiApi } from "@rantai/api-client";
import { newKey } from "../composer";
import { pausedBy } from "../switches";
import {
  type FieldProblems,
  type StoryboardEdit,
  checkEdit,
  editOf,
  sameEdit,
  wireEdit,
} from "./storyboardModel";

type StoryboardApi = Pick<
  RantaiApi,
  | "listMotionStoryboards"
  | "getMotionStoryboard"
  | "updateMotionStoryboard"
  | "draftMotionStoryboard"
>;

export interface StoryboardDeps {
  api: StoryboardApi;
  chatId: string;
  /** The stored assistant message the storyboard came from. */
  messageId: string;
  ordinal: number;
  schedule: (run: () => void, ms: number) => () => void;
  announce: (message: string) => void;
  /** Opens the built film: version 1 of a new Motion Prism. */
  openPrism: (prismId: string, version: number) => void;
}

export type StoryboardProblem =
  | { kind: "conflict"; latest: MotionStoryboardDto | null }
  | { kind: "locked" }
  | { kind: "invalid" }
  | { kind: "denied" }
  | { kind: "offline" }
  /** The server turned drafting off; the storyboard and its edits stay. */
  | { kind: "paused" };

export type StoryboardLoad = "loading" | "ready" | "missing" | "error";

export interface StoryboardView {
  load: StoryboardLoad;
  board: MotionStoryboardDto | null;
  /** The creator's unsaved edit; null while only viewing. */
  edit: StoryboardEdit | null;
  dirty: boolean;
  busy: "saving" | "drafting" | null;
  /** Local checks plus the server's field errors, by JSON Pointer. */
  problems: FieldProblems;
  problem: StoryboardProblem | null;
}

export interface StoryboardStore {
  getSnapshot: () => StoryboardView;
  subscribe: (listener: () => void) => () => void;
  /** Polls a building draft only while a card is mounted. */
  attach: () => () => void;
  reload: () => Promise<void>;
  startEdit: () => void;
  change: (next: StoryboardEdit) => void;
  cancelEdit: () => void;
  save: () => Promise<boolean>;
  createDraft: () => Promise<void>;
  /** After a revision conflict: drop my edit and show what was saved. */
  takeLatest: () => void;
  /** After a revision conflict: save my edit over the latest revision, deliberately. */
  keepMine: () => Promise<void>;
}

const POLL_MIN = 800;
const POLL_MAX = 10_000;
const POLL_DEFAULT = 1500;

function problemOf(err: unknown): StoryboardProblem {
  if (pausedBy(err, "authoring")) return { kind: "paused" };
  if (!(err instanceof ApiRequestError)) return { kind: "offline" };
  if (err.code === "prism_conflict") return { kind: "conflict", latest: null };
  if (err.code === "conflict") return { kind: "locked" };
  if (err.status === 403 || err.status === 404) return { kind: "denied" };
  if (err.status === 400) return { kind: "invalid" };
  return { kind: "offline" };
}

function fieldProblems(err: unknown): FieldProblems {
  if (!(err instanceof ApiRequestError)) return {};
  return Object.fromEntries(err.fieldErrors.map((f) => [f.field, f.message]));
}

export function createStoryboardStore(depsOf: () => StoryboardDeps): StoryboardStore {
  let view: StoryboardView = {
    load: "loading",
    board: null,
    edit: null,
    dirty: false,
    busy: null,
    problems: {},
    problem: null,
  };
  const listeners = new Set<() => void>();
  let attached = 0;
  let stopPoll: (() => void) | null = null;
  let misses = 0;
  /** One key per draft request, reused only to retry that same request after a lost reply. */
  let draftSlot: { body: string; key: string } | null = null;

  const set = (patch: Partial<StoryboardView>) => {
    const next = { ...view, ...patch };
    next.dirty =
      next.edit !== null && next.board !== null && !sameEdit(next.edit, editOf(next.board));
    view = next;
    for (const l of listeners) l();
  };

  const stopPolling = () => {
    stopPoll?.();
    stopPoll = null;
  };

  const settle = (board: MotionStoryboardDto, from: string | null) => {
    set({ board, load: "ready" });
    if (board.state === "building") {
      poll(board.retryAfterMs ?? POLL_DEFAULT);
      return;
    }
    stopPolling();
    if (from !== "building") return;
    const d = depsOf();
    if (board.state === "ready" && board.prismId) {
      d.announce(`Draft ready: ${board.title}, version ${board.version ?? 1}.`);
      d.openPrism(board.prismId, board.version ?? 1);
    } else if (board.state === "failed") {
      d.announce("The draft couldn't be built. Your storyboard is unchanged.");
    }
  };

  const poll = (wait: number) => {
    stopPolling();
    if (attached === 0) return;
    const ms = Math.min(POLL_MAX, Math.max(POLL_MIN, wait));
    stopPoll = depsOf().schedule(() => {
      stopPoll = null;
      const d = depsOf();
      const id = view.board?.id;
      if (!id) return;
      void d.api.getMotionStoryboard(d.chatId, id).then(
        (board) => {
          misses = 0;
          settle(board, view.board?.state ?? null);
        },
        (err: unknown) => {
          misses += 1;
          const problem = problemOf(err);
          if (problem.kind === "offline" && misses < 4) poll(wait * 2);
          else set({ problem });
        },
      );
    }, ms);
  };

  const reload = async () => {
    const d = depsOf();
    try {
      const page = await d.api.listMotionStoryboards(d.chatId, d.messageId);
      const board = page.data.find((b) => b.ordinal === d.ordinal) ?? null;
      if (!board) {
        set({ load: "missing" });
        return;
      }
      settle(board, null);
    } catch (err) {
      set({ load: problemOf(err).kind === "denied" ? "missing" : "error" });
    }
  };

  const put = async (edit: StoryboardEdit, revision: number): Promise<boolean> => {
    const d = depsOf();
    const board = view.board;
    if (!board) return false;
    set({ busy: "saving", problem: null, problems: {} });
    try {
      const saved = await d.api.updateMotionStoryboard(d.chatId, board.id, {
        expectedRevision: revision,
        ...wireEdit(edit),
      });
      set({ board: saved, edit: null, busy: null });
      d.announce("Storyboard saved.");
      return true;
    } catch (err) {
      const problem = problemOf(err);
      if (problem.kind === "conflict" || problem.kind === "locked") {
        // The edit stays on screen; what changed underneath is fetched so the person can compare.
        const latest = await d.api.getMotionStoryboard(d.chatId, board.id).catch(() => null);
        set({
          busy: null,
          problem: problem.kind === "conflict" ? { kind: "conflict", latest } : problem,
          ...(problem.kind === "locked" && latest ? { board: latest, edit: null } : {}),
        });
        if (problem.kind === "locked" && latest) settle(latest, null);
        return false;
      }
      set({ busy: null, problem, problems: fieldProblems(err) });
      return false;
    }
  };

  const save = async () => {
    const { edit, board } = view;
    if (!edit || !board || view.busy) return false;
    const problems = checkEdit(edit);
    if (Object.keys(problems).length > 0) {
      set({ problems, problem: { kind: "invalid" } });
      return false;
    }
    if (!view.dirty) {
      set({ edit: null, problems: {}, problem: null });
      return true;
    }
    return put(edit, board.revision);
  };

  const createDraft = async () => {
    if (view.busy) return;
    if (view.edit && !(await save())) return;
    const board = view.board;
    if (!board || (board.state !== "draft" && board.state !== "failed")) return;
    const d = depsOf();
    const signature = JSON.stringify({ expectedRevision: board.revision });
    if (draftSlot?.body !== signature) draftSlot = { body: signature, key: newKey() };
    set({ busy: "drafting", problem: null });
    try {
      const building = await d.api.draftMotionStoryboard(
        d.chatId,
        board.id,
        board.revision,
        draftSlot.key,
      );
      draftSlot = null;
      misses = 0;
      set({ busy: null });
      d.announce("Building the draft.");
      settle(building, board.state);
    } catch (err) {
      const problem = problemOf(err);
      set({
        busy: null,
        problem: problem.kind === "conflict" ? { kind: "conflict", latest: null } : problem,
      });
      if (problem.kind === "conflict" || problem.kind === "locked") await reload();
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
      if (attached === 1 && view.board?.state === "building") {
        poll(view.board.retryAfterMs ?? POLL_DEFAULT);
      }
      return () => {
        attached -= 1;
        if (attached === 0) stopPolling();
      };
    },
    reload,
    startEdit: () => {
      const b = view.board;
      if (!b || (b.state !== "draft" && b.state !== "failed") || view.edit) return;
      set({ edit: editOf(b), problems: {}, problem: null });
    },
    change: (next) => {
      // A shown error goes once its field is fixed; nothing new is flagged until the next save.
      const local = checkEdit(next);
      const problems = Object.fromEntries(
        Object.keys(view.problems).flatMap((k) => (local[k] ? [[k, local[k]]] : [])),
      );
      set({ edit: next, problems });
    },
    cancelEdit: () => set({ edit: null, problems: {}, problem: null }),
    save,
    createDraft,
    takeLatest: () => {
      const latest = view.problem?.kind === "conflict" ? view.problem.latest : null;
      set({ ...(latest ? { board: latest } : {}), edit: null, problem: null, problems: {} });
      if (!latest) void reload();
    },
    keepMine: async () => {
      const latest = view.problem?.kind === "conflict" ? view.problem.latest : null;
      const edit = view.edit;
      if (!latest || !edit) return;
      set({ board: latest });
      await put(edit, latest.revision);
    },
  };
}
