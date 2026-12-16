// The player's clock, as pure functions of frames and milliseconds. Frames are integers in
// `[0, durationFrames)`; playback is anchored to one start time so a slow paint never drifts.

/** A half-open playback range `[start, endExclusive)` within the film. */
export interface PlayRange {
  start: number;
  endExclusive: number;
}

export interface Clock {
  /** The frame shown when the clock started. */
  originFrame: number;
  /** `performance.now()` at that moment. */
  originMs: number;
  rate: number;
}

export interface Tick {
  frame: number;
  /** Playback reached the end of a range without looping and must pause on `frame`. */
  ended: boolean;
}

export const SPEEDS = [0.25, 0.5, 1, 1.5, 2] as const;

export function clampFrame(frame: number, durationFrames: number): number {
  if (!Number.isFinite(frame)) return 0;
  return Math.min(Math.max(0, Math.trunc(frame)), Math.max(0, durationFrames - 1));
}

/** Keeps a requested range inside the film; an empty or inverted one becomes the whole film. */
export function clampRange(range: PlayRange | null, durationFrames: number): PlayRange {
  const whole = { start: 0, endExclusive: durationFrames };
  if (!range) return whole;
  const start = clampFrame(range.start, durationFrames);
  const endExclusive = Math.min(durationFrames, Math.trunc(range.endExclusive));
  return endExclusive > start ? { start, endExclusive } : whole;
}

export function stepFrame(frame: number, delta: number, durationFrames: number): number {
  return clampFrame(frame + delta, durationFrames);
}

/** Where play starts: from the current frame, or back at the range start once it has ended. */
export function playStart(frame: number, range: PlayRange): number {
  return frame < range.start || frame >= range.endExclusive - 1 ? range.start : frame;
}

export function startClock(frame: number, nowMs: number, rate: number): Clock {
  return { originFrame: frame, originMs: nowMs, rate };
}

/** frame = origin + floor(elapsed · fps · rate); the end pauses on the last real frame. */
export function tick(
  clock: Clock,
  nowMs: number,
  fps: number,
  range: PlayRange,
  loop: boolean,
): Tick {
  const elapsed = Math.max(0, nowMs - clock.originMs) / 1000;
  const raw = clock.originFrame + Math.floor(elapsed * fps * clock.rate + 1e-9);
  if (raw < range.endExclusive) return { frame: Math.max(raw, range.start), ended: false };
  if (!loop) return { frame: range.endExclusive - 1, ended: true };
  const length = range.endExclusive - range.start;
  return { frame: range.start + ((raw - range.start) % length), ended: false };
}

/** "0:02.40": minutes, seconds and hundredths, for display only. */
export function formatTime(frame: number, fps: number): string {
  const hundredths = Math.round((frame * 100) / fps);
  const minutes = Math.floor(hundredths / 6000);
  const seconds = Math.floor((hundredths % 6000) / 100);
  const rest = hundredths % 100;
  return `${minutes}:${String(seconds).padStart(2, "0")}.${String(rest).padStart(2, "0")}`;
}

/** Exact seconds with three decimals, as the spec writes them: frame 72 at 30 fps is 2.400 s. */
export function frameSeconds(frame: number, fps: number): string {
  return (frame / fps).toFixed(3);
}

/** The keyboard map of section 4: Space, ←/→ one frame, Shift+←/→ one second, Home/End. */
export type KeyAction =
  | { kind: "toggle" }
  | { kind: "step"; seconds: boolean; delta: 1 | -1 }
  | { kind: "edge"; end: boolean };

export function keyAction(key: string, shift: boolean): KeyAction | null {
  switch (key) {
    case " ":
      return { kind: "toggle" };
    case "ArrowLeft":
      return { kind: "step", seconds: shift, delta: -1 };
    case "ArrowRight":
      return { kind: "step", seconds: shift, delta: 1 };
    case "Home":
      return { kind: "edge", end: false };
    case "End":
      return { kind: "edge", end: true };
    default:
      return null;
  }
}

/** Review keys (section 4): C or Enter on the film opens the composer, Escape backs out, I/O mark. */
export type ReviewKey = "compose" | "escape" | "in" | "out";

export function reviewKeyAction(
  key: string,
  context: { onFilm: boolean; draftOpen: boolean },
): ReviewKey | null {
  if (key === "Escape") return "escape";
  const k = key.toLowerCase();
  if (k === "c" || (key === "Enter" && context.onFilm)) return "compose";
  if ((k === "i" || k === "o") && context.draftOpen) return k === "i" ? "in" : "out";
  return null;
}
