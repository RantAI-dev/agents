// Binds the review store to a Prism canvas: the store reads this render's comments and version and
// calls back into the canvas (announce, open the review column, switch version).

import type { PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { PrismChat, SendProposal } from "../prismChat";
import type { PrismCommentsController } from "../usePrismComments";
import { browserStore } from "./composer";
import { useMotionEngine } from "./engine";
import {
  timers,
  type MotionReview,
  type MotionReviewDeps,
  createMotionReviewStore,
} from "./motionReview";
import type { ReviewInputs } from "./reviewStore";

export type { MotionReview } from "./motionReview";
export type { PendingNote, PlayerCommand } from "./reviewStore";

interface Options {
  chat?: PrismChat | null;
  sendToChat?: SendProposal | undefined;
  showPreview?: () => void;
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
  /** Fetch the Prism again and show its latest version. */
  showLatest: () => void;
  /** A version saved from the review column; the canvas shows it. */
  saved: (version: PrismVersionDto) => void;
}

const storage = browserStore();

export function useMotionReview(o: Options): MotionReview {
  const chat = o.chat;
  const refresh = useRef<(() => void) | null>(null);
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
    const deps = (): MotionReviewDeps => {
      const c = latest.current;
      return {
        sendToChat: c.sendToChat,
        refreshChat: () => refresh.current?.(),
        showLatest: c.showLatest,
        saved: c.saved,
        schedule: timers,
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
    return { prismId: o.prismId, store: createMotionReviewStore(deps, inputs) };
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
  useEffect(() => store.attach(), [store]);
  useEffect(() => {
    const next = chat?.preview;
    if (
      !next ||
      !o.showPreview ||
      next.prismId !== o.prismId ||
      next.proposal.baseVersion !== o.version
    )
      return;
    if (!store.revise.resume(next.proposal)) return;
    refresh.current = next.refresh;
    chat.consumed();
    o.showPreview();
  }, [chat, store, o]);
  return useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot);
}
