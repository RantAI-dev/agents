// Decodes the canonical draw-list encoding of spec §7.2 (`drawlist.rs`): `MDL`, a u16 version, then
// little-endian fields with every number as IEEE-754 binary64 bits. The fast path replays this tree;
// the decoder never evaluates a scene, so it cannot disagree with the engine about what to draw.

import type { Matrix, Pair } from "./index";

export type Rgba = readonly [r: number, g: number, b: number, a: number];
export type Rect = readonly [left: number, top: number, width: number, height: number];

export type PathCommand =
  | { op: "M"; to: Pair }
  | { op: "L"; to: Pair }
  | { op: "Q"; c: Pair; to: Pair }
  | { op: "C"; c1: Pair; c2: Pair; to: Pair }
  | { op: "Z" };

export interface Stop {
  offset: number;
  color: Rgba;
}

export type Paint =
  | { kind: "color"; color: Rgba }
  | { kind: "linear"; from: Pair; to: Pair; stops: Stop[] }
  /** `center` and `radius` are in box units of `box`, the untransformed layer box. */
  | { kind: "radial"; center: Pair; radius: number; box: Rect; stops: Stop[] };

export interface Shadow {
  color: Rgba;
  offsetX: number;
  offsetY: number;
  blur: number;
}

export interface Mask {
  sourceId: string | null;
  inverted: boolean;
  source: DrawNode;
}

/** What every painted node carries: its world matrix and the effects applied after painting it. */
export interface Common {
  world: Matrix;
  opacity: number;
  blend: string;
  mask: Mask | null;
  shadow: Shadow | null;
  blur: number;
}

export interface Stroke {
  color: Rgba;
  width: number;
  join: string;
  cap: string;
  dash: number[];
  dashOffset: number;
}

export type DrawNode =
  | ({ type: "group"; clip: Rect | null; children: DrawNode[] } & Common)
  | ({ type: "fill"; path: PathCommand[]; paint: Paint } & Common)
  | ({ type: "stroke"; path: PathCommand[]; stroke: Stroke } & Common)
  | ({
      type: "glyphs";
      unitTransforms: Matrix[];
      unitOpacities: number[];
      outlines: { unit: number; path: PathCommand[] }[];
      paint: Paint;
    } & Common)
  | ({ type: "image"; assetId: string; src: Rect; dst: Rect; radius: Rect } & Common)
  | {
      type: "transition";
      kind: string;
      direction: string | null;
      progress: number;
      reveal: Rect | null;
      fadeOpacity: number | null;
      outgoing: DrawList;
      incoming: DrawList;
    };

export interface DrawList {
  rootTransform: Matrix;
  nodes: DrawNode[];
}

export const DRAW_LIST_VERSION = 1;

/** A malformed buffer: never partially drawn. */
export class DrawListError extends Error {
  override name = "DrawListError";
}

class Reader {
  private offset = 0;
  private readonly view: DataView;
  private readonly text = new TextDecoder("utf-8", { fatal: true });
  constructor(private readonly bytes: Uint8Array) {
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }
  private need(n: number) {
    if (this.offset + n > this.bytes.byteLength) throw new DrawListError("truncated draw list");
  }
  done() {
    return this.offset === this.bytes.byteLength;
  }
  u8() {
    this.need(1);
    return this.view.getUint8(this.offset++);
  }
  u16() {
    this.need(2);
    const v = this.view.getUint16(this.offset, true);
    this.offset += 2;
    return v;
  }
  u32() {
    this.need(4);
    const v = this.view.getUint32(this.offset, true);
    this.offset += 4;
    return v;
  }
  f64() {
    this.need(8);
    const v = this.view.getFloat64(this.offset, true);
    this.offset += 8;
    return v;
  }
  flag() {
    const v = this.u8();
    if (v > 1) throw new DrawListError(`bad flag ${v}`);
    return v === 1;
  }
  string() {
    const n = this.u32();
    this.need(n);
    const s = this.text.decode(this.bytes.subarray(this.offset, this.offset + n));
    this.offset += n;
    return s;
  }
  /** A count that cannot claim more items than bytes remain, so a corrupt length fails fast. */
  count(minItemBytes: number) {
    const n = this.u32();
    if (n * minItemBytes > this.bytes.byteLength - this.offset) {
      throw new DrawListError("count exceeds the buffer");
    }
    return n;
  }
  pair(): Pair {
    return [this.f64(), this.f64()];
  }
  rect(): Rect {
    return [this.f64(), this.f64(), this.f64(), this.f64()];
  }
  matrix(): Matrix {
    return [this.f64(), this.f64(), this.f64(), this.f64(), this.f64(), this.f64()];
  }
  rgba(): Rgba {
    return [this.u8(), this.u8(), this.u8(), this.u8()];
  }
}

function path(r: Reader): PathCommand[] {
  const n = r.count(1);
  const out: PathCommand[] = [];
  for (let i = 0; i < n; i++) {
    const op = r.u8();
    if (op === 1) out.push({ op: "M", to: r.pair() });
    else if (op === 2) out.push({ op: "L", to: r.pair() });
    else if (op === 3) out.push({ op: "Q", c: r.pair(), to: r.pair() });
    else if (op === 4) out.push({ op: "C", c1: r.pair(), c2: r.pair(), to: r.pair() });
    else if (op === 5) out.push({ op: "Z" });
    else throw new DrawListError(`bad path command ${op}`);
  }
  return out;
}

function stops(r: Reader): Stop[] {
  const n = r.count(12);
  const out: Stop[] = [];
  for (let i = 0; i < n; i++) out.push({ offset: r.f64(), color: r.rgba() });
  return out;
}

function paint(r: Reader): Paint {
  const kind = r.u8();
  if (kind === 1) return { kind: "color", color: r.rgba() };
  if (kind === 2) return { kind: "linear", from: r.pair(), to: r.pair(), stops: stops(r) };
  if (kind === 3) {
    return { kind: "radial", center: r.pair(), radius: r.f64(), box: r.rect(), stops: stops(r) };
  }
  throw new DrawListError(`bad paint ${kind}`);
}

function common(r: Reader): Common {
  const world = r.matrix();
  const opacity = r.f64();
  const blend = r.string();
  let mask: Mask | null = null;
  if (r.flag()) {
    const sourceId = r.flag() ? r.string() : null;
    const inverted = r.flag();
    mask = { sourceId, inverted, source: node(r) };
  }
  const shadow = r.flag()
    ? { color: r.rgba(), offsetX: r.f64(), offsetY: r.f64(), blur: r.f64() }
    : null;
  return { world, opacity, blend, mask, shadow, blur: r.f64() };
}

function node(r: Reader): DrawNode {
  const tag = r.u8();
  switch (tag) {
    case 1: {
      const c = common(r);
      const clip = r.flag() ? r.rect() : null;
      const n = r.count(1);
      const children: DrawNode[] = [];
      for (let i = 0; i < n; i++) children.push(node(r));
      return { type: "group", ...c, clip, children };
    }
    case 2: {
      const c = common(r);
      return { type: "fill", ...c, path: path(r), paint: paint(r) };
    }
    case 3: {
      const c = common(r);
      const p = path(r);
      const color = r.rgba();
      const width = r.f64();
      const join = r.string();
      const cap = r.string();
      const n = r.count(8);
      const dash: number[] = [];
      for (let i = 0; i < n; i++) dash.push(r.f64());
      const stroke = { color, width, join, cap, dash, dashOffset: r.f64() };
      return { type: "stroke", ...c, path: p, stroke };
    }
    case 4: {
      const c = common(r);
      const unitTransforms: Matrix[] = [];
      for (let i = 0, n = r.count(48); i < n; i++) unitTransforms.push(r.matrix());
      const unitOpacities: number[] = [];
      for (let i = 0, n = r.count(8); i < n; i++) unitOpacities.push(r.f64());
      const outlines: { unit: number; path: PathCommand[] }[] = [];
      for (let i = 0, n = r.count(8); i < n; i++) outlines.push({ unit: r.u32(), path: path(r) });
      return { type: "glyphs", ...c, unitTransforms, unitOpacities, outlines, paint: paint(r) };
    }
    case 5: {
      const c = common(r);
      const assetId = r.string();
      return { type: "image", ...c, assetId, src: r.rect(), dst: r.rect(), radius: r.rect() };
    }
    case 6: {
      const kind = r.string();
      const direction = r.flag() ? r.string() : null;
      const progress = r.f64();
      const reveal = r.flag() ? r.rect() : null;
      const fadeOpacity = r.flag() ? r.f64() : null;
      return {
        type: "transition",
        kind,
        direction,
        progress,
        reveal,
        fadeOpacity,
        outgoing: list(r),
        incoming: list(r),
      };
    }
    default:
      throw new DrawListError(`bad node ${tag}`);
  }
}

function list(r: Reader): DrawList {
  const rootTransform = r.matrix();
  const nodes: DrawNode[] = [];
  for (let i = 0, n = r.count(1); i < n; i++) nodes.push(node(r));
  return { rootTransform, nodes };
}

export function decodeDrawList(bytes: Uint8Array): DrawList {
  const r = new Reader(bytes);
  if (r.u8() !== 0x4d || r.u8() !== 0x44 || r.u8() !== 0x4c) throw new DrawListError("not MDL");
  const version = r.u16();
  if (version !== DRAW_LIST_VERSION) throw new DrawListError(`unknown version ${version}`);
  const out = list(r);
  if (!r.done()) throw new DrawListError("trailing bytes");
  return out;
}
