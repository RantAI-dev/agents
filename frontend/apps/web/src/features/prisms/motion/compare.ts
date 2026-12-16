// Before / After (spec §6.5): two engine players, one per cut, held on the same frame. Only the
// visible side plays; whenever it stops or the person seeks or swaps, the other side is sent to
// the same frame, so a toggle always shows the two cuts at one moment, both drawn exactly.

import type { MotionGeometry } from "./geometry";
import type { PlayRange } from "./playback";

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

export function createCompareSync(initialSide: CompareSide = "after") {
  const handles: Partial<Record<CompareSide, SideHandle>> = {};
  const states: Record<CompareSide, SideState> = {
    before: { frame: 0, playing: false, ready: false },
    after: { frame: 0, playing: false, ready: false },
  };
  let side = initialSide;
  let target = 0;
  const other = (s: CompareSide): CompareSide => (s === "before" ? "after" : "before");

  return {
    get side() {
      return side;
    },
    get frame() {
      return target;
    },
    register(s: CompareSide, handle: SideHandle | null) {
      if (handle) {
        handles[s] = handle;
        handle.seek(target);
      } else delete handles[s];
    },
    /** Both sides go to `frame`; the latest seek wins on each. */
    seek(frame: number) {
      target = frame;
      handles.before?.pause();
      handles.after?.pause();
      handles.before?.seek(frame);
      handles.after?.seek(frame);
    },
    swap(to: CompareSide) {
      if (to === side) return;
      handles[side]?.pause();
      side = to;
      handles.before?.seek(target);
      handles.after?.seek(target);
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
      if (was.playing && !next.playing) handles[other(s)]?.seek(next.frame);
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
