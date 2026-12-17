// Binds a player's canvas to its engine worker: transfers the canvas, sizes each frame to the
// device, fetches stills with the user's session, and reports what the adapter confirms. The canvas
// keeps the last picture until the next build is ready.

import { EngineError } from "@rantai/motion-engine";
import { type CSSProperties, useEffect, useRef, useState } from "react";
import {
  type AdapterEvent,
  type MotionAdapter,
  type Presented,
  createMotionAdapter,
} from "./adapter";
import { MAX_READ_SCHEMA, engineAssets } from "./engine";
import { type WorkerLike, createEngineClient } from "./engineClient";
import type { MotionScene } from "./scene";
import { motionTelemetry, nowMs } from "./telemetry";
import type { FailureCode, PaintMode, StillBytes } from "./workerProtocol";

export interface StageState {
  status: "loading" | "ready" | "failed";
  reason: FailureCode | null;
  /** The last frame the adapter confirmed as painted. */
  frame: number;
  playing: boolean;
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
  /** Pauses and confirms the picture on screen; a click pins this frame, never a later one. */
  freeze: () => Presented | null;
  /** The frozen frame once the engine drew it: at once if it did, after the repaint if not. */
  whenExact: (frame: number) => Promise<Presented | null>;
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
  const offscreen = canvas.transferControlToOffscreen();
  const worker = new Worker(new URL("./engineWorker.ts", import.meta.url), {
    type: "module",
    name: "motion-engine",
  });
  const client = createEngineClient(worker as unknown as WorkerLike);
  client.init(engineAssets(), offscreen);
  const adapter = createMotionAdapter({
    prepare: async (scene) => {
      const stills = await fetchStills(scene, media());
      await client.load(JSON.stringify(scene), MAX_READ_SCHEMA, stills);
    },
    paint: (scene, frame, mode) => {
      const { width, height } = paintSize(scene, canvas.clientWidth, window.devicePixelRatio, mode);
      const started = nowMs();
      const painted = client.paint(frame, mode, width, height);
      if (mode === "live") {
        painted.then(
          () => motionTelemetry().liveFrame(nowMs() - started),
          () => undefined,
        );
      }
      return painted;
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
  typeof canvas.transferControlToOffscreen === "function";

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
  });
  const seq = useRef(0);
  const generation = useRef(0);
  const last = useRef<Presented | null>(null);
  const waiters = useRef(new Set<(e: AdapterEvent) => void>());
  const media = useRef(options.media);
  media.current = options.media;
  const opening = useRef(options.opening);
  opening.current = options.opening;
  const shown = useRef(false);
  const seekAt = useRef<{ seq: number; at: number } | null>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new attempt is a new canvas and worker
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    if (!supported(canvas)) {
      setState((s) => ({ ...s, status: "failed", reason: "engine_unavailable" }));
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
      for (const w of [...waiters.current]) w(e);
      if (e.type === "presented") {
        if (e.exact) timed(e.seq);
        last.current = {
          seq: e.seq,
          frame: e.frame,
          geometryRevision: e.geometryRevision,
          exact: e.exact,
        };
        setState((s) => ({ ...s, status: "ready", reason: null, frame: e.frame }));
      } else if (e.type === "playback") setState((s) => ({ ...s, playing: e.playing }));
      else if (e.type === "failed") {
        setState((s) => ({ ...s, status: "failed", reason: e.reason, playing: false }));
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
            const shown = last.current;
            if (shown && !shown.exact) return;
            if (shown) {
              seq.current += 1;
              next.seek(shown.frame, seq.current);
            }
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
    adapter.load({
      buildKey: options.buildKey,
      version: options.version,
      generation: generation.current,
      scene,
    });
  }, [adapter, scene, options.buildKey, options.version]);

  return {
    canvasRef,
    canvasKey: attempt,
    adapter,
    state,
    seek: (frame) => {
      seq.current += 1;
      // Only a paused seek ends on an exact frame; one during playback paints live.
      seekAt.current =
        shown.current && !state.playing ? { seq: seq.current, at: nowMs() } : seekAt.current;
      adapter?.seek(frame, seq.current);
    },
    presented: () => last.current,
    freeze: () => {
      seq.current += 1;
      const shown = adapter?.freeze(seq.current) ?? null;
      // A picture from the previous build is not the version being reviewed.
      return shown && shown.geometryRevision === generation.current ? shown : null;
    },
    whenExact: (frame) => {
      const shown = last.current;
      if (shown?.exact && shown.frame === frame) return Promise.resolve(shown);
      return new Promise((resolve) => {
        const done = (value: Presented | null) => {
          waiters.current.delete(wait);
          resolve(value);
        };
        const wait = (e: AdapterEvent) => {
          if (e.type === "failed") done(null);
          else if (e.type === "presented" && e.exact) done(e.frame === frame ? e : null);
        };
        waiters.current.add(wait);
      });
    },
    retry: () => {
      last.current = null;
      setState({ status: "loading", reason: null, frame: state.frame, playing: false });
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
