// The messages between the player and its engine worker (spec §4, Adapter contract). Both sides
// check every message against this schema and drop anything else; the parent also drops any reply
// whose `generation` or `seq` is not current, so a late answer can never move a pin.

export type PaintMode = "exact" | "live";
export type QueryKind = "hitTest" | "bounds" | "project";

export interface FontBytes {
  name: string;
  bytes: Uint8Array;
}

export interface StillBytes {
  assetId: string;
  /** The server's normalized PNG of the asset (§7.5), fetched with the user's session. */
  bytes: Uint8Array;
}

/** Parent → worker. */
export type ToWorker =
  /** Once: the compiled engine, the packaged fonts and, for a player, its transferred canvas. */
  | { type: "init"; module: WebAssembly.Module; fonts: FontBytes[]; canvas: OffscreenCanvas | null }
  | {
      type: "load";
      generation: number;
      sceneJson: string;
      maxSchema: number;
      stills: StillBytes[];
    }
  | { type: "render"; seq: number; frame: number; width: number; height: number; mode: PaintMode }
  /** Drops queued renders for this generation that have not started painting. */
  | { type: "cancel"; generation: number }
  | { type: "query"; id: number; kind: QueryKind; frame: number; args: (string | number)[] }
  /** A poster: renders one frame of a scene to pixels without touching the loaded film. */
  | {
      type: "still";
      id: number;
      sceneJson: string;
      maxSchema: number;
      frame: number;
      width: number;
      height: number;
      stills: StillBytes[];
    };

/** Worker → parent. */
export type FromWorker =
  | { type: "ready"; generation: number; durationFrames: number }
  | {
      type: "staged";
      generation: number;
      seq: number;
      frame: number;
      mode: PaintMode;
      /** False when the canvas fast path drew a live frame instead of the engine. */
      exact: boolean;
      width: number;
      height: number;
      /** When the worker received `render`; the presenter measures through the visible commit. */
      receivedAt: number;
      /** Worker receipt through staging; the parent's visible commit is timed separately. */
      renderMs: number;
      /** Staged RGBA pixels (engine exact frames), or a staged bitmap (fast path). */
      pixels: Uint8ClampedArray | null;
      bitmap: ImageBitmap | null;
    }
  | { type: "result"; id: number; value: unknown }
  | {
      type: "still";
      id: number;
      width: number;
      height: number;
      rgba: Uint8ClampedArray | null;
      code: string | null;
    }
  | { type: "failed"; generation: number; code: string };

export const FAILURE_CODES = [
  "engine_unavailable",
  "font_unavailable",
  "asset_unavailable",
  "paint_failed",
] as const;
export type FailureCode = (typeof FAILURE_CODES)[number];

/** Any engine or scene code as one of the four reasons the player can show (§12). */
export function failureReason(code: string): FailureCode {
  return (FAILURE_CODES as readonly string[]).includes(code)
    ? (code as FailureCode)
    : "paint_failed";
}

type Shape = Record<string, (v: unknown) => boolean>;

const int = (v: unknown) => Number.isSafeInteger(v);
const nat = (v: unknown) => int(v) && (v as number) >= 0;
const str = (v: unknown) => typeof v === "string";
const num = (v: unknown) => typeof v === "number" && Number.isFinite(v);
const bool = (v: unknown) => typeof v === "boolean";
const size = (v: unknown) => int(v) && (v as number) >= 16 && (v as number) <= 3840;
const mode = (v: unknown) => v === "exact" || v === "live";
const bytes = (v: unknown) => v instanceof Uint8Array;
const any = () => true;
const listOf = (shape: Shape) => (v: unknown) => Array.isArray(v) && v.every((x) => fits(x, shape));
const fonts = listOf({ name: str, bytes });
const stills = listOf({ assetId: str, bytes });

/** Exactly these keys, each passing its check: an extra or missing field rejects the message. */
function fits(value: unknown, shape: Shape): boolean {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const keys = Object.keys(value);
  if (keys.length !== Object.keys(shape).length) return false;
  return keys.every(
    (k) =>
      k in shape && (shape[k] as (v: unknown) => boolean)((value as Record<string, unknown>)[k]),
  );
}

const TO_WORKER: Record<ToWorker["type"], Shape> = {
  init: {
    type: str,
    module: (v) => typeof WebAssembly !== "undefined" && v instanceof WebAssembly.Module,
    fonts,
    canvas: (v) =>
      v === null || (typeof OffscreenCanvas !== "undefined" && v instanceof OffscreenCanvas),
  },
  load: {
    type: str,
    generation: nat,
    sceneJson: str,
    maxSchema: (v) => v === 1 || v === 2,
    stills,
  },
  render: { type: str, seq: nat, frame: nat, width: size, height: size, mode },
  cancel: { type: str, generation: nat },
  query: {
    type: str,
    id: nat,
    kind: (v) => v === "hitTest" || v === "bounds" || v === "project",
    frame: nat,
    args: (v) => Array.isArray(v) && v.length <= 3 && v.every((a) => str(a) || num(a)),
  },
  still: {
    type: str,
    id: nat,
    sceneJson: str,
    maxSchema: (v) => v === 1 || v === 2,
    frame: nat,
    width: size,
    height: size,
    stills,
  },
};

const FROM_WORKER: Record<FromWorker["type"], Shape> = {
  ready: { type: str, generation: nat, durationFrames: nat },
  staged: {
    type: str,
    generation: nat,
    seq: nat,
    frame: nat,
    mode,
    exact: bool,
    width: size,
    height: size,
    receivedAt: num,
    renderMs: num,
    pixels: (v) => v === null || v instanceof Uint8ClampedArray,
    bitmap: (v) => v === null || (typeof ImageBitmap !== "undefined" && v instanceof ImageBitmap),
  },
  result: { type: str, id: nat, value: any },
  still: {
    type: str,
    id: nat,
    width: nat,
    height: nat,
    rgba: (v) => v === null || v instanceof Uint8ClampedArray,
    code: (v) => v === null || str(v),
  },
  failed: { type: str, generation: (v) => int(v) && (v as number) >= -1, code: str },
};

function parseWith<T extends { type: string }>(
  table: Record<string, Shape>,
  data: unknown,
): T | null {
  const type = (data as { type?: unknown } | null)?.type;
  if (typeof type !== "string" || !Object.hasOwn(table, type)) return null;
  return fits(data, table[type] as Shape) ? (data as T) : null;
}

export const parseToWorker = (data: unknown) => parseWith<ToWorker>(TO_WORKER, data);
export const parseFromWorker = (data: unknown) => parseWith<FromWorker>(FROM_WORKER, data);
