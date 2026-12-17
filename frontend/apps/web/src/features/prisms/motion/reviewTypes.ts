// The contract between the review store, its page inputs and the player bindings.

import type { PrismCommentDto, PrismVersionDto, RantaiApi } from "@rantai/api-client";
import type { FrameRange } from "./anchor";
import type { DraftStatus, DraftStore, MotionDraft, ReplyDraft } from "./composer";
import type { EngineState } from "./engine";
import type { MotionGeometry } from "./geometry";
import type { Capture, FrozenFrame } from "./pins";
import type { PlayRange } from "./playback";
import type { ConfirmedProof } from "./proof";
import type { MotionThreadView, ReviewPin } from "./reviewModel";
import type { MotionScene } from "./scene";

export type CommandBody =
  | { version: number; kind: "seek"; frame: number }
  | { version: number; kind: "range"; range: PlayRange }
  | { version: number; kind: "stop" };
/** What the drawer asks the player to do; `nonce` makes a repeated request run again. */
export type PlayerCommand = CommandBody & { nonce: number };

export interface PendingNote {
  key: string;
  body: string;
  time: string;
  target: string;
}

export interface ReviewCore {
  prismId: string;
  version: number;
  latest: number;
  versions: readonly number[];
  scene: MotionScene | null;
  /** Null while the engine loads or when the version can't play; frame-only without the engine. */
  geometry: MotionGeometry | null;
  engine: EngineState["status"];
  sceneFor: (version: number) => MotionScene | null;
  views: MotionThreadView[];
  pins: ReviewPin[];
  pending: PendingNote[];
  canEdit: boolean;
  activeId: string | null;
  draft: MotionDraft | null;
  status: DraftStatus;
  /** The confirmed still actually displayed for the fallback frame, when the player cannot run. */
  proof: ConfirmedProof | null;
  /** The player worker stopped; comments wait for a confirmed frame or a working player. */
  playerUnavailable: boolean;
  /** The draft is kept but its composer is closed. */
  dismissed: boolean;
  /** The next click on the film moves the draft's location (re-pin). */
  relocating: boolean;
  pinsOn: boolean;
  loopRange: PlayRange | null;
  command: PlayerCommand | null;
  replyTo: string | null;
  expanded: ReadonlySet<string>;
  replyDraft: (rootId: string) => ReplyDraft;
  replyStatus: DraftStatus;
  /** The player hands over how to freeze its picture, so the drawer's buttons pin the shown frame. */
  bindFreeze: (freeze: (() => FrozenFrame | null) | null) => void;
  /** Binds the still that is visibly displayed after verification; null clears it. */
  bindProof: (proof: ConfirmedProof | null) => void;
  bindPlayerUnavailable: (failed: boolean) => void;
  capture: (c: Capture) => void;
  compose: (at?: FrozenFrame | null) => void;
  edit: (patch: Partial<Pick<MotionDraft, "text" | "choiceId">>) => void;
  setBounds: (start: number, endExclusive: number) => void;
  setRange: (range: FrameRange) => void;
  mark: (kind: "in" | "out", frame: number) => boolean;
  post: () => Promise<void>;
  split: () => Promise<void>;
  dismiss: () => void;
  resume: () => void;
  discard: () => void;
  postToOriginal: () => void;
  repinHere: () => void;
  startRepin: (rootId: string) => void;
  /** Escape: leaves a range loop, or closes the composer; a draft with words is kept, never lost. */
  onEscape: () => boolean;
  select: (rootId: string) => void;
  playRange: (rootId: string) => void;
  exitRange: () => void;
  togglePins: () => void;
  toggleReplies: (rootId: string) => void;
  openReply: (rootId: string | null) => void;
  editReply: (rootId: string, text: string) => void;
  postReply: (rootId: string) => Promise<void>;
  setStatusOf: (rootId: string, status: "open" | "resolved") => Promise<void>;
  selectVersion: (version: number) => void;
}

/** What the store reads from the page each render. */
export interface ReviewInputs {
  enabled: boolean;
  version: number;
  versions: readonly PrismVersionDto[];
  comments: readonly PrismCommentDto[];
  activeId: string | null;
  canEdit: boolean;
  /** The page's engine: it answers geometry for every version. */
  engine: EngineState;
  /** Unsaved inspector edits alter the shown cut, so a saved-cut proof cannot stand in for it. */
  unsavedEdits?: boolean;
}

/** What the store asks the page to do. */
export interface ReviewDeps {
  api: RantaiApi;
  prismId: string;
  storage: DraftStore | null;
  announce: (message: string) => void;
  reveal: () => void;
  selectVersion: (version: number) => void;
  accept: (comment: PrismCommentDto) => void;
  reload: () => Promise<void>;
  setActiveId: (id: string | null) => void;
  setStatus: (id: string, status: "open" | "resolved") => Promise<void>;
}

export interface ReviewStore {
  getSnapshot: () => ReviewCore;
  subscribe: (listener: () => void) => () => void;
  /** Takes the page's current inputs; the next snapshot reflects them. Never notifies. */
  sync: (inputs: ReviewInputs) => void;
}
