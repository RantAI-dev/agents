// The engine worker's logic, apart from `self` so tests can drive it: it owns the one engine instance
// for a player, paints into the transferred canvas, answers geometry for the frame it painted, and
// renders posters. Everything that arrives is checked against the protocol first (spec §4).

import { EngineError, MotionFilm, MotionFonts, toEngineError } from "@rantai/motion-engine";
import { decodeDrawList } from "@rantai/motion-engine/drawlist";
import { type Context2D, replayFrame, surfacePool } from "./fastPath";
import {
  type FromWorker,
  type PaintMode,
  type StillBytes,
  type ToWorker,
  parseToWorker,
} from "./workerProtocol";

/** What the host needs from its realm; the worker wires these to `self` and `OffscreenCanvas`. */
export interface HostDeps {
  post: (message: FromWorker, transfer?: Transferable[]) => void;
  initEngine: (module: WebAssembly.Module) => Promise<void>;
  now: () => number;
  /** Decodes a PNG for the fast path; absent where there is no canvas. */
  decodeImage?: (png: Uint8Array) => Promise<CanvasImageSource>;
  /** Whether the canvas can replay draw lists within T3; without it live frames stay exact. */
  fastPathSupported?: () => boolean;
}

/** The live engine frames the fast-path decision looks at (spec §4: the last 30). */
const WINDOW = 30;
const BUDGET_MS = 25;
/** Judge after a few frames: at ~400 ms a frame, waiting for 30 would stall the first play for 12 s. */
const MIN_SAMPLES = 3;

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const isPng = (b: Uint8Array) => PNG_MAGIC.every((v, i) => b[i] === v);

export function p95(samples: readonly number[]): number {
  if (samples.length === 0) return 0;
  const sorted = [...samples].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)] as number;
}

/** Whether live engine frames miss the budget, so live playback switches to the fast path. */
export const overBudget = (samples: readonly number[]): boolean =>
  samples.length >= MIN_SAMPLES && p95(samples.slice(-WINDOW)) > BUDGET_MS;

interface Loaded {
  generation: number;
  film: MotionFilm;
  width: number;
  height: number;
  images: Map<string, CanvasImageSource>;
  liveSamples: number[];
  fastPath: boolean;
}

export function createEngineHost(deps: HostDeps) {
  let fonts: MotionFonts | null = null;
  let stageCanvas: OffscreenCanvas | null = null;
  let stageCtx: Context2D | null = null;
  let fastPathSupported = false;
  let starting: Promise<void> | null = null;
  let failedInit: string | null = null;
  let current: Loaded | null = null;
  let latestGeneration = -1;
  // Only the newest render waits; an older one that has not started is superseded (spec §4).
  let pendingRender: {
    m: Extract<ToWorker, { type: "render" }>;
    at: number;
    generation: number;
  } | null = null;
  let draining = false;
  // Scratch surfaces for fast-path groups and masks, kept while the live size stays the same.
  let pool: ({ width: number; height: number } & ReturnType<typeof surfacePool>) | null = null;

  // The engine's own code travels as the diagnostic; the player maps it to what it shows.
  const fail = (generation: number, error: unknown) =>
    deps.post({ type: "failed", generation, code: toEngineError(error).code });

  async function stillsFor(film: MotionFilm, list: StillBytes[]) {
    const images = new Map<string, CanvasImageSource>();
    for (const still of list) {
      const png = still.bytes;
      // Only the server normalizes images (§7.5); anything else is refused, never decoded here.
      if (!isPng(png)) throw new EngineError("asset_unavailable");
      film.addStillPng(still.assetId, png);
      if (deps.decodeImage) images.set(still.assetId, await deps.decodeImage(png));
    }
    return images;
  }

  async function init(m: Extract<ToWorker, { type: "init" }>) {
    try {
      await deps.initEngine(m.module).catch(() => {
        throw new EngineError("engine_unavailable");
      });
      fonts = MotionFonts.fromFiles(m.fonts);
      fastPathSupported =
        typeof OffscreenCanvas !== "undefined" && (deps.fastPathSupported?.() ?? false);
    } catch (error) {
      failedInit = toEngineError(error).code;
      throw error;
    }
  }

  async function load(m: Extract<ToWorker, { type: "load" }>) {
    if (m.generation <= latestGeneration) return;
    latestGeneration = m.generation;
    try {
      await starting;
      if (!fonts) throw new EngineError(failedInit ?? "engine_unavailable");
      const film = MotionFilm.load(m.sceneJson, m.maxSchema, fonts);
      const scene = JSON.parse(m.sceneJson) as { width: number; height: number };
      const images = await stillsFor(film, m.stills);
      if (m.generation !== latestGeneration) {
        film.free();
        return;
      }
      current?.film.free();
      current = {
        generation: m.generation,
        film,
        width: scene.width,
        height: scene.height,
        images,
        liveSamples: [],
        fastPath: false,
      };
      deps.post({ type: "ready", generation: m.generation, durationFrames: film.durationFrames });
    } catch (error) {
      if (m.generation === latestGeneration) fail(m.generation, error);
    }
  }

  /** Whether this live frame goes through the fast path: on once the engine's p95 is over budget. */
  function useFastPath(film: Loaded, mode: PaintMode): boolean {
    if (mode !== "live" || !fastPathSupported || typeof OffscreenCanvas === "undefined")
      return false;
    if (!film.fastPath && overBudget(film.liveSamples)) film.fastPath = true;
    return film.fastPath;
  }

  function paint(m: Extract<ToWorker, { type: "render" }>, started: number) {
    const film = current;
    if (!film) return;
    const fast = useFastPath(film, m.mode);
    let pixels: Uint8ClampedArray | null = null;
    let bitmap: ImageBitmap | null = null;
    try {
      // Staging never touches a visible surface: the presenter commits only the current token.
      if (fast && typeof OffscreenCanvas !== "undefined") {
        if (!stageCanvas || stageCanvas.width !== m.width || stageCanvas.height !== m.height) {
          stageCanvas = new OffscreenCanvas(m.width, m.height);
          stageCtx = stageCanvas.getContext("2d") as Context2D | null;
          if (!stageCtx) throw new EngineError("engine_unavailable");
        }
        if (!stageCtx) throw new EngineError("engine_unavailable");
        if (pool?.width !== m.width || pool.height !== m.height) {
          pool = { width: m.width, height: m.height, ...surfacePool(m.width, m.height) };
        }
        const list = decodeDrawList(film.film.drawList(m.frame));
        replayFrame({ ctx: stageCtx, k: m.width / film.width, images: film.images, ...pool }, list);
        bitmap = stageCanvas.transferToImageBitmap();
      } else {
        const rgba = film.film.render(m.frame, m.width, m.height);
        pixels = rgba.byteLength === rgba.buffer.byteLength ? rgba : new Uint8ClampedArray(rgba);
      }
    } catch (error) {
      fail(film.generation, error);
      return;
    }
    const ms = deps.now() - started;
    if (m.mode === "live" && !fast) {
      film.liveSamples.push(ms);
      if (film.liveSamples.length > WINDOW) film.liveSamples.shift();
    }
    const transfer: Transferable[] = [];
    if (bitmap) transfer.push(bitmap);
    else if (pixels) transfer.push(pixels.buffer as ArrayBuffer);
    deps.post(
      {
        type: "staged",
        generation: film.generation,
        seq: m.seq,
        frame: m.frame,
        mode: m.mode,
        exact: !fast,
        width: m.width,
        height: m.height,
        receivedAt: started,
        renderMs: ms,
        pixels,
        bitmap,
      },
      transfer,
    );
  }

  /** Paints the newest waiting render; renders that arrived while one was painting collapse into it. */
  async function drain() {
    if (draining) return;
    draining = true;
    try {
      while (true) {
        // Let messages queued in this turn land first: a superseded seek never reaches the canvas.
        await new Promise((r) => setTimeout(r, 0));
        const next = pendingRender;
        if (!next) break;
        pendingRender = null;
        await starting?.catch(() => undefined);
        // A newer render or load arrived while waiting: skip this one without drawing.
        if (
          pendingRender ||
          next.generation !== latestGeneration ||
          !current ||
          current.generation !== next.generation
        ) {
          continue;
        }
        paint(next.m, next.at);
      }
    } finally {
      draining = false;
    }
  }

  function query(m: Extract<ToWorker, { type: "query" }>): unknown {
    const film = current?.film;
    if (!film) return null;
    const [a, b, c] = m.args;
    if (m.kind === "hitTest" && typeof a === "number" && typeof b === "number")
      return film.hitTest(m.frame, a, b);
    if (m.kind === "bounds" && typeof a === "string") return film.bounds(m.frame, a);
    if (
      m.kind === "project" &&
      typeof a === "string" &&
      typeof b === "number" &&
      typeof c === "number"
    ) {
      return film.project(m.frame, a, b, c);
    }
    return null;
  }

  async function still(m: Extract<ToWorker, { type: "still" }>) {
    let film: MotionFilm | null = null;
    try {
      await starting;
      if (!fonts) throw new EngineError(failedInit ?? "engine_unavailable");
      film = MotionFilm.load(m.sceneJson, m.maxSchema, fonts);
      await stillsFor(film, m.stills);
      const rgba = film.render(m.frame, m.width, m.height);
      // The bindings already copied the pixels out of WebAssembly memory, so the buffer can move.
      const own = rgba.byteLength === rgba.buffer.byteLength ? rgba : new Uint8ClampedArray(rgba);
      deps.post(
        { type: "still", id: m.id, width: m.width, height: m.height, rgba: own, code: null },
        [own.buffer],
      );
    } catch (error) {
      deps.post({
        type: "still",
        id: m.id,
        width: 0,
        height: 0,
        rgba: null,
        code: toEngineError(error).code,
      });
    } finally {
      film?.free();
    }
  }

  return {
    /** One message from the parent; anything outside the protocol is dropped unanswered. */
    handle(data: unknown): Promise<void> {
      const m = parseToWorker(data);
      if (!m) return Promise.resolve();
      switch (m.type) {
        case "init":
          if (starting) return Promise.resolve();
          starting = init(m);
          return starting.catch((error) => fail(-1, error));
        case "load":
          return load(m);
        case "render":
          pendingRender = { m, at: deps.now(), generation: latestGeneration };
          return drain();
        case "cancel":
          if (m.generation === latestGeneration) pendingRender = null;
          return Promise.resolve();
        case "query":
          deps.post({ type: "result", id: m.id, value: query(m) });
          return Promise.resolve();
        case "still":
          return still(m);
      }
    },
  };
}
