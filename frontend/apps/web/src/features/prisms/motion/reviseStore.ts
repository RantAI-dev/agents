// Asking the agent to revise a film (spec §6), as a plain store tests drive without a DOM: explicit
// selection, a confirmation naming what the agent may touch, the proposal's lifecycle by polling,
// and acceptance. A stale base or a changed note stops the flow and says so; nothing retargets.

import {
  ApiRequestError,
  type MotionProposalDto,
  type PrismVersionDto,
  type RantaiApi,
} from "@rantai/api-client";
import { newKey } from "./composer";
import type { SceneCheck } from "./engine";
import type { MotionThreadView } from "./reviewModel";
import {
  type Approvals,
  NO_APPROVALS,
  type ReviseScope,
  affectedFrames,
  affectedLayers,
  endedOutcomes,
  isWorking,
  selectionBlock,
  threadRef,
} from "./reviseModel";
import type { MotionScene } from "./scene";
import { pausedBy } from "./switches";

export type ReviseStage =
  | "select"
  | "confirm"
  | "sending"
  | "working"
  | "ready"
  | "accepting"
  | "ended";

export type ReviseProblem =
  /** The film has a newer version than the one being revised. */
  | { kind: "newer" }
  /** A selected note, its placement or the preview changed on the server. */
  | { kind: "changed" }
  | { kind: "denied" }
  | { kind: "invalid" }
  /** The request may not have arrived; the same key makes a retry safe. */
  | { kind: "offline" }
  /** The server turned agent edits off; versions stay viewable. */
  | { kind: "paused" };

/** What the comparison plays: the base version beside the candidate the engine checked. */
export interface CompareView {
  proposalId: string;
  baseVersion: number;
  nextVersion: number;
  before: MotionScene;
  after: SceneCheck;
  frames: [number, number][];
  layers: string[];
}

export interface MotionRevise {
  /** Editors on a motion film may ask; everyone else never sees the controls. */
  available: boolean;
  stage: ReviseStage;
  chosen: readonly string[];
  blockOf: (rootId: string) => string | null;
  scope: ReviseScope;
  approvals: Approvals;
  instruction: string;
  proposal: MotionProposalDto | null;
  resolve: ReadonlySet<string>;
  problem: ReviseProblem | null;
  compare: CompareView | null;
  toggle: (rootId: string) => void;
  clear: () => void;
  review: () => void;
  back: () => void;
  setScope: (scope: ReviseScope) => void;
  setApproval: (key: keyof Approvals, on: boolean) => void;
  setInstruction: (text: string) => void;
  submit: () => Promise<void>;
  cancel: () => Promise<void>;
  discard: () => Promise<void>;
  toggleResolve: (rootId: string) => void;
  accept: () => Promise<void>;
  /** After a newer version appeared: drop this preview and start from the latest version. */
  restart: () => Promise<void>;
  /** Leaves an ended or failed proposal and returns to the threads, keeping the selection. */
  backToSelection: () => void;
}

export interface ReviseInputs {
  enabled: boolean;
  canEdit: boolean;
  version: number;
  latest: number;
  views: readonly MotionThreadView[];
  sceneFor: (version: number) => MotionScene | null;
  /** The engine's verdict on a candidate body; null while the engine is not ready. */
  check: ((body: string) => SceneCheck) | null;
  /** Changes whenever the review does, so thread views and scenes are read again. */
  stamp: unknown;
}

export interface ReviseDeps {
  api: RantaiApi;
  prismId: string;
  announce: (message: string) => void;
  reloadComments: () => Promise<void>;
  /** Fetch the Prism again and show its latest version. */
  showLatest: () => void;
  saved: (version: PrismVersionDto) => void;
  schedule: (run: () => void, ms: number) => () => void;
}

const POLL_MIN = 500;
const POLL_MAX = 10_000;
const POLL_DEFAULT = 1500;

interface State {
  stage: ReviseStage;
  chosen: string[];
  scope: ReviseScope;
  approvals: Approvals;
  instruction: string;
  proposal: MotionProposalDto | null;
  resolve: Set<string>;
  problem: ReviseProblem | null;
}

const INITIAL: State = {
  stage: "select",
  chosen: [],
  scope: "target_in_scene",
  approvals: NO_APPROVALS,
  instruction: "",
  proposal: null,
  resolve: new Set(),
  problem: null,
};

function problemOf(err: unknown): ReviseProblem {
  if (pausedBy(err, "proposals")) return { kind: "paused" };
  if (!(err instanceof ApiRequestError)) return { kind: "offline" };
  if (err.code === "prism_conflict") return { kind: "newer" };
  if (err.status === 409) return { kind: "changed" };
  if (err.status === 401 || err.status === 403 || err.status === 404) return { kind: "denied" };
  if (err.status === 400) return { kind: "invalid" };
  return { kind: "offline" };
}

/** A retried click reuses its key only for the identical request, so the server replays it. */
function keyFor(slot: { key: string; body: string } | null, body: unknown) {
  const text = JSON.stringify(body);
  return slot?.body === text ? slot : { key: newKey(), body: text };
}

export function createReviseStore(depsOf: () => ReviseDeps, initial: ReviseInputs) {
  let s: State = INITIAL;
  let inputs = initial;
  let snapshot: MotionRevise | null = null;
  let createSlot: { key: string; body: string } | null = null;
  let acceptSlot: { key: string; body: string } | null = null;
  let stopPoll: (() => void) | null = null;
  let attached = 0;
  const listeners = new Set<() => void>();
  const deps = depsOf;

  const set = (patch: Partial<State>) => {
    s = { ...s, ...patch };
    snapshot = null;
    for (const l of [...listeners]) l();
  };
  const viewOf = (id: string) => inputs.views.find((v) => v.root.id === id);
  const chosenSet = () => new Set(s.chosen);
  const blockOf = (id: string) => {
    const view = viewOf(id);
    if (!view) return "This note is gone";
    return selectionBlock(view, {
      onLatest: inputs.version === inputs.latest,
      chosen: chosenSet(),
    });
  };
  /** Only notes that are still visible and selectable travel; nothing hidden is ever sent. */
  const effective = () =>
    s.chosen.filter((id) => {
      const view = viewOf(id);
      const onLatest = inputs.version === inputs.latest;
      return view && selectionBlock(view, { onLatest, chosen: chosenSet() }) === null;
    });

  const stopPolling = () => {
    stopPoll?.();
    stopPoll = null;
  };

  const settle = (proposal: MotionProposalDto) => {
    if (isWorking(proposal.state)) {
      set({ proposal, stage: "working" });
      return true;
    }
    if (proposal.state === "ready") {
      const addressed = proposal.outcomes
        .filter((o) => o.result === "addressed")
        .map((o) => o.rootId);
      set({ proposal, stage: "ready", resolve: new Set(addressed), problem: null });
      deps().announce("Preview ready. Compare Before and After.");
    } else if (proposal.state === "accepted" && proposal.acceptedVersion) {
      set({ ...INITIAL, problem: null });
      deps().showLatest();
    } else {
      // An ended run keeps only what can still be true of it; nothing it planned was applied.
      set({ proposal: { ...proposal, outcomes: endedOutcomes(proposal) }, stage: "ended" });
    }
    return false;
  };

  let misses = 0;
  const poll = (id: string, wait: number) => {
    stopPolling();
    if (attached === 0) return;
    const ms = Math.min(POLL_MAX, Math.max(POLL_MIN, wait));
    stopPoll = deps().schedule(() => {
      stopPoll = null;
      void deps()
        .api.getMotionProposal(deps().prismId, id)
        .then(
          (p) => {
            misses = 0;
            if (s.proposal?.id !== id || s.stage !== "working") return;
            if (settle(p)) poll(id, p.retryAfterMs ?? wait);
          },
          (err: unknown) => {
            if (s.proposal?.id !== id || s.stage !== "working") return;
            misses += 1;
            const problem = problemOf(err);
            if (problem.kind === "offline" && misses < 4) poll(id, wait * 2);
            else set({ problem });
          },
        );
    }, ms);
  };

  const submit = async () => {
    const chosen = effective();
    if (chosen.length === 0 || s.stage === "sending") return;
    const body = {
      expectedBaseVersion: inputs.version,
      threads: chosen.map((id) => threadRef(viewOf(id) as MotionThreadView)),
      scope: s.scope,
      allowDurationChange: s.approvals.duration,
      allowAssetReplacement: s.approvals.assets,
      allowReparenting: s.approvals.parent,
      ...(s.instruction.trim() ? { instruction: s.instruction.trim() } : {}),
    };
    createSlot = keyFor(createSlot, body);
    set({ stage: "sending", problem: null });
    try {
      const created = await deps().api.createMotionProposal(deps().prismId, body, createSlot.key);
      createSlot = null;
      misses = 0;
      set({
        stage: "working",
        proposal: {
          id: created.id,
          state: created.state,
          baseVersion: inputs.version,
          threads: body.threads,
          operations: [],
          outcomes: [],
          diagnostics: [],
          retryAfterMs: created.retryAfterMs,
        } as unknown as MotionProposalDto,
      });
      poll(created.id, created.retryAfterMs);
    } catch (err) {
      const problem = problemOf(err);
      set({ stage: "confirm", problem });
      if (problem.kind === "changed") await deps().reloadComments();
    }
  };

  const drop = async (announce: string) => {
    const id = s.proposal?.id;
    stopPolling();
    set({ stage: "select", proposal: null, problem: null, resolve: new Set() });
    deps().announce(announce);
    // The local view is already back on the saved cut; the server only forgets the candidate.
    if (id)
      await deps()
        .api.discardMotionProposal(deps().prismId, id)
        .catch(() => undefined);
  };

  const accept = async () => {
    const p = s.proposal;
    if (!p || s.stage !== "ready" || !p.candidateDigest) return;
    const body = {
      expectedBaseVersion: p.baseVersion,
      candidateDigest: p.candidateDigest,
      resolveRootIds: [...s.resolve],
    };
    acceptSlot = keyFor(acceptSlot, { id: p.id, ...body });
    set({ stage: "accepting", problem: null });
    try {
      const version = await deps().api.acceptMotionProposal(
        deps().prismId,
        p.id,
        body,
        acceptSlot.key,
      );
      acceptSlot = null;
      set({ ...INITIAL });
      deps().saved(version);
      await deps().reloadComments();
      deps().announce(`Saved v${version.version}.`);
    } catch (err) {
      // The comparison stays on screen: a refused accept changes nothing (spec §8).
      set({ stage: "ready", problem: problemOf(err) });
    }
  };

  const actions = {
    toggle: (id: string) => {
      if (s.stage !== "select") return;
      if (s.chosen.includes(id)) {
        set({ chosen: s.chosen.filter((c) => c !== id) });
        return;
      }
      const block = blockOf(id);
      if (block) {
        deps().announce(`${block}.`);
        return;
      }
      set({ chosen: [...s.chosen, id] });
    },
    clear: () => set({ chosen: [] }),
    review: () => {
      if (effective().length > 0) set({ stage: "confirm", problem: null });
    },
    back: () => set({ stage: "select", problem: null }),
    setScope: (scope: ReviseScope) => set({ scope }),
    setApproval: (key: keyof Approvals, on: boolean) =>
      set({ approvals: { ...s.approvals, [key]: on } }),
    setInstruction: (instruction: string) => set({ instruction }),
    submit,
    cancel: () => drop("Request cancelled. The film is unchanged."),
    discard: () => drop("Preview discarded. The film and its notes are unchanged."),
    toggleResolve: (id: string) => {
      const resolve = new Set(s.resolve);
      if (!resolve.delete(id)) resolve.add(id);
      set({ resolve });
    },
    accept,
    restart: async () => {
      const id = s.proposal?.id;
      stopPolling();
      set({ stage: "select", proposal: null, problem: null, resolve: new Set() });
      deps().showLatest();
      if (id)
        await deps()
          .api.discardMotionProposal(deps().prismId, id)
          .catch(() => undefined);
    },
    backToSelection: () => {
      stopPolling();
      set({ stage: "select", proposal: null, problem: null, resolve: new Set() });
    },
  };

  function compareView(): CompareView | null {
    const p = s.proposal;
    if (!p || (s.stage !== "ready" && s.stage !== "accepting")) return null;
    if (inputs.version !== p.baseVersion || !p.candidateBody || !inputs.check) return null;
    const before = inputs.sceneFor(p.baseVersion);
    if (!before) return null;
    return {
      proposalId: p.id,
      baseVersion: p.baseVersion,
      nextVersion: inputs.latest + 1,
      before,
      after: inputs.check(p.candidateBody),
      frames: affectedFrames(p),
      layers: affectedLayers(p),
    };
  }

  function build(): MotionRevise {
    return {
      ...actions,
      available: inputs.enabled && inputs.canEdit,
      stage: s.stage,
      chosen: effective(),
      blockOf,
      scope: s.scope,
      approvals: s.approvals,
      instruction: s.instruction,
      proposal: s.proposal,
      resolve: s.resolve,
      problem: s.problem,
      compare: compareView(),
    };
  }

  return {
    getSnapshot: () => {
      snapshot ??= build();
      return snapshot;
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    sync: (next: ReviseInputs) => {
      if (next.version !== inputs.version && s.stage === "select" && s.chosen.length > 0) {
        // A selection made on one cut never travels to another.
        s = { ...s, chosen: [] };
      }
      if (next.stamp === inputs.stamp && next.enabled === inputs.enabled) return;
      inputs = next;
      snapshot = null;
    },
    /** Polls only while a view is mounted; StrictMode remounts resume where it stopped. */
    attach: () => {
      attached += 1;
      const p = s.proposal;
      if (attached === 1 && p && s.stage === "working") poll(p.id, p.retryAfterMs ?? POLL_DEFAULT);
      return () => {
        attached -= 1;
        if (attached === 0) stopPolling();
      };
    },
  };
}

export type ReviseStore = ReturnType<typeof createReviseStore>;
