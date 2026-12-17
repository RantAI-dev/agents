// Asking the agent to revise a film (spec §6), as a plain store tests drive without a DOM: explicit
// selection, a confirmation naming what the agent may touch, the proposal's lifecycle by polling,
// and acceptance. A stale base or a changed note stops the flow and says so; nothing retargets.

import {
  ApiRequestError,
  type MotionProposalDto,
  type MotionProposalThreadRef,
  type PrismVersionDto,
  type RantaiApi,
} from "@rantai/api-client";
import { newKey } from "./composer";
import type { SceneCheck } from "./engine";
import { type MotionThreadView, type ThreadFilter, shownBy } from "./reviewModel";
import {
  type Approvals,
  NO_APPROVALS,
  type ReviseScope,
  affectedFrames,
  affectedLayers,
  eligibleRoots,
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

/** The stable comparison build key: one proposal's candidate is one immutable build. */
export const proposalCompareBuildKey = (prismId: string, proposalId: string) =>
  `${prismId}:proposal:${proposalId}`;

/** Proof that this candidate's exact After frame was actually visible on screen. */
export interface AfterAcknowledgement {
  proposalId: string;
  candidateDigest: string;
  baseVersion: number;
  nextVersion: number;
  buildKey: string;
  generation: number;
  frame: number;
  exact: boolean;
  visible: boolean;
}

/** What the comparison plays: the base version beside the candidate the engine checked. */
export interface CompareView {
  proposalId: string;
  baseVersion: number;
  nextVersion: number;
  candidateDigest: string;
  /** The server's validated lineage from `baseVersion` to this candidate; null never infers. */
  lineage: unknown;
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
  /** True once this candidate's exact After frame is the visible picture on screen. */
  afterVerified: boolean;
  toggle: (rootId: string) => void;
  clear: () => void;
  /** The drawer's filter: the selection is cut to what it shows; an open confirmation closes. */
  setFilter: (filter: ThreadFilter) => void;
  review: () => void;
  back: () => void;
  setScope: (scope: ReviseScope) => void;
  setApproval: (key: keyof Approvals, on: boolean) => void;
  setInstruction: (text: string) => void;
  submit: () => Promise<void>;
  cancel: () => Promise<void>;
  discard: () => Promise<void>;
  toggleResolve: (rootId: string) => void;
  /** Records the visible exact After presentation; mismatched or stale proofs are ignored. */
  acknowledgeAfter: (proof: AfterAcknowledgement) => void;
  /** Clears the acknowledgement when the comparison invalidates its presentation. */
  invalidateAfter: (proposalId?: string) => void;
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
  /** Roots with a reply or re-pin posting, failed, or typed and not posted. */
  unsettled: ReadonlySet<string>;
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
  filter: ThreadFilter;
  /** What the confirmation showed; a request carries exactly these or nothing. */
  confirmed: MotionProposalThreadRef[] | null;
  /** The visible exact After slot a person already inspected for this candidate. */
  after: AfterAcknowledgement | null;
}

const INITIAL: State = {
  stage: "select",
  chosen: [],
  filter: "open",
  confirmed: null,
  scope: "target_in_scene",
  approvals: NO_APPROVALS,
  instruction: "",
  proposal: null,
  resolve: new Set(),
  problem: null,
  after: null,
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
  const onLatest = () => inputs.version === inputs.latest;
  const eligible = () =>
    new Set(
      eligibleRoots(inputs.views, {
        filter: s.filter,
        onLatest: onLatest(),
        unsettled: inputs.unsettled,
      }),
    );
  const blockOf = (id: string) => {
    const view = viewOf(id);
    if (!view) return "This note is gone";
    return selectionBlock(view, {
      onLatest: onLatest(),
      chosen: new Set(s.chosen),
      visible: shownBy(s.filter, view),
      unsettled: inputs.unsettled.has(id),
    });
  };
  /** The selection cut to the eligible set: nothing hidden, pending or unsaved ever travels. */
  const effective = () => {
    const ok = eligible();
    return s.chosen.filter((id) => ok.has(id));
  };
  const refsNow = () => effective().map((id) => threadRef(viewOf(id) as MotionThreadView));
  const sameRefs = (
    a: readonly MotionProposalThreadRef[],
    b: readonly MotionProposalThreadRef[] | null,
  ) =>
    b !== null &&
    a.length === b.length &&
    a.every((r, i) => {
      const o = b[i];
      return (
        o !== undefined &&
        r.rootId === o.rootId &&
        r.threadRevision === o.threadRevision &&
        r.placementRevision === o.placementRevision
      );
    });

  /** Whether a proof names exactly this candidate's current visible exact After slot. */
  const proofMatches = (
    proof: AfterAcknowledgement,
    p: MotionProposalDto | null,
    current: ReviseInputs = inputs,
  ): boolean => {
    if (!p || !p.candidateDigest || p.state !== "ready") return false;
    if (current.version !== p.baseVersion) return false;
    return (
      proof.proposalId === p.id &&
      proof.candidateDigest === p.candidateDigest &&
      proof.baseVersion === p.baseVersion &&
      proof.nextVersion === p.baseVersion + 1 &&
      proof.buildKey === proposalCompareBuildKey(deps().prismId, p.id) &&
      proof.exact === true &&
      proof.visible === true &&
      Number.isSafeInteger(proof.generation) &&
      proof.generation > 0 &&
      Number.isSafeInteger(proof.frame) &&
      proof.frame >= 0
    );
  };
  const verifiedFor = (
    p: MotionProposalDto | null,
    current: ReviseInputs = inputs,
    after = s.after,
  ) => after !== null && proofMatches(after, p, current);

  const stopPolling = () => {
    stopPoll?.();
    stopPoll = null;
  };

  const settle = (proposal: MotionProposalDto) => {
    if (isWorking(proposal.state)) {
      set({ proposal, stage: "working", after: null });
      return true;
    }
    if (proposal.state === "ready") {
      const addressed = proposal.outcomes
        .filter((o) => o.result === "addressed")
        .map((o) => o.rootId);
      set({
        proposal,
        stage: "ready",
        resolve: new Set(addressed),
        problem: null,
        after: null,
      });
      deps().announce("Preview ready. Compare Before and After.");
    } else if (proposal.state === "accepted" && proposal.acceptedVersion) {
      set({ ...INITIAL, filter: s.filter });
      deps().showLatest();
    } else {
      // An ended run keeps only what can still be true of it; nothing it planned was applied.
      set({
        proposal: { ...proposal, outcomes: endedOutcomes(proposal) },
        stage: "ended",
        after: null,
      });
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
    if (s.stage !== "confirm") return;
    const threads = refsNow();
    if (threads.length === 0) {
      set({ stage: "select", chosen: [], confirmed: null, problem: null });
      return;
    }
    // Anything that moved since the confirmation was drawn is shown again before it can travel.
    if (!sameRefs(threads, s.confirmed)) {
      set({ chosen: effective(), confirmed: threads, problem: { kind: "changed" } });
      deps().announce("A selected note changed. Check the list, then ask again.");
      return;
    }
    const body = {
      expectedBaseVersion: inputs.version,
      threads,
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
        after: null,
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
    set({ stage: "select", proposal: null, problem: null, resolve: new Set(), after: null });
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
    if (!verifiedFor(p)) return;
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
      set({ ...INITIAL, filter: s.filter });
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
      set({ chosen: [...effective(), id] });
    },
    clear: () => set({ chosen: [] }),
    setFilter: (filter: ThreadFilter) => {
      if (filter === s.filter) return;
      s = { ...s, filter };
      const chosen = effective();
      if (s.stage === "confirm") {
        set({ chosen, stage: "select", confirmed: null, problem: null });
        deps().announce("The filter changed. Check the selection, then preview again.");
      } else set({ chosen });
    },
    review: () => {
      const confirmed = refsNow();
      if (confirmed.length > 0) {
        set({ stage: "confirm", chosen: effective(), confirmed, problem: null });
      }
    },
    back: () => set({ stage: "select", confirmed: null, problem: null }),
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
    acknowledgeAfter: (proof: AfterAcknowledgement) => {
      if (s.stage !== "ready" || !proofMatches(proof, s.proposal, inputs)) return;
      const known = s.after;
      if (
        known &&
        known.proposalId === proof.proposalId &&
        known.candidateDigest === proof.candidateDigest &&
        known.baseVersion === proof.baseVersion &&
        known.nextVersion === proof.nextVersion &&
        known.buildKey === proof.buildKey &&
        known.generation === proof.generation &&
        known.frame === proof.frame &&
        known.exact === proof.exact &&
        known.visible === proof.visible
      ) {
        return;
      }
      set({ after: proof });
    },
    invalidateAfter: (proposalId?: string) => {
      if (!s.after) return;
      if (
        proposalId !== undefined &&
        s.after.proposalId !== proposalId &&
        s.proposal?.id !== proposalId
      ) {
        return;
      }
      set({ after: null });
    },
    accept,
    restart: async () => {
      const id = s.proposal?.id;
      stopPolling();
      set({ stage: "select", proposal: null, problem: null, resolve: new Set(), after: null });
      deps().showLatest();
      if (id)
        await deps()
          .api.discardMotionProposal(deps().prismId, id)
          .catch(() => undefined);
    },
    backToSelection: () => {
      stopPolling();
      set({ stage: "select", proposal: null, problem: null, resolve: new Set(), after: null });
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
      nextVersion: p.baseVersion + 1,
      candidateDigest: p.candidateDigest ?? "",
      lineage: p.lineage ?? null,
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
      afterVerified: verifiedFor(s.proposal),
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
      if (s.after && !proofMatches(s.after, s.proposal, next)) s = { ...s, after: null };
      snapshot = null;
      // A note that left the eligible set leaves the selection; it is not restored later.
      if (s.stage === "select") s = { ...s, chosen: effective() };
      else if (s.stage === "confirm" && !s.problem && !sameRefs(refsNow(), s.confirmed)) {
        s = { ...s, problem: { kind: "changed" } };
      }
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
