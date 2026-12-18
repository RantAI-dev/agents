// One review controller for a Motion Prism: the threads and composer (reviewStore), asking the agent
// to revise (reviseStore) and direct edits (editStore), read as a single snapshot by the player
// and the review column. The core's snapshot feeds the other two, so they never read stale views.

import type { PrismVersionDto } from "@rantai/api-client";
import { type EditStore, type MotionEditor, createEditStore } from "./editStore";
import {
  type ReviewCore,
  type ReviewDeps,
  type ReviewInputs,
  type ReviewStore,
  createReviewStore,
} from "./reviewStore";
import {
  type MotionRevise,
  type ReviseDeps,
  type ReviseStore,
  createReviseStore,
} from "./reviseStore";
import {
  type MotionSwitches,
  PAUSED_COPY,
  motionSwitches,
  subscribeMotionSwitches,
} from "./switches";

export type MotionReview = ReviewCore & {
  revise: MotionRevise;
  editor: MotionEditor;
  /** The server's switches: with review off nothing new is pinned; threads stay readable. */
  switches: MotionSwitches;
};

export interface MotionReviewDeps
  extends ReviewDeps,
    Pick<ReviseDeps, "sendToChat" | "refreshChat"> {
  /** Fetch the Prism again and show its latest version. */
  showLatest: () => void;
  /** A new version was saved here (accepted proposal or direct edit). */
  saved: (version: PrismVersionDto) => void;
  schedule: (run: () => void, ms: number) => () => void;
}

export const timers = (run: () => void, ms: number) => {
  const t = setTimeout(run, ms);
  return () => clearTimeout(t);
};

export interface MotionReviewStore {
  getSnapshot: () => MotionReview;
  subscribe: (listener: () => void) => () => void;
  sync: (inputs: ReviewInputs) => void;
  /** Starts proposal polling while a view is mounted; returns the detach. */
  attach: () => () => void;
  core: ReviewStore;
  revise: ReviseStore;
  edit: EditStore;
}

/** Roots whose reply or re-pin is posting, failed, or typed and not yet posted. */
export function unsettledRoots(c: ReviewCore): Set<string> {
  const out = new Set<string>();
  if (c.replyTo && c.replyStatus.kind !== "editing") out.add(c.replyTo);
  if (c.draft?.repin) out.add(c.draft.repin.rootId);
  for (const v of c.views) {
    if (v.root.status === "open" && c.replyDraft(v.root.id).text.trim()) out.add(v.root.id);
  }
  return out;
}

export function createMotionReviewStore(
  depsOf: () => MotionReviewDeps,
  initial: ReviewInputs,
): MotionReviewStore {
  const core = createReviewStore(depsOf, initial);
  let inputs = initial;
  const check = () => (inputs.engine.status === "ready" ? inputs.engine.check : null);
  const derived = () => {
    const c = core.getSnapshot();
    return {
      unsettled: unsettledRoots(c),
      enabled: inputs.enabled,
      canEdit: inputs.canEdit,
      version: c.version,
      latest: c.latest,
      sceneFor: c.sceneFor,
      check: check(),
      stamp: c,
    };
  };
  const shared = () => {
    const d = depsOf();
    return {
      api: d.api,
      prismId: d.prismId,
      announce: d.announce,
      showLatest: d.showLatest,
      saved: d.saved,
    };
  };
  const first = derived();
  const revise = createReviseStore(
    () => ({
      ...shared(),
      sendToChat: depsOf().sendToChat,
      refreshChat: depsOf().refreshChat,
      reloadComments: depsOf().reload,
      schedule: depsOf().schedule,
    }),
    { ...first, views: core.getSnapshot().views },
  );
  const edit = createEditStore(shared, first);

  /** Starting a pin while review is paused says why instead; a draft already open is kept. */
  const unlessPaused =
    <A extends unknown[]>(run: (...args: A) => void) =>
    (...args: A) => {
      if (motionSwitches().review) run(...args);
      else depsOf().announce(PAUSED_COPY.review);
    };

  let last: {
    c: ReviewCore;
    r: MotionRevise;
    e: MotionEditor;
    s: MotionSwitches;
    merged: MotionReview;
  } | null = null;
  const getSnapshot = (): MotionReview => {
    let c = core.getSnapshot();
    let d = derived();
    revise.sync({ ...d, views: c.views });
    edit.sync(d);
    let e = edit.getSnapshot();
    // Unsaved inspector edits change the shown cut; a saved-cut proof cannot stand in for them.
    const unsaved = e.ops.length > 0;
    if ((inputs.unsavedEdits ?? false) !== unsaved) {
      core.sync({ ...inputs, unsavedEdits: unsaved });
      inputs = { ...inputs, unsavedEdits: unsaved };
      c = core.getSnapshot();
      d = derived();
      revise.sync({ ...d, views: c.views });
      edit.sync(d);
      e = edit.getSnapshot();
    }
    const r = revise.getSnapshot();
    const s = motionSwitches();
    if (last && last.c === c && last.r === r && last.e === e && last.s === s) return last.merged;
    const pins = {
      compose: unlessPaused(c.compose),
      capture: unlessPaused(c.capture),
      startRepin: unlessPaused(c.startRepin),
    };
    last = { c, r, e, s, merged: { ...c, ...pins, revise: r, editor: e, switches: s } };
    return last.merged;
  };

  return {
    getSnapshot,
    subscribe: (listener) => {
      const offs = [
        core.subscribe(listener),
        revise.subscribe(listener),
        edit.subscribe(listener),
        subscribeMotionSwitches(listener),
      ];
      return () => {
        for (const off of offs) off();
      };
    },
    sync: (next) => {
      inputs = next;
      core.sync(next);
    },
    attach: () => revise.attach(),
    core,
    revise,
    edit,
  };
}
