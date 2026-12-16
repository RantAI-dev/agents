// The Prism adapter of spec section 4. Milestone 1 runs the trusted evaluator in-process, but the
// parent already talks to it only through these messages, so an isolated player can replace it.

import {
  type Clock,
  type PlayRange,
  clampFrame,
  clampRange,
  playStart,
  startClock,
  tick,
} from "./playback";
import type { MotionScene } from "./scene";

export interface MotionLoad {
  buildKey: string;
  version: number;
  generation: number;
  /** In-process only: an isolated player would resolve the build key itself. */
  scene: MotionScene;
}

/** What `presented` confirms: this frame of this geometry is the picture on screen. */
export interface Presented {
  seq: number;
  frame: number;
  geometryRevision: number;
}

export type AdapterEvent =
  | {
      type: "ready";
      fps: number;
      durationFrames: number;
      dimensions: { width: number; height: number };
    }
  | ({ type: "presented" } & Presented)
  | { type: "failed"; reason: string }
  /** Playback started or stopped, including a stop at the end of the film. */
  | { type: "playback"; playing: boolean };

/** Parent → player. */
export interface MotionAdapter {
  load(request: MotionLoad): void;
  /** Only the most recent seek can commit; an older `seq` is dropped. */
  seek(frame: number, seq: number): void;
  /** Pauses and confirms the last committed picture, or null before the first. */
  freeze(seq: number): Presented | null;
  play(rate: number, bounds?: PlayRange | null, loop?: boolean): void;
  pause(): void;
  subscribe(listener: (event: AdapterEvent) => void): () => void;
  dispose(): void;
}

/** What the in-process player needs from its page: a painter, assets and a frame scheduler. */
export interface AdapterHost {
  /** Draws one frame synchronously from the evaluator. */
  paint(scene: MotionScene, frame: number): void;
  /** Resolves once assets and fonts are usable; failed assets resolve as placeholders. */
  prepare(scene: MotionScene): Promise<void>;
  now(): number;
  requestFrame(callback: () => void): number;
  cancelFrame(handle: number): void;
}

interface Playing {
  clock: Clock;
  range: PlayRange;
  loop: boolean;
  handle: number;
}

export function createInProcessAdapter(host: AdapterHost): MotionAdapter {
  const listeners = new Set<(event: AdapterEvent) => void>();
  let scene: MotionScene | null = null;
  let generation = -1;
  let ready = false;
  let disposed = false;
  let latestSeq = -1;
  let pendingFrame = 0;
  let last: Presented | null = null;
  let playing: Playing | null = null;

  const emit = (event: AdapterEvent) => {
    for (const l of listeners) l(event);
  };

  const stop = () => {
    if (!playing) return;
    host.cancelFrame(playing.handle);
    playing = null;
    emit({ type: "playback", playing: false });
  };

  const present = (frame: number, seq: number) => {
    if (!scene || !ready || disposed) return;
    try {
      host.paint(scene, frame);
    } catch {
      stop();
      emit({ type: "failed", reason: "paint" });
      return;
    }
    last = { seq, frame, geometryRevision: generation };
    emit({ type: "presented", ...last });
  };

  const loopFrame = () => {
    if (!playing || !scene) return;
    const t = tick(playing.clock, host.now(), scene.fps, playing.range, playing.loop);
    if (t.frame !== last?.frame) present(t.frame, latestSeq);
    if (t.ended) {
      stop();
      return;
    }
    if (playing) playing.handle = host.requestFrame(loopFrame);
  };

  return {
    load(request) {
      if (disposed || request.generation <= generation) return;
      stop();
      scene = request.scene;
      generation = request.generation;
      ready = false;
      pendingFrame = clampFrame(last?.frame ?? 0, scene.durationFrames);
      const mine = generation;
      // The previous picture stays on screen until this build is ready.
      host.prepare(request.scene).then(
        () => {
          if (disposed || mine !== generation || !scene) return;
          ready = true;
          emit({
            type: "ready",
            fps: scene.fps,
            durationFrames: scene.durationFrames,
            dimensions: { width: scene.width, height: scene.height },
          });
          present(pendingFrame, latestSeq);
        },
        () => {
          if (!disposed && mine === generation) emit({ type: "failed", reason: "assets" });
        },
      );
    },
    seek(frame, seq) {
      if (seq < latestSeq || !scene) return;
      latestSeq = seq;
      const target = clampFrame(frame, scene.durationFrames);
      pendingFrame = target;
      if (playing) playing.clock = startClock(target, host.now(), playing.clock.rate);
      present(target, seq);
    },
    freeze(seq) {
      stop();
      if (seq > latestSeq) latestSeq = seq;
      if (!last) return null;
      last = { ...last, seq: latestSeq };
      emit({ type: "presented", ...last });
      return last;
    },
    play(rate, bounds = null, loop = false) {
      if (!scene || !ready) return;
      const range = clampRange(bounds, scene.durationFrames);
      const from = playStart(last?.frame ?? range.start, range);
      if (playing) host.cancelFrame(playing.handle);
      if (from !== last?.frame) present(from, latestSeq);
      const wasPlaying = playing !== null;
      playing = { clock: startClock(from, host.now(), rate), range, loop, handle: 0 };
      playing.handle = host.requestFrame(loopFrame);
      if (!wasPlaying) emit({ type: "playback", playing: true });
    },
    pause: stop,
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    dispose() {
      stop();
      disposed = true;
      listeners.clear();
    },
  };
}
