// Small revise-flow support: public stage/problem types, poll bounds and request keys.

import { ApiRequestError, type MotionProposalDto } from "@rantai/api-client";
import { newKey } from "./composer";
import type { SceneCheck } from "./engine";
import type { LineageMaps } from "./lineage";
import type { ThreadFilter } from "./reviewModel";
import type { Approvals, ReviseScope } from "./reviseModel";
import type { AfterAcknowledgement } from "./reviseProof";
import type { MotionScene } from "./scene";
import { pausedBy } from "./switches";

export interface CompareView {
  proposalId: string;
  /** The comparison session proving this candidate; old proofs cannot replay into a new one. */
  slotEpoch: number;
  baseVersion: number;
  nextVersion: number;
  candidateDigest: string;
  /** Saved-build identity build keys once the version-identity contract is integrated. */
  beforeBuildKey?: string | undefined;
  afterBuildKey?: string | undefined;
  /** The server's validated lineage from `baseVersion` to this candidate; null never infers. */
  lineage: unknown;
  /** Already validated maps for a saved-version transition, when present. */
  lineageMaps?: LineageMaps | null;
  before: MotionScene;
  after: SceneCheck;
  frames: [number, number][];
  layers: string[];
}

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

export const POLL_MIN = 500;
export const POLL_MAX = 10_000;
export const POLL_DEFAULT = 1500;

export function problemOf(err: unknown): ReviseProblem {
  if (pausedBy(err, "proposals")) return { kind: "paused" };
  if (!(err instanceof ApiRequestError)) return { kind: "offline" };
  if (err.code === "prism_conflict") return { kind: "newer" };
  if (err.status === 409) return { kind: "changed" };
  if (err.status === 401 || err.status === 403 || err.status === 404) return { kind: "denied" };
  if (err.status === 400) return { kind: "invalid" };
  return { kind: "offline" };
}

/** A retried click reuses its key only for the identical request, so the server replays it. */
export function keyFor(slot: { key: string; body: string } | null, body: unknown) {
  const text = JSON.stringify(body);
  return slot?.body === text ? slot : { key: newKey(), body: text };
}

/** What the comparison plays: the base version beside the candidate the engine checked. */
export interface MotionRevise {
  /** Editors on a motion film may ask; everyone else never sees the controls. */
  available: boolean;
  inChat: boolean;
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
  /** Whether the Before/After comparison currently replaces the player. */
  comparing: boolean;
  /** Whether that comparison is mounted and visible (a hidden tab never arms acceptance). */
  compareVisible: boolean;
  /** The UI reports comparison visibility; false immediately drops the proof. */
  setCompareVisible: (visible: boolean) => void;
  /** Leaves the comparison without accepting or discarding the candidate. */
  leaveCompare: () => void;
  /** Reopens the comparison for the still-active candidate. */
  showCompare: () => void;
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
  /** Clears the acknowledgement and raises the minimum load generation on invalidation. */
  invalidateAfter: (proposalId?: string, generation?: number) => void;
  accept: () => Promise<void>;
  /** After a newer version appeared: drop this preview and start from the latest version. */
  restart: () => Promise<void>;
  /** Leaves an ended or failed proposal and returns to the threads, keeping the selection. */
  backToSelection: () => void;
}
