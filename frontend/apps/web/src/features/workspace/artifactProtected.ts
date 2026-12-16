// Coverage counts for protected intervals: linear in the content and interval count, handling
// nested, overlapping and out-of-order spans.

import type { Span } from "./artifactCloseHtml";

let visits = 0;

/** Test gate: reset the count of interval and lookup visits. */
export function resetIntervalVisits(): void {
  visits = 0;
}

/** Test gate: how many intervals and protected lookups the recovery path visited. */
export function intervalVisits(): number {
  return visits;
}

export function protectedCoverage(len: number, protectedSpans: readonly Span[]): Int32Array {
  if (!protectedSpans.length) return new Int32Array(0);
  const cover = new Int32Array(len + 1);
  visits += protectedSpans.length;
  for (const [start, end] of protectedSpans) {
    const s = Math.min(Math.max(start, 0), len);
    const e = Math.min(Math.max(end, 0), len);
    if (s < e) {
      cover[s] = (cover[s] ?? 0) + 1;
      cover[e] = (cover[e] ?? 0) - 1;
    }
  }
  let running = 0;
  for (let i = 0; i < cover.length; i++) {
    running += cover[i] ?? 0;
    cover[i] = running;
  }
  return cover;
}

export function protectedContains(cover: Int32Array, at: number): boolean {
  visits++;
  return (cover[at] ?? 0) > 0;
}
