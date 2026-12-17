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
  /** The paint request it answers. Tokens only grow; the newest one's picture is the settled one. */
  token: number;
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
   * Pauses on the visible frame, or on the newest explicit seek while one is pending, and returns
   * the settled picture. Null while that frame is still being painted (a live or fast-path picture
   * is repainted exactly first), before the first picture and after a failure.
   */
  freeze(seq: number): Presented | null;
  /**
   * The picture a pin may use: the newest request's own exact paint, committed, with nothing newer
   * queued, no playback and no failure. Null otherwise.
   */
  settled(): Presented | null;
  /**
   * The settled picture once the pending paint lands: the one answering the newest request at the
   * time of the call. Null if a newer request, a new build, a failure or disposal overtakes it.
   */
  whenSettled(): Promise<Presented | null>;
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
  paint(
    scene: MotionScene,
    frame: number,
    mode: PaintMode,
    token?: number,
  ): // biome-ignore lint/suspicious/noConfusingVoidType: a synchronous painter returns nothing at all.
  void | PromiseLike<{ exact: boolean }>;
  /** Resolves once the engine, fonts and stills are ready for this scene. */
  prepare(scene: MotionScene): Promise<void>;
  /** Suppresses a paint that has not reached the canvas because a newer request superseded it. */
  discardPaint?(token: number): void;
  /** A queued request replaced before it reached the canvas. */
  dropped?(frame: number, mode: PaintMode): void;
  now(): number;
  requestFrame(callback: () => void): number;
  cancelFrame(handle: number): void;
}

interface Playing {
  clock: Clock;
  range: PlayRange;
  loop: boolean;
  handle: number;
  /** The first exact frame of a pending seek; the clock holds until it lands. */
  awaitFrame: number | null;
}

interface Request {
  frame: number;
  seq: number;
  mode: PaintMode;
  token: number;
  /** A seek the person asked for, as opposed to a playback tick or a repaint. */
  explicit: boolean;
  /** A newer request replaced this one before its picture reached the canvas. */
  cancelled: boolean;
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
  let broken = false;
  let issued = 0;
  /** The token of the newest request that will reach the canvas: the one a pin waits for. */
  let wanted = 0;
  // One paint in flight; a newer request replaces the waiting one, so a slow frame never queues up.
  let inFlight: Request | null = null;
  let waiting: Request | null = null;
  const request = (frame: number, seq: number, mode: PaintMode, explicit = false): Request => {
    issued += 1;
    return { frame, seq, mode, explicit, token: issued, cancelled: false };
  };

  const emit = (event: AdapterEvent) => {
    for (const l of [...listeners]) l(event);
  };

  const failed = (error: unknown) => {
    broken = true;
    stop(false);
    emit({ type: "failed", reason: failureReason(codeOf(error)) });
  };

  const commit = (r: Request, exact: boolean, revision: number) => {
    if (disposed || r.cancelled || revision !== generation) return;
    last = { token: r.token, seq: r.seq, frame: r.frame, geometryRevision: revision, exact };
    lastMode = r.mode;
    if (playing && r.mode === "exact" && exact && playing.awaitFrame === r.frame) {
      playing.awaitFrame = null;
    }
    // During playback a live frame is the actual picture on screen even when the next tick is
    // already waiting; publish it so the timeline follows the canvas. Pins and overlays still
    // wait for the settled exact frame. A superseded explicit seek/build never reaches here.
    if (r.token === wanted || (playing !== null && r.mode === "live")) {
      emit({ type: "presented", ...last });
    }
  };

  const discardInFlight = () => {
    const old = inFlight;
    if (!old) return;
    inFlight = null;
    old.cancelled = true;
    host.dropped?.(old.frame, old.mode);
    try {
      host.discardPaint?.(old.token);
    } catch {
      // A host without cancellation cannot take a paint back; its result is ignored below.
    }
  };

  const start = (r: Request) => {
    // After a failure nothing paints until a new build loads: the picture can't be trusted.
    if (!scene || !ready || disposed || broken || r.cancelled) return;
    const revision = generation;
    let result: ReturnType<AdapterHost["paint"]>;
    try {
      result = host.paint(scene, r.frame, r.mode, r.token);
    } catch (error) {
      failed(error);
      return;
    }
    if (!result || typeof result.then !== "function") {
      commit(r, true, revision);
      if (!inFlight && revision === generation && waiting) {
        const next = waiting;
        waiting = null;
        start(next);
      }
      return;
    }
    inFlight = r;
    // A paint from a replaced build can still settle; it must not release the current one's slot.
    const mine = () => inFlight === r;
    result.then(
      ({ exact }) => {
        if (r.cancelled) return;
        if (mine()) inFlight = null;
        commit(r, exact, revision);
        if (inFlight || revision !== generation || r.cancelled) return;
        const next = waiting;
        waiting = null;
        if (next) start(next);
      },
      (error: unknown) => {
        if (r.cancelled || !mine()) return;
        inFlight = null;
        waiting = null;
        if (revision === generation && !disposed) failed(error);
      },
    );
  };

  const send = (r: Request) => {
    // After a failure nothing paints until a new build loads: the picture can't be trusted.
    if (!scene || !ready || disposed || broken) return;
    wanted = r.token;
    if (inFlight) {
      // A live tick waits behind an ordinary live frame so the canvas keeps moving; any explicit
      // request (or exact repaint) supersedes it before it reaches the canvas.
      const queueLive = r.mode === "live" && !r.explicit && inFlight.mode === "live";
      if (queueLive) {
        if (waiting) host.dropped?.(waiting.frame, waiting.mode);
        waiting = r;
        return;
      }
      discardInFlight();
      if (waiting) {
        host.dropped?.(waiting.frame, waiting.mode);
        waiting = null;
      }
    }
    start(r);
  };

  /**
   * A paused picture is the engine's at full size. It holds the visible frame, unless an explicit
   * seek is pending (that one completes) or playback ended (its final frame). Queued live ticks are
   * dropped; a paint already in flight lands first and this exact one follows it.
   */
  const settle = (end: number | null) => {
    const seek = waiting?.explicit ? waiting : inFlight?.explicit ? inFlight : null;
    const target = end ?? seek?.frame ?? last?.frame;
    if (target === undefined) return;
    if (inFlight) {
      if (inFlight.frame === target && inFlight.mode === "exact") {
        waiting = null;
        wanted = inFlight.token;
      } else send(request(target, latestSeq, "exact", seek !== null));
      return;
    }
    if (!last || last.frame !== target || lastMode === "live" || !last.exact) {
      send(request(target, latestSeq, "exact", seek !== null));
    }
  };

  function stop(repaint = true, end: number | null = null) {
    if (!playing) return;
    host.cancelFrame(playing.handle);
    playing = null;
    if (repaint) settle(end);
    emit({ type: "playback", playing: false });
  }

  const loopFrame = () => {
    if (!playing || !scene) return;
    if (playing.awaitFrame !== null) {
      // A pending exact seek is the first playback frame: hold the clock until it is on screen.
      playing.clock = startClock(playing.awaitFrame, host.now(), playing.clock.rate);
      playing.handle = host.requestFrame(loopFrame);
      return;
    }
    const t = tick(playing.clock, host.now(), scene.fps, playing.range, playing.loop);
    const shown = waiting?.frame ?? inFlight?.frame ?? last?.frame;
    if (t.frame !== shown) send(request(t.frame, latestSeq, "live"));
    if (t.ended) {
      stop(true, t.frame);
      return;
    }
    if (playing) playing.handle = host.requestFrame(loopFrame);
  };

  // Clicks waiting on a paint; a new build's `ready` or a failure answers them, disposal too.
  const barriers = new Set<(p: Presented | null) => void>();

  // The newest request's own paint: nothing newer is in flight or queued, and a load (which only
  // becomes ready by issuing its first request) can never leave an older build's picture here.
  const settled = (): Presented | null => {
    if (!ready || broken || disposed || playing || !last || last.token !== wanted) return null;
    return last.exact && lastMode === "exact" ? last : null;
  };

  return {
    load(next) {
      if (disposed || next.generation <= generation) return;
      stop(false);
      // The old build stops painting at once; its canvas picture stays until this build is ready.
      discardInFlight();
      if (waiting) {
        host.dropped?.(waiting.frame, waiting.mode);
        waiting = null;
      }
      scene = next.scene;
      generation = next.generation;
      ready = false;
      broken = false;
      pendingFrame = clampFrame(last?.frame ?? 0, scene.durationFrames);
      const mine = generation;
      // The previous picture stays on screen until this build is ready.
      host.prepare(next.scene).then(
        () => {
          if (disposed || mine !== generation || !scene) return;
          ready = true;
          emit({
            type: "ready",
            fps: scene.fps,
            durationFrames: scene.durationFrames,
            dimensions: { width: scene.width, height: scene.height },
          });
          send(request(pendingFrame, latestSeq, "exact", true));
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
        playing.awaitFrame = null;
        playing.clock = startClock(target, host.now(), playing.clock.rate);
        send(request(target, seq, "live", true));
      } else send(request(target, seq, "exact", true));
    },
    freeze(seq) {
      if (seq > latestSeq) latestSeq = seq;
      if (playing) stop();
      else if (ready && !broken) settle(null);
      return settled();
    },
    settled,
    whenSettled() {
      const now = settled();
      if (now || disposed || broken) return Promise.resolve(now);
      const target = wanted;
      return new Promise((resolve) => {
        const done = (value: Presented | null) => {
          barriers.delete(done);
          listeners.delete(watch);
          resolve(value);
        };
        const watch = (e: AdapterEvent) => {
          if (e.type === "failed" || e.type === "ready") done(null);
          else if (e.type === "presented" && e.token >= target) {
            // Only the paint that answers this request, and only while nothing newer is queued.
            const shown = settled();
            done(e.token === target && shown?.token === target ? shown : null);
          }
        };
        barriers.add(done);
        listeners.add(watch);
      });
    },
    play(rate, bounds = null, loop = false) {
      if (!scene || !ready) return;
      const range = clampRange(bounds, scene.durationFrames);
      // A pending exact seek is newer than the picture on screen; playback starts there.
      const pending = waiting ?? inFlight;
      const exact = pending?.mode === "exact" ? pending : null;
      const from = playStart(exact?.frame ?? last?.frame ?? range.start, range);
      const awaiting = exact !== null && exact.frame === from ? from : null;
      if (playing) host.cancelFrame(playing.handle);
      if (from !== last?.frame && awaiting === null) send(request(from, latestSeq, "live"));
      const wasPlaying = playing !== null;
      playing = {
        clock: startClock(from, host.now(), rate),
        range,
        loop,
        handle: 0,
        awaitFrame: awaiting,
      };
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
      for (const b of [...barriers]) b(null);
      listeners.clear();
    },
  };
}
