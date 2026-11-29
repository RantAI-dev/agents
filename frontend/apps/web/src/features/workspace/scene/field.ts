/**
 * The RantAI Agents pixel scene: the mascot over an office skyline, as a pure function of
 * position, time and day/night phase. Ported from RantAI-Agents v1
 * (`src/components/agent-scene/agent-scene.tsx`), kept to the subtle Chat Home variant.
 *
 * Ink regions: 0 sky, 1 mascot shell, 2 towers, 3 eyes and cream windows, 4 moon,
 * 5 stars and clouds, 6 sun, 7 amber windows, 8 brand-sky accents (ear node, glass, beacons),
 * 9 spy hat felt, 10 spy lenses, 11 sunset glow. Incognito dresses the mascot (`spy.ts`) and
 * turns the scene to senja: the `MOOD` inks, a sun parked low over the skyline, and a warm
 * glow dithered into the violet sky above the horizon. Region 11 only appears in incognito.
 */

import { SPY_BOUNDS, disguise } from "./spy";

const INKS = {
  day: [
    "#5d7ea8",
    "#050A30",
    "#334866",
    "#050A30",
    "#3a6ea5",
    "#94b0d1",
    "#e08a1e",
    "#d9913b",
    "#1e88e5",
    "#2b3046",
    "#050A30",
    "#5d7ea8",
  ],
  night: [
    "#2e456e",
    "#8fcaff",
    "#2a3f66",
    "#f4efe3",
    "#f4efe3",
    "#9fb4d6",
    "#f2b04a",
    "#f2c16b",
    "#5cb6f9",
    "#a3abc6",
    "#5b54b0",
    "#2e456e",
  ],
} as const;

/**
 * Incognito (senja) inks: plum-violet sky over plum-indigo towers, honey windows, a coral sun
 * and a rose-gold brand accent. Saturated on purpose — `DIM` pulls every ink most of the way
 * to the page base, so these read as pastel dusk on white and deep ember on black.
 */
const MOOD = {
  day: [
    "#7048b0",
    "#2a1648",
    "#4b2f86",
    "#2a1648",
    "#a088d8",
    "#ff7f6a",
    "#ff4d14",
    "#f08a00",
    "#f0604a",
    "#2a1a3e",
    "#1a0e2e",
    "#ff6a1a",
  ],
  night: [
    "#6a3aa8",
    "#ffc29a",
    "#4a2a78",
    "#fff0d8",
    "#f4e8ff",
    "#ffd2ec",
    "#ffa030",
    "#ffb340",
    "#ff6a8a",
    "#c4a0e8",
    "#6a40b0",
    "#ff6a2a",
  ],
} as const;

/** Page colour the scene fades into; matches `bgBase` in tokens.json. */
const BASE = { day: "#ffffff", night: "#0a0c0e" } as const;
/** How far inks are pulled toward the base, so body text stays ≥ 4.5:1 over any pixel. */
const DIM = { day: 0.65, night: 0.69 } as const;

export const BAYER = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5].map(
  (v) => (v + 0.5) / 16,
);
export const STILL_T = 6;

const HZ = 0.62;
const SUN = { x: 0.16, r: 0.064 };
const MOON = { x: 0.84, r: 0.058 };
const UP = 0.17;
const MASCOT = { x: 0.5, y: 0.28, scale: 0.24 };
/** Where the senja sun settles: low in the gap under the mascot, just over the skyline. */
const SET = { x: 0.5, v: HZ - 0.11 };

export type Rgb = readonly [number, number, number];
export interface MascotPose {
  readonly bob: number;
  readonly eye: number;
  readonly pulse: number;
  /** Progress of the spy shades' glint (0–1), or −1 between glints. */
  readonly glint: number;
}
export const REST_POSE: MascotPose = { bob: 0, eye: 1, pulse: 0.35, glint: -1 };

function hash(i: number, j: number): number {
  const s = Math.sin(i * 127.1 + j * 311.7) * 43758.5453;
  return s - Math.floor(s);
}

const BLINK = { every: 8.5, jitter: 1.4, dur: 0.13, salt: 19 } as const;
const PULSE = { every: 4.8, jitter: 0.4, dur: 2.2, salt: 41 } as const;
const GLINT = { every: 6.2, jitter: 0.8, dur: 0.5, salt: 73 } as const;

function eventAt(t: number, e: typeof BLINK | typeof PULSE | typeof GLINT): number {
  const n = Math.floor(t / e.every);
  for (let k = n - 1; k <= n + 1; k++) {
    const start = e.every * (k + 0.5) + e.jitter * (2 * hash(k, e.salt) - 1);
    if (t >= start && t < start + e.dur) return (t - start) / e.dur;
  }
  return -1;
}

export function poseFor(t: number, still: boolean): MascotPose {
  if (still) return REST_POSE;
  return {
    bob: 0.01 * Math.sin((2 * Math.PI * t) / 4.4),
    eye: eventAt(t, BLINK) >= 0 ? 0 : 1,
    pulse: eventAt(t, PULSE),
    glint: eventAt(t, GLINT),
  };
}

function sdRoundedBox(px: number, py: number, bx: number, by: number, r: number): number {
  const qx = Math.abs(px) - bx + r;
  const qy = Math.abs(py) - by + r;
  return Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0) - r;
}

function shellLight(nx: number, ny: number, phase: number): number {
  const nz = Math.sqrt(Math.max(0.05, 1 - Math.min(0.95, nx * nx + ny * ny)));
  const lx = -0.62 + 1.24 * phase;
  const ly = -0.52;
  const lz = 0.62;
  const diffuse = Math.max(0, (nx * lx + ny * ly + nz * lz) / Math.hypot(lx, ly, lz));
  const rim = (1 - nz) ** 1.6 * Math.max(0, (nx * lx + ny * ly) / Math.hypot(lx, ly));
  return Math.min(1, 0.24 + 0.46 * diffuse + 0.36 * rim);
}

/** Light-to-ink curve per region; day prints dark ink on white, night glows on black. */
export function toInk(light: number, region: number, night: boolean): number {
  if (night) return region === 5 ? 0.58 : light;
  const day = [
    (1 - light) * 0.28,
    0.56 + (1 - light) * 0.44,
    0.26 + light * 0.54,
    0.99,
    0.45,
    0.14,
    0.62 + 0.38 * light,
    0.52 + 0.4 * light,
    Math.min(1, 0.42 + 0.56 * light),
    0.78 + 0.21 * (1 - light),
    0.99,
    0.1 + 0.62 * light,
  ];
  return day[region] ?? 0;
}

interface Tower {
  u0: number;
  u1: number;
  top: number;
  setback?: number;
  spire?: boolean;
  glass?: boolean;
}

const BACK: readonly Tower[] = [
  { u0: 0.0, u1: 0.075, top: 0.44, glass: true },
  { u0: 0.065, u1: 0.145, top: 0.34, setback: 0.6, spire: true },
  { u0: 0.135, u1: 0.215, top: 0.48, glass: true },
  { u0: 0.205, u1: 0.29, top: 0.38, setback: 0.7 },
  { u0: 0.28, u1: 0.37, top: 0.52 },
  { u0: 0.36, u1: 0.445, top: 0.46, glass: true },
  { u0: 0.555, u1: 0.64, top: 0.45, glass: true },
  { u0: 0.63, u1: 0.715, top: 0.36, setback: 0.65, spire: true },
  { u0: 0.705, u1: 0.79, top: 0.49 },
  { u0: 0.78, u1: 0.87, top: 0.33, setback: 0.58, spire: true, glass: true },
  { u0: 0.86, u1: 0.94, top: 0.42 },
  { u0: 0.93, u1: 1.0, top: 0.47, glass: true },
];

const FRONT: readonly Tower[] = [
  { u0: 0.015, u1: 0.105, top: 0.56, glass: true },
  { u0: 0.115, u1: 0.195, top: 0.49, setback: 0.66 },
  { u0: 0.21, u1: 0.315, top: 0.59, glass: true },
  { u0: 0.33, u1: 0.415, top: 0.63 },
  { u0: 0.425, u1: 0.575, top: 0.71, glass: true },
  { u0: 0.585, u1: 0.675, top: 0.6 },
  { u0: 0.69, u1: 0.785, top: 0.54, setback: 0.68, glass: true },
  { u0: 0.8, u1: 0.895, top: 0.47, spire: true },
  { u0: 0.905, u1: 0.99, top: 0.55, glass: true },
];

function windowInk(
  b: Tower,
  isFront: boolean,
  ci: number,
  ri: number,
  idx: number,
  layer: number,
  t: number,
  dusk: boolean,
  depth: number,
): [number, number] {
  const seed = hash(ci * 13 + idx * 37 + layer * 101, ri * 29 + idx * 7);
  const slow = hash(ci + idx * 17, ri + Math.floor(t / 12));
  const occupied = seed > (isFront ? 0.44 : 0.56) || (seed > 0.34 && slow > 0.72);
  if (dusk) {
    if (!occupied) return [(isFront ? 0.14 : 0.1) * depth, 2];
    const kind = hash(ci * 7 + idx, ri * 11);
    const bright = (isFront ? 0.84 : 0.52) * depth;
    if (b.glass && kind > 0.62) return [bright, 8];
    if (kind > 0.32) return [bright * 0.96, 7];
    return [bright * 0.9, 3];
  }
  if (b.glass) return [((ri + ci) % 5 === 0 ? 0.75 : 0.48) * depth, 8];
  return [(occupied ? 0.22 : 0.42) * depth, 2];
}

function skyline(
  u: number,
  v: number,
  t: number,
  phase: number,
  spy: number,
): [number, number] | null {
  // Senja switches the office lights on even by day, halfway through the disguise.
  const dusk = phase > 0.45 || spy > 0.5;
  for (let layer = 0; layer < 2; layer++) {
    const isFront = layer === 0;
    const list = isFront ? FRONT : BACK;
    for (const [idx, b] of list.entries()) {
      const bw = b.u1 - b.u0;
      const mid = (b.u0 + b.u1) * 0.5;
      if (b.spire) {
        const tip = b.top - 0.065;
        if (Math.abs(u - mid) < 0.0022 && v >= tip && v < b.top) {
          if (v < tip + 0.011 && 0.5 + 0.5 * Math.sin(t * 2.4 + idx * 1.7) > 0.45) return [0.95, 8];
          return [isFront ? 0.58 : 0.36, 2];
        }
      }
      if (u < b.u0 || u > b.u1 || v < b.top) continue;
      if (b.setback && v < b.top + 0.055 && Math.abs(u - mid) > bw * b.setback * 0.5) continue;

      const fx = (u - b.u0) / bw;
      const fy = v - b.top;
      const lit = phase < 0.5 ? 1 - fx : fx;
      const edge = fx < 0.045 || fx > 0.955 ? 0.14 : 0;
      const roof = fy < 0.008 ? 0.18 : 0;
      const depth = Math.max(0.18, 1 - Math.max(0, v - 0.72) * 1.9);
      const colF =
        fx * (isFront ? Math.max(4, Math.round(bw * 95)) : Math.max(3, Math.round(bw * 70)));
      const rowF = fy / (isFront ? 0.022 : 0.026);
      const ci = Math.floor(colF);
      const ri = Math.floor(rowF);
      const cx = colF - ci;
      const cy = rowF - ri;
      if (fx > 0.09 && fx < 0.91 && fy > 0.015 && cx > 0.2 && cx < 0.8 && cy > 0.24 && cy < 0.74) {
        return windowInk(b, isFront, ci, ri, idx, layer, t, dusk, depth);
      }
      if (b.glass && phase < 0.5) return [Math.min(0.95, (0.34 + 0.22 * lit + roof) * depth), 8];
      const tone = isFront ? 0.26 + 0.18 * lit + edge + roof : 0.17 + 0.12 * lit + roof * 0.7;
      return [Math.min(0.95, tone * depth), 2];
    }
  }
  return null;
}

/** Mascot geometry mirrors the logo's 130×100 viewBox. */
function mascot(
  lx: number,
  ly: number,
  phase: number,
  pose: MascotPose,
  spy: number,
): [number, number] | null {
  if (spy > 0) {
    const b = SPY_BOUNDS;
    if (lx < b.x0 || lx > b.x1 || ly < b.y0 || ly > b.y1) return null;
    const gear = disguise(lx, ly, spy, phase, pose.glint);
    if (gear) return gear;
  }
  if (lx < -4 || lx > 136 || ly < -4 || ly > 106) return null;
  const earDx = lx - 115;
  const earDy = ly - 50;
  if (Math.hypot(earDx, earDy) <= 15.2) {
    return [Math.min(0.99, 0.56 + 0.43 * shellLight(earDx / 15.2, earDy / 15.2, phase)), 8];
  }
  const er = 12.5;
  const ry = er * Math.max(0.2, pose.eye);
  for (const ex0 of [34.5, 73.5]) {
    const ex = (lx - ex0) / er;
    const ey = (ly - (49.5 + (er - ry) * 0.55)) / ry;
    if (ex * ex + ey * ey <= 1) return [0.99, 3];
  }
  const ox = lx - 61.5;
  const oy = ly - 50;
  const outer = sdRoundedBox(ox, oy, 61.5, 50, 37.8);
  const inner = sdRoundedBox(ox, oy, 46.4, 34.8, 22.7);
  const gap = ly > 82 && lx > 42 && lx < 66;
  const shade = shellLight(ox / 62, oy / 50, phase);
  if (outer <= 0 && inner >= 0 && ly >= 47 && lx >= 62 && !gap)
    return [Math.min(0.98, 0.52 + 0.45 * shade), 8];
  const bar = sdRoundedBox(lx - 115.5, ly - 50, 7.5, 50, 7.5);
  if ((outer <= 0 && inner >= 0 && !gap) || bar <= 0) return [shade, 1];
  if (inner < 0) return [phase > 0.5 ? 0.1 : 0.96, 0];
  return null;
}

const smooth = (k: number) => {
  const c = Math.max(0, Math.min(1, k));
  return c * c * (3 - 2 * c);
};

/**
 * Warm glow (0–1) for senja: a band hugging the horizon plus a halo around the low sun.
 * Zero when `s` is 0, so the normal scene is untouched.
 */
export function sunsetGlow(v: number, sd: number, s: number): number {
  if (s <= 0) return 0;
  // The band sits where the sky shows between the tower tops, not at HZ behind them.
  const band = Math.exp(-(((v - 0.41) / 0.16) ** 2));
  const halo = Math.exp(-((Math.max(0, sd - SUN.r) / 0.07) ** 2));
  return s * Math.min(1, 0.9 * band + 0.5 * halo);
}

/** Light (0–1) and ink region (0–11) at normalised (u, v); `spy` (0–1) is the disguise. */
export function field(
  u: number,
  v: number,
  aspect: number,
  t: number,
  phase: number,
  i: number,
  j: number,
  pose: MascotPose,
  spy = 0,
): [number, number] {
  const x = (u - 0.5) * aspect;
  const down = HZ + 0.16;
  // Senja glides the sun down to the skyline and lifts a pale moon, by day and by night.
  const s = smooth(spy);
  const sunX = SUN.x + (SET.x - SUN.x) * s;
  const sunY = UP + (down - UP) * phase + (SET.v - (UP + (down - UP) * phase)) * s;
  const moonY = down - (down - UP) * phase + (UP - (down - (down - UP) * phase)) * s;
  const lx = ((x - (MASCOT.x - 0.5) * aspect) / MASCOT.scale) * 100 + 65;
  const ly = ((v - (MASCOT.y + pose.bob)) / MASCOT.scale) * 100 + 50;

  const body = mascot(lx, ly, phase, pose, spy);
  if (body) return body;

  const ear = Math.hypot(lx - 115, ly - 50);
  if (pose.pulse >= 0 && ear > 16 && ear < 96) {
    const band = Math.abs(ear - (16 + pose.pulse * 76));
    const fade = (1 - pose.pulse) * (1 - band / 4.2);
    if (band < 4.2 && fade > 0.14) return [Math.min(0.95, 0.35 + 0.65 * fade), 8];
  }

  const tower = skyline(u, v, t, phase, spy);
  if (tower) return tower;

  const above = (y: number) => Math.max(0, Math.min(1, (HZ - y) / Math.max(0.05, HZ - UP)));
  let light = 0.08 + 0.36 * Math.min(1, v / (HZ + 0.15)) ** 1.7;
  light += (phase > 0.5 ? 0.22 : 0.16) * Math.exp(-(((v - (HZ - 0.05)) / 0.18) ** 2));
  const sd = Math.hypot(x - (sunX - 0.5) * aspect, v - sunY);
  if (sd < SUN.r && v < HZ + 0.04) return [0.84 + 0.16 * (1 - sd / SUN.r), 6];
  const md = Math.hypot(x - (MOON.x - 0.5) * aspect, v - moonY);
  if (md < MOON.r && v < HZ + 0.04) return [0.8 + 0.2 * (1 - md / MOON.r), 4];
  light += 0.28 * above(sunY) * Math.exp(-((sd - SUN.r) ** 2) / 0.012);
  light += 0.26 * above(moonY) * Math.exp(-((md - MOON.r) ** 2) / 0.01);
  const glow = sunsetGlow(v, sd, s);
  light += (0.35 + 0.2 * phase) * glow;

  if (phase < 0.5 && v > 0.08 && v < 0.38) {
    const d = u + t * 0.004;
    if (Math.sin(d * 13 + v * 4) * Math.cos(d * 7 - v * 9) + 0.4 * Math.sin(d * 23 + v * 11) > 0.85)
      return [0.88, 5];
  } else if (v < HZ * (0.82 - 0.4 * s) && hash(i, j) > 0.991) {
    return [0.58, 5];
  }
  // Two-zone sky: a shifted Bayer cell picks glow over violet, so the zones dither together
  // without lining up with the light dither drawn on top.
  const cut = BAYER[((j + 2) % 4) * 4 + ((i + 1) % 4)] ?? 1;
  return [Math.max(0, Math.min(1, light)), glow > cut ? 11 : 0];
}

const rgb = (hex: string): Rgb => [
  Number.parseInt(hex.slice(1, 3), 16),
  Number.parseInt(hex.slice(3, 5), 16),
  Number.parseInt(hex.slice(5, 7), 16),
];
const mix = (a: Rgb, b: Rgb, k: number): Rgb => [
  Math.round(a[0] + (b[0] - a[0]) * k),
  Math.round(a[1] + (b[1] - a[1]) * k),
  Math.round(a[2] + (b[2] - a[2]) * k),
];

/**
 * Region colours and the base colour for a day/night phase (0 day … 1 night) and an
 * incognito mood (0 normal … 1 dusky). The base never moves, so the band still fades into
 * the page and text contrast holds.
 */
export function sceneInks(phase: number, mood = 0): { inks: Rgb[]; base: Rgb } {
  const base = mix(rgb(BASE.day), rgb(BASE.night), phase);
  const k = DIM.day + (DIM.night - DIM.day) * phase;
  const inks = INKS.day.map((d, r) => {
    const normal = mix(rgb(d), rgb(INKS.night[r] ?? d), phase);
    const dusk = mix(rgb(MOOD.day[r] ?? d), rgb(MOOD.night[r] ?? d), phase);
    return mix(mix(normal, dusk, mood), base, k);
  });
  return { inks, base };
}
