/**
 * The incognito disguise for the pixel mascot: a fedora and dark shades, in the mascot's own
 * 130×100 logo units. `k` runs 0 → 1 as the disguise goes on — the hat drops in from above
 * first, then the shades slide down — so a reduced-motion jump to 1 shows the finished look.
 *
 * Regions follow `field.ts`: 0 face (day gleam), 3 frame (night gleam), 8 brand band,
 * 9 hat felt, 10 lens.
 */

export const SPY_BOUNDS = { x0: -20, x1: 146, y0: -48, y1: 106 } as const;

const HAT = { x: 61.5, y: 3, tilt: -0.09, brim: 77, crown: 40, height: 40 } as const;
const LENS = { y: 47, hw: 17, hh: 11.5, frame: 4.8 } as const;
const LENSES = [34.5, 73.5] as const;
const COS = Math.cos(HAT.tilt);
const SIN = Math.sin(HAT.tilt);

const clamp01 = (n: number) => Math.max(0, Math.min(1, n));
const easeOut = (k: number) => 1 - (1 - k) ** 3;

function sdBox(px: number, py: number, bx: number, by: number, r: number): number {
  const qx = Math.abs(px) - bx + r;
  const qy = Math.abs(py) - by + r;
  return Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0) - r;
}

/** Fedora: curled brim, brand-blue band, tapered crown with the centre pinch. */
function hat(lx: number, ly: number, k: number): [number, number] | null {
  const drop = (1 - easeOut(clamp01(k / 0.6))) * 90;
  const hx = lx - HAT.x;
  const hy = ly - HAT.y + drop;
  const rx = hx * COS + hy * SIN;
  const ry = -hx * SIN + hy * COS;

  const e = Math.min(1, Math.abs(rx) / HAT.brim);
  const curl = 8 * e ** 4;
  if (Math.abs(rx) <= HAT.brim && ry <= 5 - curl * 0.4 && ry >= -5 - curl) {
    // Top face of the brim catches the light; the underside sits in shadow.
    return [ry < -curl ? 0.95 - 0.25 * e : 0.5, 9];
  }
  if (ry > -4.5 || ry < -HAT.height - 2) return null;
  const up = -ry - 4.5;
  const half = HAT.crown - up * 0.16;
  if (Math.abs(rx) > half) return null;
  const pinch = 7 * Math.exp(-((rx / 12) ** 2));
  const corner = Math.max(0, Math.abs(rx) - (half - 9)) ** 2 / 7;
  if (up > HAT.height - pinch - corner) return null;
  if (up < 8) return [0.95, 8];
  const nx = rx / (half + 4);
  const ny = (up - 22) / 26;
  const crease = Math.abs(Math.abs(rx) - 11) < 2.2 && up > HAT.height - 16 ? -0.22 : 0;
  return [clamp01(0.82 - 0.26 * nx + 0.12 * ny + crease), 9];
}

/** Wayfarer shades: dark lenses, a frame, a bridge, a temple arm and a pixel gleam. */
function shades(lx: number, ly: number, k: number, night: boolean, glint: number) {
  const on = clamp01((k - 0.55) / 0.45);
  if (on <= 0) return null;
  const cy = LENS.y - (1 - easeOut(on)) * 26;
  const dy = ly - cy;
  if (dy < -LENS.hh - LENS.frame - 1 || dy > LENS.hh + LENS.frame + 1) return null;
  const frame: [number, number] = [0.92, 3];
  for (const [n, cx] of LENSES.entries()) {
    const dx = lx - cx;
    const d = sdBox(dx, dy, LENS.hw, LENS.hh, dy < 0 ? 4 : 10);
    if (d <= 0) {
      const gleam = Math.abs(dx + dy + 13) < 3.2 && dy < 1;
      const spark = n === 1 && glint >= 0 && Math.abs(dx + dy + 3) < 2.4 && dy < 6;
      if (gleam || spark)
        return night ? ([0.99, 3] as [number, number]) : ([0.99, 0] as [number, number]);
      return [clamp01(0.3 + 0.32 * ((dy + LENS.hh) / (2 * LENS.hh))), 10] as [number, number];
    }
    if (d <= LENS.frame) return frame;
  }
  if (lx > 51.5 && lx < 56.5 && dy > -LENS.hh && dy < -LENS.hh + 5) return frame;
  if (lx > 90 && lx < 109 && dy > -LENS.hh + 1 && dy < -LENS.hh + 5.5) return frame;
  return null;
}

/** Light and region for the disguise at a mascot-space point, or null where it is absent. */
export function disguise(
  lx: number,
  ly: number,
  k: number,
  phase: number,
  glint: number,
): [number, number] | null {
  if (k <= 0) return null;
  return shades(lx, ly, k, phase > 0.5, glint) ?? hat(lx, ly, k);
}
