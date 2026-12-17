// Before / After (spec §6.5): two engine players, one per cut, held at the same moment. A moment is
// a shot and a frame offset inside it, never an absolute frame: an inserted, removed or reordered
// shot moves every later frame. Only the visible side plays; whenever it stops or the person seeks
// or swaps, the other side is sent to its counterpart. A moment without one is shown as unmatched.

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

const onlyShot = (scene: MotionScene, id: string) => {
  const found = scene.scenes.filter((s) => s.id === id);
  return found.length === 1 ? found[0] : undefined;
};

/**
 * The frame of `to` at the same moment as `frame` of `from`: the same shot id at the same offset
 * inside the shot. Null when the lineage is uncertain: the shot is missing or duplicated on either
 * side, its length changed without a declared `setShotDuration` (`retimed`), the offset falls past
 * the other shot's end, or the frame rates differ. Nothing is guessed from a duration ratio.
 */
export function counterpartFrame(
  from: MotionScene,
  to: MotionScene,
  frame: number,
  retimed: ReadonlySet<string>,
): number | null {
  if (from.fps !== to.fps) return null;
  const shot = shotAt(from, frame);
  if (!shot || onlyShot(from, shot.id) !== shot) return null;
  const twin = onlyShot(to, shot.id);
  if (!twin) return null;
  if (twin.durationFrames !== shot.durationFrames && !retimed.has(shot.id)) return null;
  const offset = frame - shot.startFrame;
  return offset < twin.durationFrames ? twin.startFrame + offset : null;
}

/** Spans of `from` carried to `to` shot by shot; a part without a counterpart is left out. */
export function counterpartSpans(
  from: MotionScene,
  to: MotionScene,
  spans: readonly (readonly [number, number])[],
  retimed: ReadonlySet<string>,
): [number, number][] {
  const out: [number, number][] = [];
  for (const [a, b] of spans) {
    for (const shot of from.scenes) {
      const start = Math.max(a, shot.startFrame);
      const end = Math.min(b, shot.startFrame + shot.durationFrames);
      if (start >= end) continue;
      let first: number | null = null;
      let last: number | null = null;
      for (let f = start; f < end; f++) {
        const c = counterpartFrame(from, to, f, retimed);
        if (c === null) continue;
        first ??= c;
        last = c;
      }
      if (first !== null && last !== null) out.push([first, last + 1]);
    }
  }
  return out.sort((x, y) => x[0] - y[0]);
}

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
