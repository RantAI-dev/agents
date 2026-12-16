// Binds the review store to a Prism canvas: the store reads this render's comments and version and
// calls back into the canvas (announce, open the review column, switch version).

import type { PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { useRef, useState, useSyncExternalStore } from "react";
import type { PrismCommentsController } from "../usePrismComments";
import { browserStore } from "./composer";
import { useMotionEngine } from "./engine";
import {
  type MotionReview,
  type ReviewDeps,
  type ReviewInputs,
  createReviewStore,
} from "./reviewStore";

export type { MotionReview, PendingNote, PlayerCommand } from "./reviewStore";

interface Options {
  enabled: boolean;
  api: RantaiApi;
  prismId: string;
  version: number;
  versions: readonly PrismVersionDto[];
  cmt: PrismCommentsController;
  onSelectVersion: (version: number) => void;
  announce: (message: string) => void;
  /** Opens the review column when the player starts a comment. */
  reveal: () => void;
}

const storage = browserStore();

export function useMotionReview(o: Options): MotionReview {
  const latest = useRef(o);
  latest.current = o;
  const engine = useMotionEngine();
  const inputs: ReviewInputs = {
    enabled: o.enabled,
    version: o.version,
    versions: o.versions,
    comments: o.cmt.comments,
    activeId: o.cmt.activeId,
    canEdit: o.cmt.canResolve,
    engine,
  };
  const make = () => {
    const deps = (): ReviewDeps => {
      const c = latest.current;
      return {
        api: c.api,
        prismId: c.prismId,
        storage,
        announce: c.announce,
        reveal: c.reveal,
        selectVersion: c.onSelectVersion,
        accept: c.cmt.accept,
        reload: c.cmt.reload,
        setActiveId: c.cmt.setActiveId,
        setStatus: c.cmt.setStatus,
      };
    };
    return { prismId: o.prismId, store: createReviewStore(deps, inputs) };
  };
  const [held, setHeld] = useState(make);
  let store = held.store;
  // Another Prism in the same canvas gets its own drafts and seen marks.
  if (held.prismId !== o.prismId) {
    const next = make();
    setHeld(next);
    store = next.store;
  }
  store.sync(inputs);
  return useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot);
}
