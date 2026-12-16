// Binds the in-process adapter to a canvas: sizes the backing store to the device, paints with the
// evaluator, and reports what the adapter confirms. The canvas holds the last picture until ready.

import { type CSSProperties, useEffect, useRef, useState } from "react";
import { type MotionAdapter, type Presented, createInProcessAdapter } from "./adapter";
import { type AssetImages, loadAssetImages, loadFonts, paintFrame } from "./draw";
import type { MotionScene } from "./scene";

export interface StageState {
  status: "loading" | "ready" | "failed";
  /** The last frame the adapter confirmed as painted. */
  frame: number;
  playing: boolean;
}

export interface MotionStage {
  canvasRef: React.RefObject<HTMLCanvasElement | null>;
  adapter: MotionAdapter | null;
  state: StageState;
  /** Seeks with a fresh sequence number, so it supersedes every earlier request. */
  seek: (frame: number) => void;
  /** The last presented picture, for pins: version, frame and geometry together. */
  presented: () => Presented | null;
  /** Pauses and confirms the picture on screen; a click pins this frame, never a later one. */
  freeze: () => Presented | null;
}

export function useMotionStage(
  scene: MotionScene,
  options: {
    buildKey: string;
    version: number;
    fileUrl?: ((fileId: string) => string) | undefined;
  },
): MotionStage {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [adapter, setAdapter] = useState<MotionAdapter | null>(null);
  const [state, setState] = useState<StageState>({ status: "loading", frame: 0, playing: false });
  const seq = useRef(0);
  const generation = useRef(0);
  const last = useRef<Presented | null>(null);
  const fileUrl = useRef(options.fileUrl);
  fileUrl.current = options.fileUrl;

  useEffect(() => {
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d") ?? null;
    if (!canvas || !ctx) {
      setState((s) => ({ ...s, status: "failed" }));
      return;
    }
    let images: AssetImages = new Map();
    let shown: MotionScene | null = null;
    const scale = () => canvas.width / (shown?.width ?? (canvas.width || 1));
    // The backing store follows the element's size and the device pixel ratio; the frame stays.
    const fit = () => {
      if (!shown) return;
      const dpr = window.devicePixelRatio || 1;
      const width = Math.max(1, Math.round(canvas.clientWidth * dpr));
      const height = Math.max(1, Math.round((width * shown.height) / shown.width));
      if (canvas.width === width && canvas.height === height) return;
      canvas.width = width;
      canvas.height = height;
      if (last.current) paintFrame(ctx, shown, last.current.frame, images, scale());
    };
    const next = createInProcessAdapter({
      paint: (s, frame) => {
        shown = s;
        paintFrame(ctx, s, frame, images, scale());
      },
      prepare: async (s) => {
        const url = fileUrl.current;
        const [loaded] = await Promise.all([
          url ? loadAssetImages(s, url) : new Map<string, CanvasImageSource | null>(),
          loadFonts(s),
        ]);
        images = loaded;
        shown = s;
        fit();
      },
      now: () => performance.now(),
      requestFrame: (cb) => requestAnimationFrame(() => cb()),
      cancelFrame: (h) => cancelAnimationFrame(h),
    });
    const ro = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(fit);
    ro?.observe(canvas);
    const off = next.subscribe((e) => {
      if (e.type === "presented") {
        last.current = { seq: e.seq, frame: e.frame, geometryRevision: e.geometryRevision };
        setState((s) => ({ ...s, status: "ready", frame: e.frame }));
      } else if (e.type === "playback") setState((s) => ({ ...s, playing: e.playing }));
      else if (e.type === "failed") setState((s) => ({ ...s, status: "failed", playing: false }));
    });
    const hidden = () => document.hidden && next.pause();
    document.addEventListener("visibilitychange", hidden);
    setAdapter(next);
    return () => {
      document.removeEventListener("visibilitychange", hidden);
      ro?.disconnect();
      off();
      next.dispose();
      setAdapter(null);
    };
  }, []);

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
    adapter,
    state,
    seek: (frame) => {
      seq.current += 1;
      adapter?.seek(frame, seq.current);
    },
    presented: () => last.current,
    freeze: () => {
      seq.current += 1;
      const shown = adapter?.freeze(seq.current) ?? null;
      // A picture from the previous build is not the version being reviewed.
      return shown && shown.geometryRevision === generation.current ? shown : null;
    },
  };
}

/** The canvas keeps the film's aspect ratio; CSS letterboxes it with `--mp-ratio`. */
export function screenStyle(scene: MotionScene): CSSProperties {
  const ratio = `${scene.width} / ${scene.height}`;
  return { aspectRatio: ratio, "--mp-ratio": ratio } as CSSProperties;
}
