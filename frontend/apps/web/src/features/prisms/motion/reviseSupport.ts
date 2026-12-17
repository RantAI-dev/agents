// Small revise-flow support: public stage/problem types, poll bounds and request keys.

import { ApiRequestError } from "@rantai/api-client";
import { newKey } from "./composer";
import type { SceneCheck } from "./engine";
import type { LineageMaps } from "./lineage";
import type { MotionScene } from "./scene";
import { pausedBy } from "./switches";

export interface CompareView {
  proposalId: string;
  baseVersion: number;
  nextVersion: number;
  candidateDigest: string;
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
