// Before / After (spec §6.5): two engine players, one per cut, held at the same moment. A moment is
// a shot and a frame offset inside it, never an absolute frame. Timing links only through the
// server's explicit VersionLineage records: missing, inconsistent, clipped or undeclared maps never
// guess a counterpart. Only the visible side plays; whenever it stops or the person seeks or swaps,
// the other side is sent to its counterpart. A moment without one is shown as unmatched.

import type { MotionGeometry } from "./geometry";
import type { PlayRange } from "./playback";
import { type MotionScene, shotAt } from "./scene";

export type CompareSide = "before" | "after";

/** What the comparison needs from each side's player. */
export interface SideHandle {
  seek(frame: number): void;
  play(range: PlayRange | null): void;
  pause(): void;
}

export interface SideState {
  frame: number;
  playing: boolean;
  ready: boolean;
}

/** Frames of lead-in and lead-out around a change when playing it (about half a second). */
export const LEAD_FRAMES = 15;

/** The span "Play change" loops: every affected frame plus a short lead-in and lead-out. */
export function changeRange(
  frames: readonly (readonly [number, number])[],
  durationFrames: number,
): PlayRange | null {
  if (frames.length === 0) return null;
  const start = Math.min(...frames.map((f) => f[0]));
  const end = Math.max(...frames.map((f) => f[1]));
  return {
    start: Math.max(0, start - LEAD_FRAMES),
    endExclusive: Math.min(durationFrames, end + LEAD_FRAMES),
  };
}

/** The first changed frame, where the comparison opens: the edit is on screen at once. */
export function firstChanged(frames: readonly (readonly [number, number])[]): number {
  return frames.length ? Math.min(...frames.map((f) => f[0])) : 0;
}

export const inFrames = (frames: readonly (readonly [number, number])[], frame: number) =>
  frames.some(([a, b]) => frame >= a && frame < b);

export * from "./lineage";

/** Where the other side is at a moment of this side, or null when it has no such moment. */
export type Counterpart = (frame: number, from: CompareSide) => number | null;

export function createCompareSync(initialSide: CompareSide, counterpart: Counterpart) {
  const handles: Partial<Record<CompareSide, SideHandle>> = {};
  const states: Record<CompareSide, SideState> = {
    before: { frame: 0, playing: false, ready: false },
    after: { frame: 0, playing: false, ready: false },
  };
  let side = initialSide;
  let target = 0;
  const other = (s: CompareSide): CompareSide => (s === "before" ? "after" : "before");

  /** The hidden side follows only to a real counterpart; otherwise it stays where it was. */
  const follow = (from: CompareSide, frame: number) => {
    const there = counterpart(frame, from);
    if (there !== null) handles[other(from)]?.seek(there);
  };

  return {
    get side() {
      return side;
    },
    /** The visible side's frame. */
    get frame() {
      return target;
    },
    /** Whether the other cut has this moment; when not, swapping to it is refused. */
    get linked() {
      return counterpart(target, side) !== null;
    },
    register(s: CompareSide, handle: SideHandle | null) {
      if (!handle) {
        delete handles[s];
        return;
      }
      handles[s] = handle;
      const at = s === side ? target : counterpart(target, side);
      if (at !== null) handle.seek(at);
    },
    /** The visible side goes to `frame`, the hidden one to its counterpart; the latest seek wins. */
    seek(frame: number) {
      target = frame;
      handles.before?.pause();
      handles.after?.pause();
      handles[side]?.seek(frame);
      follow(side, frame);
    },
    /** Shows the other cut at the same moment; false, and nothing moves, when it has none. */
    swap(to: CompareSide): boolean {
      if (to === side) return true;
      const there = counterpart(target, side);
      if (there === null) return false;
      handles[side]?.pause();
      const from = side;
      const was = target;
      side = to;
      target = there;
      handles[to]?.seek(there);
      handles[from]?.seek(was);
      return true;
    },
    play(range: PlayRange | null) {
      handles[other(side)]?.pause();
      handles[side]?.play(range);
    },
    pause() {
      handles[side]?.pause();
    },
    /** A side reported its picture; a stop on the visible side brings the hidden one along. */
    report(s: CompareSide, next: SideState) {
      const was = states[s];
      states[s] = next;
      if (s !== side) return;
      target = next.frame;
      if (was.playing && !next.playing) follow(s, next.frame);
    },
    state(s: CompareSide): SideState {
      return states[s];
    },
  };
}

export type CompareSync = ReturnType<typeof createCompareSync>;

/** Escape dismisses an open picker first; only a second Escape leaves the comparison. */
export function compareEscapeDecision(context: {
  defaultPrevented: boolean;
  nestedPicker: boolean;
}): "ignore" | "leave" {
  return context.defaultPrevented || context.nestedPicker ? "ignore" : "leave";
}

/** Identity stamped into a stage's load so a stale slot can never verify another candidate. */
export const afterSlotKey = (buildKey: string, version: number, digest: string) =>
  `${buildKey}:${version}:${digest}`;

/** The state a stage exposes for one candidate's After slot. */
export interface AfterSlotState {
  status: "loading" | "ready" | "failed";
  exact: boolean;
  pending: boolean;
  playing: boolean;
  buildKey: string | null;
  version: number | null;
  slotKey: string | null;
  generation: number;
  frame: number;
}

export interface AfterSlotExpectation {
  buildKey: string;
  version: number;
  /** Present for candidate slots; binds the displayed load to its digest. */
  slotKey?: string;
  /** The comparison's current requested frame; initial frame 0 cannot verify before a seek. */
  targetFrame?: number;
  /** The candidate scene's frame count: out-of-range frames never verify. */
  durationFrames?: number;
  /** The exact load generation, when the caller tracks one. */
  generation?: number;
}

/** True only for the visible settled exact picture of this candidate build, slot and version. */
export function afterSlotReady(slot: AfterSlotState, expected: AfterSlotExpectation): boolean {
  if (
    slot.status !== "ready" ||
    !slot.exact ||
    slot.pending ||
    slot.playing === true ||
    slot.buildKey !== expected.buildKey ||
    slot.version !== expected.version ||
    !Number.isSafeInteger(slot.generation) ||
    slot.generation <= 0 ||
    !Number.isSafeInteger(slot.frame) ||
    slot.frame < 0
  ) {
    return false;
  }
  if (expected.slotKey !== undefined && slot.slotKey !== expected.slotKey) return false;
  if (expected.generation !== undefined && slot.generation !== expected.generation) return false;
  if (expected.targetFrame !== undefined && slot.frame !== expected.targetFrame) return false;
  if (expected.durationFrames !== undefined && slot.frame >= expected.durationFrames) return false;
  return true;
}

/** Outlines of the changed layers on screen at a frame, as polygons in composition pixels. */
export function changedOutlines(
  geometry: MotionGeometry | null,
  frame: number,
  layers: readonly string[],
): { layerId: string; points: string }[] {
  if (!geometry) return [];
  const out: { layerId: string; points: string }[] = [];
  for (const layerId of layers) {
    const b = geometry.bounds(frame, layerId);
    if (!b) continue;
    out.push({ layerId, points: b.corners.map(([x, y]) => `${x},${y}`).join(" ") });
  }
  return out;
}
