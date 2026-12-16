// The `agents-motion` WebAssembly build (spec §7.2) with typed values. The bindings pass structured
// values as JSON strings and throw `JsError`s whose message is `{"code","path"}`; this module parses
// both, so callers see typed results and an `EngineError` with a code from §12.

import init, {
  MotionFilm as RawFilm,
  MotionFonts as RawFonts,
  detmath as rawDetmath,
  engineFingerprint as rawEngineFingerprint,
  evalEase as rawEvalEase,
  fontManifestHash as rawFontManifestHash,
  initSync,
} from "../dist/motion_engine.js";

export { PACKAGED_FONTS, type PackagedFont, fontAssetPath } from "./fonts";

/** The committed WebAssembly binary, resolved by the bundler (or the file system in tests). */
export const WASM_URL = new URL("../dist/motion_engine_bg.wasm", import.meta.url);

/** A scene code (validation) or engine code (§12), with the JSON Pointer when the scene is at fault. */
export class EngineError extends Error {
  readonly code: string;
  readonly path: string;
  constructor(code: string, path = "") {
    super(path ? `${code} at ${path}` : code);
    this.name = "EngineError";
    this.code = code;
    this.path = path;
  }
}

/** Anything thrown across the boundary as an `EngineError`; a trap or an unknown throw is a paint failure. */
export function toEngineError(error: unknown): EngineError {
  if (error instanceof EngineError) return error;
  const message = error instanceof Error ? error.message : String(error);
  try {
    const parsed: unknown = JSON.parse(message);
    if (parsed && typeof parsed === "object" && "code" in parsed) {
      const { code, path } = parsed as { code: unknown; path?: unknown };
      if (typeof code === "string")
        return new EngineError(code, typeof path === "string" ? path : "");
    }
  } catch {
    // Not one of ours: a WebAssembly trap such as running out of memory.
  }
  return new EngineError(error instanceof RangeError ? "engine_unavailable" : "paint_failed");
}

function call<T>(run: () => T): T {
  try {
    return run();
  } catch (error) {
    throw toEngineError(error);
  }
}

let started: Promise<void> | null = null;

/**
 * Instantiates the engine once per realm. Pass a compiled module to share one compilation between
 * the page and its worker; with nothing, the committed binary is fetched from `WASM_URL`.
 */
export function initEngine(
  source?: WebAssembly.Module | URL | ArrayBuffer | ArrayBufferView,
): Promise<void> {
  started ??= init({ module_or_path: source ?? WASM_URL }).then(
    () => undefined,
    () => {
      started = null;
      // No WebAssembly, a blocked fetch or too little memory: the player falls back (spec §4).
      throw new EngineError("engine_unavailable");
    },
  );
  return started;
}

/** Synchronous instantiation for tests and tools that already hold the bytes. */
export function initEngineSync(source: WebAssembly.Module | ArrayBuffer | ArrayBufferView): void {
  call(() => initSync({ module: source }));
  started = Promise.resolve();
}

export const engineFingerprint = (): string => rawEngineFingerprint();
export const fontManifestHash = (): string => rawFontManifestHash();

/** The five deterministic functions of D3 by table name: sin, cos, exp, sin_deg, cos_deg. */
export const detmath = (kind: string, x: number): number => call(() => rawDetmath(kind, x));

/** One easing segment of `segmentFrames` frames at normalized time `t` (§11.10). */
export const evalEase = (ease: unknown, t: number, segmentFrames: number): number =>
  call(() => rawEvalEase(JSON.stringify(ease), t, segmentFrames));

export type Matrix = readonly [a: number, b: number, c: number, d: number, e: number, f: number];
export type Pair = readonly [number, number];

/** A selectable layer under a stage point; `local` is normalized to its untransformed box. */
export interface Hit {
  layerId: string;
  local: Pair;
}

/** Composition pixels; corners run clockwise from the box's own top left. */
export interface Bounds {
  left: number;
  top: number;
  width: number;
  height: number;
  corners: readonly [Pair, Pair, Pair, Pair];
}

export interface UnitPose {
  unit: number;
  delay: number;
  translateX: number;
  translateY: number;
  scale: number;
  rotation: number;
  opacity: number;
}

export interface Pose {
  translateX: number;
  translateY: number;
  scaleX: number;
  scaleY: number;
  rotation: number;
  opacity: number;
  blur: number;
  visible: boolean;
  effectiveOpacity: number;
  world: Matrix;
  units?: UnitPose[];
  unitCount?: number;
}

export interface TransitionInfo {
  type: string;
  progress: number;
  incoming: string;
  outgoing: string;
  outgoingFrame: number;
  direction?: string;
  incomingOpacity?: number;
  incomingOffset?: Pair;
  outgoingOffset?: Pair;
  reveal?: readonly [number, number, number, number];
}

export interface FontFile {
  /** The packaged file name, such as `Geist.ttf`; its SHA-256 must match `fonts.json`. */
  name: string;
  bytes: Uint8Array;
}

/** The packaged faces, verified against `fonts.json`: a changed byte is `font_unavailable`. */
export class MotionFonts {
  /** @internal */
  readonly raw: RawFonts;
  private constructor(raw: RawFonts) {
    this.raw = raw;
  }
  static fromFiles(files: readonly FontFile[]): MotionFonts {
    const raw = call(() =>
      RawFonts.fromFiles(
        files.map((f) => f.name),
        files.map((f) => f.bytes),
      ),
    );
    return new MotionFonts(raw);
  }
  free(): void {
    this.raw.free();
  }
}

const parse = <T>(json: string | undefined): T | null =>
  json === undefined ? null : (JSON.parse(json) as T);

/** A validated scene with its text laid out, ready to evaluate, paint and answer geometry. */
export class MotionFilm {
  private readonly raw: RawFilm;
  readonly durationFrames: number;
  private constructor(raw: RawFilm) {
    this.raw = raw;
    this.durationFrames = raw.durationFrames;
  }

  /** Throws the validator's code and path for a bad scene, or `font_unavailable`. */
  static load(sceneJson: string, maxSchema: number, fonts: MotionFonts): MotionFilm {
    return new MotionFilm(call(() => RawFilm.load(sceneJson, maxSchema, fonts.raw)));
  }

  /** A normalized PNG whose decoded size must equal the asset's declared size. */
  addStillPng(assetId: string, png: Uint8Array): void {
    call(() => this.raw.addStillPng(assetId, png));
  }

  /** RGBA8 with opaque alpha, `width × height × 4` bytes. */
  render(frame: number, width: number, height: number): Uint8ClampedArray {
    const bytes = call(() => this.raw.render(frame, width, height));
    return new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }

  /** The canonical `MDL` encoding; decode it with `@rantai/motion-engine/drawlist`. */
  drawList(frame: number): Uint8Array {
    return call(() => this.raw.drawList(frame));
  }

  drawListHash(frame: number): string {
    return call(() => this.raw.drawListHash(frame));
  }

  /** Topmost first, for a normalized stage point; empty in the letterbox or a transition. */
  hitTest(frame: number, x: number, y: number): Hit[] {
    return JSON.parse(call(() => this.raw.hitTest(frame, x, y))) as Hit[];
  }

  bounds(frame: number, layerId: string): Bounds | null {
    return parse<Bounds>(call(() => this.raw.bounds(frame, layerId)));
  }

  /** A box-local point as a normalized stage point under the layer's world matrix at `frame`. */
  project(frame: number, layerId: string, u: number, v: number): Pair | null {
    return parse<Pair>(call(() => this.raw.project(frame, layerId, u, v)));
  }

  pose(frame: number, layerId: string): Pose | null {
    return parse<Pose>(call(() => this.raw.pose(frame, layerId)));
  }

  transitionAt(frame: number): TransitionInfo | null {
    return parse<TransitionInfo>(call(() => this.raw.transitionAt(frame)));
  }

  shotAt(frame: number): string | null {
    return call(() => this.raw.shotAt(frame)) ?? null;
  }

  free(): void {
    this.raw.free();
  }
}
