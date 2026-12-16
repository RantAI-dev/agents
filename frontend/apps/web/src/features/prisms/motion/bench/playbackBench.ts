// E09: the live-playback measurement of spec §4. Through the real engine worker and its client:
// load Sola, render frames 0–29 once to warm caches, then play all 360 frames in order three times
// at 1280 × 720, taking each frame's time from the worker receiving `render` to `painted`.
// Measured twice: engine-only (`exact`, the engine rasterises every frame) and the player's live
// path (`live`, which switches to the canvas fast path once the engine misses the budget).

import type { EngineClient } from "../engineClient";
import type { PaintMode } from "../workerProtocol";

export const WIDTH = 1280;
export const HEIGHT = 720;
const BUDGET_P95 = 25;
const SLOW_MS = 33.3;

export interface PathStats {
  path: "engine" | "live";
  frames: number;
  mean: number;
  p50: number;
  p95: number;
  max: number;
  /** Percent of frames above 33.3 ms. */
  slowPct: number;
  /** Frames the fast path drew rather than the engine. */
  fastFrames: number;
  pass: boolean;
}

const quantile = (sorted: number[], q: number) =>
  sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * q) - 1))] ?? 0;

export function summarize(path: PathStats["path"], ms: number[], fastFrames: number): PathStats {
  const sorted = [...ms].sort((a, b) => a - b);
  const slowPct = (100 * ms.filter((t) => t > SLOW_MS).length) / Math.max(1, ms.length);
  const p95 = quantile(sorted, 0.95);
  return {
    path,
    frames: ms.length,
    mean: ms.reduce((a, b) => a + b, 0) / Math.max(1, ms.length),
    p50: quantile(sorted, 0.5),
    p95,
    max: sorted.at(-1) ?? 0,
    slowPct,
    fastFrames,
    pass: p95 <= BUDGET_P95 && slowPct <= 1,
  };
}

/** One measured pass; `passes` of 360 frames after warming frames 0–29. */
export async function measure(
  client: EngineClient,
  sceneJson: string,
  mode: PaintMode,
  passes = 3,
): Promise<PathStats> {
  const { durationFrames } = await client.load(sceneJson, 2, []);
  for (let f = 0; f < Math.min(30, durationFrames); f++) await client.paint(f, mode, WIDTH, HEIGHT);
  const ms: number[] = [];
  let fastFrames = 0;
  for (let pass = 0; pass < passes; pass++) {
    for (let f = 0; f < durationFrames; f++) {
      const r = await client.paint(f, mode, WIDTH, HEIGHT);
      ms.push(r.ms);
      if (!r.exact) fastFrames++;
    }
  }
  return summarize(mode === "exact" ? "engine" : "live", ms, fastFrames);
}
