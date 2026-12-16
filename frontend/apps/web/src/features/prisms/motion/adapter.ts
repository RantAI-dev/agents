// The Prism adapter of spec §4. The parent talks to the player only through these messages; the
// host behind it paints in the engine worker and confirms each frame once it is on the canvas.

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
import { type FailureCode, type PaintMode, failureReason } from "./workerProtocol";

export interface MotionLoad {
  buildKey: string;
  version: number;
  generation: number;
  scene: MotionScene;
}

/** What `presented` confirms: this frame of this geometry is the picture on screen. */
export interface Presented {
  seq: number;
  frame: number;
  geometryRevision: number;
  /** The engine drew it; false for a live fast-path frame, which pins never use. */
  exact: boolean;
}

export type AdapterEvent =
  | {
      type: "ready";
      fps: number;
      durationFrames: number;
      dimensions: { width: number; height: number };
    }
  | ({ type: "presented" } & Presented)
  | { type: "failed"; reason: FailureCode }
  /** Playback started or stopped, including a stop at the end of the film. */
  | { type: "playback"; playing: boolean };

/** Parent → player. */
export interface MotionAdapter {
  load(request: MotionLoad): void;
  /** Only the most recent seek can commit; an older `seq` is dropped. */
  seek(frame: number, seq: number): void;
  /**
   * Pauses and confirms the last committed picture, or null before the first. A fast-path picture
   * comes back with `exact: false` and is repainted by the engine; `presented` follows.
   */
  freeze(seq: number): Presented | null;
  play(rate: number, bounds?: PlayRange | null, loop?: boolean): void;
  pause(): void;
  subscribe(listener: (event: AdapterEvent) => void): () => void;
  dispose(): void;
}

/** What the player needs from its page: a painter, the load step and a frame scheduler. */
export interface AdapterHost {
  /**
   * Paints one frame. A synchronous return means it is on screen and exact; a promise resolves once
   * the worker reports it committed, with whether the engine drew it, and rejects on failure.
   */
  // biome-ignore lint/suspicious/noConfusingVoidType: a synchronous painter returns nothing at all.
  paint(scene: MotionScene, frame: number, mode: PaintMode): void | PromiseLike<{ exact: boolean }>;
  /** Resolves once the engine, fonts and stills are ready for this scene. */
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

interface Request {
  frame: number;
  seq: number;
  mode: PaintMode;
}

const codeOf = (error: unknown) =>
  error && typeof error === "object" && "code" in error && typeof error.code === "string"
    ? error.code
    : "engine_unavailable";

export function createMotionAdapter(host: AdapterHost): MotionAdapter {
  const listeners = new Set<(event: AdapterEvent) => void>();
  let scene: MotionScene | null = null;
  let generation = -1;
  let ready = false;
  let disposed = false;
  let latestSeq = -1;
  let pendingFrame = 0;
  let last: Presented | null = null;
  /** Live frames are smaller than paused ones (spec §4), so a paused picture is repainted. */
  let lastMode: PaintMode = "exact";
  let playing: Playing | null = null;
  // One paint in flight; a newer request replaces the waiting one, so a slow frame never queues up.
  let inFlight: Request | null = null;
  let waiting: Request | null = null;

  const emit = (event: AdapterEvent) => {
    for (const l of [...listeners]) l(event);
  };

  const failed = (error: unknown) => {
    stop(false);
    emit({ type: "failed", reason: failureReason(codeOf(error)) });
  };

  const commit = (request: Request, exact: boolean, revision: number) => {
    if (disposed || revision !== generation) return;
    // A superseded request that was already on its way still reached the screen: report the truth.
    last = { seq: request.seq, frame: request.frame, geometryRevision: revision, exact };
    lastMode = request.mode;
    emit({ type: "presented", ...last });
  };

  const send = (request: Request) => {
    if (!scene || !ready || disposed) return;
    if (inFlight) {
      waiting = request;
      return;
    }
    const revision = generation;
    let result: ReturnType<AdapterHost["paint"]>;
    try {
      result = host.paint(scene, request.frame, request.mode);
    } catch (error) {
      failed(error);
      return;
    }
    if (!result || typeof result.then !== "function") {
      commit(request, true, revision);
      return;
    }
    inFlight = request;
    result.then(
      ({ exact }) => {
        inFlight = null;
        commit(request, exact, revision);
        const next = waiting;
        waiting = null;
        if (next && revision === generation) send(next);
      },
      (error: unknown) => {
        inFlight = null;
        waiting = null;
        if (revision === generation && !disposed) failed(error);
      },
    );
  };

  /** A paused picture is always the engine's at full size: repaint a live frame once playback stops. */
  const settle = () => {
    const queued = waiting ?? inFlight;
    if (queued) {
      // The paint in flight finishes first, then sends this one.
      if (queued.mode === "live") waiting = { frame: queued.frame, seq: latestSeq, mode: "exact" };
      return;
    }
    if (last && lastMode === "live") send({ frame: last.frame, seq: latestSeq, mode: "exact" });
  };

  function stop(repaint = true) {
    if (!playing) return;
    host.cancelFrame(playing.handle);
    playing = null;
    if (repaint) settle();
    emit({ type: "playback", playing: false });
  }

  const loopFrame = () => {
    if (!playing || !scene) return;
    const t = tick(playing.clock, host.now(), scene.fps, playing.range, playing.loop);
    const shown = waiting?.frame ?? inFlight?.frame ?? last?.frame;
    if (t.frame !== shown) send({ frame: t.frame, seq: latestSeq, mode: "live" });
    if (t.ended) {
      stop();
      return;
    }
    if (playing) playing.handle = host.requestFrame(loopFrame);
  };

  return {
    load(request) {
      if (disposed || request.generation <= generation) return;
      stop(false);
      scene = request.scene;
      generation = request.generation;
      ready = false;
      inFlight = null;
      waiting = null;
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
          send({ frame: pendingFrame, seq: latestSeq, mode: "exact" });
        },
        (error: unknown) => {
          if (!disposed && mine === generation) failed(error);
        },
      );
    },
    seek(frame, seq) {
      if (seq < latestSeq || !scene) return;
      latestSeq = seq;
      const target = clampFrame(frame, scene.durationFrames);
      pendingFrame = target;
      if (playing) {
        playing.clock = startClock(target, host.now(), playing.clock.rate);
        send({ frame: target, seq, mode: "live" });
      } else send({ frame: target, seq, mode: "exact" });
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
      if (from !== last?.frame) send({ frame: from, seq: latestSeq, mode: "live" });
      const wasPlaying = playing !== null;
      playing = { clock: startClock(from, host.now(), rate), range, loop, handle: 0 };
      playing.handle = host.requestFrame(loopFrame);
      if (!wasPlaying) emit({ type: "playback", playing: true });
    },
    pause: () => stop(),
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    dispose() {
      stop(false);
      disposed = true;
      listeners.clear();
    },
  };
}
