// Binds a player's canvas to its engine worker: transfers the canvas, sizes each frame to the
// device, fetches stills with the user's session, and reports what the adapter confirms. The canvas
// keeps the last picture until the next build is ready.

import type { MotionFrameProof } from "@rantai/api-client";
import { EngineError } from "@rantai/motion-engine";
import { type CSSProperties, useEffect, useRef, useState } from "react";
import { type MotionAdapter, type Presented, createMotionAdapter } from "./adapter";
import { MAX_READ_SCHEMA, engineAssets } from "./engine";
import { type FrameSurface, type WorkerLike, createEngineClient, epochNow } from "./engineClient";
import type { MotionScene } from "./scene";
import { motionTelemetry, nowMs } from "./telemetry";
import type { FailureCode, PaintMode, StillBytes } from "./workerProtocol";

export interface StageState {
  status: "loading" | "ready" | "failed";
  reason: FailureCode | null;
  /** The last frame the adapter confirmed as painted. */
  frame: number;
  playing: boolean;
  /** The current picture is the engine's exact output for the loaded build. */
  exact: boolean;
  /** A newer request or a new build is pending. */
  pending: boolean;
  /** Identity of the current presentation; null before the first one. */
  buildKey: string | null;
  version: number | null;
  /** Candidate/content identity of the load this picture belongs to; null while none is shown. */
  slotKey: string | null;
  generation: number;
}

/** A presented event belongs to the load generation that is current on the page. */
export function presentationBelongsTo(
  geometryRevision: number,
  loadedGeneration: number | null,
): boolean {
  return loadedGeneration !== null && geometryRevision === loadedGeneration;
}

/** A paused exact frame repaints at the new size; a pending newer seek keeps its target. */
export function shouldRepaintForResize(
  presented: Presented | null,
  playing: boolean,
  pendingFrame: number | null = null,
): number | null {
  if (playing) return null;
  if (pendingFrame !== null) return pendingFrame;
  if (!presented || !presented.exact) return null;
  return presented.frame;
}

/** Overlays belong only to the settled exact picture of this build and version. */
export function overlaysAllowed(state: StageState, buildKey: string, version: number): boolean {
  return (
    state.status === "ready" &&
    state.exact &&
    !state.pending &&
    state.buildKey === buildKey &&
    state.version === version
  );
}

export interface MotionStage {
  canvasRef: React.RefObject<HTMLCanvasElement | null>;
  /** Changes on Retry, so the canvas is replaced: a transferred canvas cannot be taken back. */
  canvasKey: number;
  adapter: MotionAdapter | null;
  state: StageState;
  /** Seeks with a fresh sequence number, so it supersedes every earlier request. */
  seek: (frame: number) => void;
  /** The last presented picture, for pins: version, frame and geometry together. */
  presented: () => Presented | null;
  /**
   * Pauses and returns the settled picture of this build: the newest request's own exact paint.
   * Null while a paint is pending, before the first picture and after a failure.
   */
  freeze: () => Presented | null;
  /**
   * The settled picture once the pending paint lands: the one answering the newest request at the
   * time of the call. Null if a newer request, a new build or a failure overtakes it.
   */
  whenSettled: () => Promise<Presented | null>;
  retry: () => void;
}

const gcd = (a: number, b: number): number => (b === 0 ? a : gcd(b, a % b));

/**
 * The largest render target no wider than `maxWidth` with exactly the film's aspect ratio, which
 * the engine requires (`width × H = height × W`, both 16–3840).
 */
export function renderSize(filmWidth: number, filmHeight: number, maxWidth: number) {
  const g = gcd(filmWidth, filmHeight);
  const uw = filmWidth / g;
  const uh = filmHeight / g;
  const least = Math.ceil(16 / Math.min(uw, uh));
  const most = Math.floor(3840 / Math.max(uw, uh));
  const n = Math.min(most, Math.max(least, Math.floor(maxWidth / uw)));
  return { width: n * uw, height: n * uh };
}

/** Live frames are capped at a 720-pixel short edge; paused ones at the composition size (§4). */
export function paintSize(scene: MotionScene, cssWidth: number, dpr: number, mode: PaintMode) {
  const device = Math.round((cssWidth || scene.width) * (dpr || 1));
  let max = Math.min(device, scene.width);
  if (mode === "live") {
    const short = Math.min(scene.width, scene.height);
    max = Math.min(max, Math.floor((scene.width * 720) / short));
  }
  return renderSize(scene.width, scene.height, max);
}

/** Where a saved version's pixels come from besides the engine: the server's poster and stills. */
export interface MotionMedia {
  /** The native engine's poster of the version, shown while the player loads; null for a draft. */
  posterUrl: string | null;
  /** One asset as the server's normalized PNG (§7.5): the browser never decodes film pixels. */
  still: (assetId: string) => Promise<Uint8Array>;
  /** A confirmed frame still; present only on saved versions with proof fallback. */
  frameProof?: (frame: number, signal?: AbortSignal) => Promise<MotionFrameProof>;
}

/** Each asset's normalized PNG from the server; any failure is `asset_unavailable`. */
export async function fetchStills(
  scene: MotionScene,
  media: MotionMedia | undefined,
): Promise<StillBytes[]> {
  if (scene.assets.length === 0) return [];
  if (!media) throw new EngineError("asset_unavailable");
  return Promise.all(
    scene.assets.map(async (asset) => ({
      assetId: asset.id,
      bytes: await media.still(asset.id).catch(() => {
        throw new EngineError("asset_unavailable");
      }),
    })),
  );
}

interface Binding {
  adapter: MotionAdapter;
  dispose: () => void;
  timer: ReturnType<typeof setTimeout> | null;
}

// A canvas can be transferred once. StrictMode unmounts and remounts at once, so a binding outlives
// its effect by a task and the remount picks it up again.
const bindings = new WeakMap<HTMLCanvasElement, Binding>();

function bind(canvas: HTMLCanvasElement, media: () => MotionMedia | undefined): Binding {
  const known = bindings.get(canvas);
  if (known) {
    if (known.timer) clearTimeout(known.timer);
    known.timer = null;
    return known;
  }
  const worker = new Worker(new URL("./engineWorker.ts", import.meta.url), {
    type: "module",
    name: "motion-engine",
  });
  const client = createEngineClient(worker as unknown as WorkerLike, { now: epochNow });
  client.init(engineAssets(), canvas as unknown as FrameSurface);
  const adapter = createMotionAdapter({
    prepare: async (scene) => {
      const stills = await fetchStills(scene, media());
      await client.load(JSON.stringify(scene), MAX_READ_SCHEMA, stills);
    },
    paint: (scene, frame, mode) => {
      const { width, height } = paintSize(scene, canvas.clientWidth, window.devicePixelRatio, mode);
      const painted = client.paint(frame, mode, width, height);
      if (mode === "live") {
        painted.then(
          ({ ms }) => motionTelemetry().liveFrame(ms),
          (error: unknown) => {
            if (!(error instanceof EngineError && error.code === "superseded")) {
              motionTelemetry().failedFrame();
            }
          },
        );
      }
      return painted;
    },
    discardPaint: () => client.cancelPaint(),
    dropped: (_frame, mode) => {
      if (mode === "live") motionTelemetry().droppedFrame();
    },
    now: () => performance.now(),
    requestFrame: (cb) => requestAnimationFrame(() => cb()),
    cancelFrame: (h) => cancelAnimationFrame(h),
  });
  const binding: Binding = {
    adapter,
    timer: null,
    dispose: () => {
      adapter.dispose();
      client.dispose();
      bindings.delete(canvas);
    },
  };
  bindings.set(canvas, binding);
  return binding;
}

function release(canvas: HTMLCanvasElement) {
  const b = bindings.get(canvas);
  if (b) b.timer = setTimeout(b.dispose, 0);
}

const supported = (canvas: HTMLCanvasElement) =>
  typeof Worker !== "undefined" &&
  typeof WebAssembly !== "undefined" &&
  typeof canvas.getContext === "function";

export function useMotionStage(
  scene: MotionScene,
  options: {
    buildKey: string;
    version: number;
    media?: MotionMedia | undefined;
    /**
     * When the person opened this film (`nowMs()`), cleared once its first exact frame is timed.
     * Given only for the reviewing player, whose timings are `first_preview` and `warm_seek`.
     */
    opening?: { at: number | null } | undefined;
    /** Content identity of the load (e.g. a candidate digest), bound to every presentation. */
    contentKey?: string | undefined;
  },
): MotionStage {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [adapter, setAdapter] = useState<MotionAdapter | null>(null);
  const [state, setState] = useState<StageState>({
    status: "loading",
    reason: null,
    frame: 0,
    playing: false,
    exact: false,
    pending: true,
    buildKey: null,
    version: null,
    slotKey: null,
    generation: 0,
  });
  const loaded = useRef<{
    buildKey: string;
    version: number;
    generation: number;
    slotKey: string;
  } | null>(null);
  const seq = useRef(0);
  const generation = useRef(0);
  const last = useRef<Presented | null>(null);
  const media = useRef(options.media);
  media.current = options.media;
  const opening = useRef(options.opening);
  opening.current = options.opening;
  const shown = useRef(false);
  const playingRef = useRef(false);
  const seekAt = useRef<{ seq: number; at: number } | null>(null);
  /** The newest explicit seek still awaiting its exact presentation. */
  const pendingSeek = useRef<{ seq: number; frame: number } | null>(null);
  // A picture from the previous build is not the version being reviewed.
  const ofThisBuild = (p: Presented | null) =>
    p && p.geometryRevision === generation.current ? p : null;

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new attempt is a new canvas and worker
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    if (!supported(canvas)) {
      setState((s) => ({
        ...s,
        status: "failed",
        reason: "engine_unavailable",
        exact: false,
        pending: false,
        playing: false,
      }));
      return;
    }
    const { adapter: next } = bind(canvas, () => media.current);
    const timed = (presentedSeq: number) => {
      const open = opening.current;
      if (!open) return;
      if (!shown.current) {
        shown.current = true;
        if (open.at !== null) motionTelemetry().record("first_preview", nowMs() - open.at);
        open.at = null;
      } else if (seekAt.current && seekAt.current.seq === presentedSeq) {
        motionTelemetry().record("warm_seek", nowMs() - seekAt.current.at);
        seekAt.current = null;
      }
    };
    const off = next.subscribe((e) => {
      if (e.type === "presented") {
        const target = loaded.current;
        // A late paint from a superseded build generation is never the current picture.
        if (!target || !presentationBelongsTo(e.geometryRevision, target.generation)) return;
        if (
          pendingSeek.current &&
          e.seq >= pendingSeek.current.seq &&
          e.frame === pendingSeek.current.frame
        ) {
          pendingSeek.current = null;
        }
        if (e.exact) timed(e.seq);
        last.current = {
          token: e.token,
          seq: e.seq,
          frame: e.frame,
          geometryRevision: e.geometryRevision,
          exact: e.exact,
        };
        const settled = next.settled();
        setState((s) => ({
          ...s,
          status: "ready",
          reason: null,
          frame: e.frame,
          exact: e.exact,
          pending: settled === null,
          buildKey: target.buildKey,
          version: target.version,
          slotKey: target.slotKey,
          generation: target.generation,
        }));
      } else if (e.type === "playback") {
        playingRef.current = e.playing;
        setState((s) => ({
          ...s,
          playing: e.playing,
          pending: e.playing || next.settled() === null,
        }));
      } else if (e.type === "failed") {
        pendingSeek.current = null;
        setState((s) => ({
          ...s,
          status: "failed",
          reason: e.reason,
          playing: false,
          exact: false,
          pending: false,
        }));
      }
    });
    // A paused frame follows the element's size and pixel ratio; the frame number stays.
    let width = canvas.clientWidth;
    const ro =
      typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver(() => {
            if (canvas.clientWidth === width) return;
            width = canvas.clientWidth;
            const frame = shouldRepaintForResize(
              last.current,
              playingRef.current,
              pendingSeek.current?.frame ?? null,
            );
            if (frame === null) return;
            seq.current += 1;
            pendingSeek.current = { seq: seq.current, frame };
            setState((s) => ({ ...s, pending: true, exact: false }));
            next.seek(frame, seq.current);
          });
    ro?.observe(canvas);
    const hidden = () => document.hidden && next.pause();
    document.addEventListener("visibilitychange", hidden);
    setAdapter(next);
    return () => {
      document.removeEventListener("visibilitychange", hidden);
      ro?.disconnect();
      off();
      release(canvas);
      setAdapter(null);
    };
  }, [attempt]);

  useEffect(() => {
    if (!adapter) return;
    generation.current += 1;
    pendingSeek.current = null;
    const slotKey = options.contentKey ?? `${options.buildKey}:${options.version}`;
    loaded.current = {
      buildKey: options.buildKey,
      version: options.version,
      generation: generation.current,
      slotKey,
    };
    setState((s) => ({
      ...s,
      pending: true,
      exact: false,
      buildKey: options.buildKey,
      version: options.version,
      slotKey: null,
      generation: generation.current,
    }));
    adapter.load({
      buildKey: options.buildKey,
      version: options.version,
      generation: generation.current,
      scene,
    });
  }, [adapter, scene, options.buildKey, options.version, options.contentKey]);

  return {
    canvasRef,
    canvasKey: attempt,
    adapter,
    state,
    seek: (frame) => {
      seq.current += 1;
      pendingSeek.current = { seq: seq.current, frame };
      setState((s) => ({ ...s, pending: true, exact: false }));
      // Only a paused seek ends on an exact frame; one during playback paints live.
      seekAt.current =
        shown.current && !playingRef.current ? { seq: seq.current, at: nowMs() } : seekAt.current;
      adapter?.seek(frame, seq.current);
    },
    presented: () => last.current,
    freeze: () => {
      seq.current += 1;
      const frozen = ofThisBuild(adapter?.freeze(seq.current) ?? null);
      if (!frozen) setState((s) => ({ ...s, pending: true, exact: false }));
      return frozen;
    },
    whenSettled: () => (adapter ? adapter.whenSettled().then(ofThisBuild) : Promise.resolve(null)),
    retry: () => {
      last.current = null;
      setState({
        status: "loading",
        reason: null,
        frame: state.frame,
        playing: false,
        exact: false,
        pending: true,
        buildKey: null,
        version: null,
        slotKey: null,
        generation: 0,
      });
      setAttempt((a) => a + 1);
    },
  };
}

/** The canvas keeps the film's aspect ratio; CSS letterboxes it with `--mp-ratio`. */
export function screenStyle(scene: MotionScene): CSSProperties {
  const ratio = `${scene.width} / ${scene.height}`;
  return { aspectRatio: ratio, "--mp-ratio": ratio } as CSSProperties;
}

/** The ratio alone, for a player whose compact stage is sized from its width. */
export function ratioStyle(scene: MotionScene): CSSProperties {
  return { "--mp-ratio": `${scene.width} / ${scene.height}` } as CSSProperties;
}
