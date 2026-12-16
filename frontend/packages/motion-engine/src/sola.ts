// Test support for the Sola film: the golden hashes, the seeded seek order of `sola_seek.rs`, and the
// film itself. Shared by the parity, seek and bench code so they read the goldens one way.

import { createHash } from "node:crypto";
import { MotionFilm, type MotionFonts } from "./index";
import { fixture, repoText } from "./testing";

export const SOLA_RASTER = { width: 1280, height: 720 } as const;

export interface FrameHashes {
  drawList: string;
  raster: string;
}

/** `sola-frames.tsv`: the native draw-list and 1280 × 720 raster SHA-256 of every frame. */
export function solaGoldens(): Map<number, FrameHashes> {
  const out = new Map<number, FrameHashes>();
  for (const line of repoText("backend/crates/agents-motion/tests/golden/sola-frames.tsv").split(
    "\n",
  )) {
    const [frame, drawList, raster] = line.split("\t");
    if (frame && drawList && raster) out.set(Number(frame), { drawList, raster });
  }
  return out;
}

export function solaScene(): string {
  return JSON.stringify(fixture<{ scene: unknown }>("motion-sola.json").scene);
}

export const loadSola = (fonts: MotionFonts): MotionFilm => MotionFilm.load(solaScene(), 2, fonts);

export const sha256 = (bytes: Uint8Array | Uint8ClampedArray): string =>
  createHash("sha256").update(bytes).digest("hex");

const M = (1n << 64n) - 1n;

/** The same seeded Fisher–Yates order as `seeded_permutation` in `tests/sola_seek.rs`. */
export function seededOrder(n: number, seed: bigint): number[] {
  const values = Array.from({ length: n }, (_, i) => i);
  let state = seed;
  for (let index = n - 1; index >= 1; index--) {
    state = (((state + 0x9e3779b97f4a7c15n) & M) * 0xbf58476d1ce4e5b9n) & M;
    let z = state;
    z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & M;
    z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & M;
    z ^= z >> 31n;
    const swap = Number(z % BigInt(index + 1));
    const a = values[index] as number;
    values[index] = values[swap] as number;
    values[swap] = a;
  }
  return values;
}

export const SOLA_SEED = 0x5eed1a2b7c4dn;
