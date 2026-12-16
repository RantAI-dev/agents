// E04 (T1 and T2): the WebAssembly build gives the native draw-list and 1280 × 720 raster SHA-256 of
// all 360 Sola frames, `tests/golden/sola-frames.tsv`, with no tolerance. Frames are rendered in the
// seeded random order of `sola_seek.rs`, spread over workers because one raster takes ~0.4 s.

import { expect, test } from "bun:test";
import { availableParallelism } from "node:os";
import { type FrameHashes, SOLA_SEED, seededOrder, solaGoldens } from "./sola";

const WORKERS = Math.max(1, Math.min(8, availableParallelism() - 1));

function renderShare(frames: number[]): Promise<(FrameHashes & { frame: number })[]> {
  const worker = new Worker(new URL("./parityWorker.ts", import.meta.url));
  return new Promise((resolve, reject) => {
    worker.onmessage = (e: MessageEvent) => {
      worker.terminate();
      resolve(e.data);
    };
    worker.onerror = (e) => {
      worker.terminate();
      reject(new Error(e.message));
    };
    worker.postMessage(frames);
  });
}

test(
  "E04: all 360 Sola frames match the native draw lists and rasters byte for byte",
  async () => {
    const golden = solaGoldens();
    expect(golden.size).toBe(360);
    const order = seededOrder(360, SOLA_SEED);
    const shares = Array.from({ length: WORKERS }, (_, w) =>
      order.filter((_, i) => i % WORKERS === w),
    );
    const results = (await Promise.all(shares.map(renderShare))).flat();
    expect(results.length).toBe(360);
    const mismatched = results
      .filter((r) => {
        const want = golden.get(r.frame);
        return want?.drawList !== r.drawList || want.raster !== r.raster;
      })
      .map((r) => r.frame);
    expect(mismatched).toEqual([]);
  },
  { timeout: 600_000 },
);
