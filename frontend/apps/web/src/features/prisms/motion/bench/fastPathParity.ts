// E05: the canvas fast path against the engine on all 360 Sola frames at 1280 × 720, tier T3
// (spec §7.7): per frame, mean absolute channel difference ≤ 2/255 and at most 0.5% of pixels
// with any channel more than 32 apart. Runs in a browser page built by `scripts/motion-bench.sh`.

import type { MotionFilm } from "@rantai/motion-engine";
import { decodeDrawList } from "@rantai/motion-engine/drawlist";
import { replayFrame, surfacePool } from "../fastPath";

export const T3 = { meanAbs: 2 / 255, farShare: 0.005, far: 32 } as const;

export interface FrameDiff {
  frame: number;
  /** Mean absolute channel difference, 0–1. */
  meanAbs: number;
  /** Share of pixels with any channel difference above 32. */
  farShare: number;
}

/** Compares two straight-alpha RGBA buffers of the same size. */
export function diffFrames(frame: number, a: Uint8ClampedArray, b: Uint8ClampedArray): FrameDiff {
  if (a.length !== b.length || a.length % 4 !== 0) throw new Error("size mismatch");
  let sum = 0;
  let far = 0;
  for (let i = 0; i < a.length; i += 4) {
    let worst = 0;
    for (let c = 0; c < 4; c++) {
      const d = Math.abs((a[i + c] as number) - (b[i + c] as number));
      sum += d;
      if (d > worst) worst = d;
    }
    if (worst > T3.far) far++;
  }
  return { frame, meanAbs: sum / a.length / 255, farShare: far / (a.length / 4) };
}

export const withinT3 = (d: FrameDiff) => d.meanAbs <= T3.meanAbs && d.farShare <= T3.farShare;

export interface ParityReport {
  frames: number;
  failures: FrameDiff[];
  worstMeanAbs: FrameDiff;
  worstFarShare: FrameDiff;
  ms: number;
}

/** Engine raster against fast-path replay for every frame; `images` are the decoded stills. */
export function fastPathParity(
  film: MotionFilm,
  filmWidth: number,
  images: ReadonlyMap<string, CanvasImageSource> = new Map(),
  width = 1280,
  height = 720,
): ParityReport {
  const started = performance.now();
  const canvas = new OffscreenCanvas(width, height);
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) throw new Error("no 2d context");
  const pool = surfacePool(width, height);
  const diffs: FrameDiff[] = [];
  for (let frame = 0; frame < film.durationFrames; frame++) {
    const engine = film.render(frame, width, height);
    replayFrame(
      { ctx, k: width / filmWidth, images, ...pool },
      decodeDrawList(film.drawList(frame)),
    );
    diffs.push(diffFrames(frame, engine, ctx.getImageData(0, 0, width, height).data));
  }
  const worst = (key: "meanAbs" | "farShare") =>
    diffs.reduce((w, d) => (d[key] > w[key] ? d : w), diffs[0] as FrameDiff);
  return {
    frames: diffs.length,
    failures: diffs.filter((d) => !withinT3(d)),
    worstMeanAbs: worst("meanAbs"),
    worstFarShare: worst("farShare"),
    ms: performance.now() - started,
  };
}
