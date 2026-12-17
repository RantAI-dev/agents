// The parent's side of the engine worker: numbers each load (generation) and paint (seq), checks
// every reply against the protocol, and drops any reply that is not for the current load or a
// pending request. A worker that sends something unexpected cannot move the picture or a pin.

import { EngineError } from "@rantai/motion-engine";
import {
  type FontBytes,
  type FromWorker,
  type PaintMode,
  type QueryKind,
  type StillBytes,
  type ToWorker,
  parseFromWorker,
} from "./workerProtocol";

/** A worker, or anything that talks like one (tests bridge the host in-process). */
export interface WorkerLike {
  postMessage(message: ToWorker, transfer?: Transferable[]): void;
  onmessage: ((e: { data: unknown }) => void) | null;
  terminate(): void;
}

interface Pending<T> {
  resolve: (value: T) => void;
  reject: (error: EngineError) => void;
}

export interface EngineClient {
  init(
    assets: Promise<{ module: WebAssembly.Module; fonts: FontBytes[] }>,
    canvas: OffscreenCanvas | null,
  ): void;
  /** Supersedes any earlier load; resolves when the worker is ready to paint this scene. */
  load(
    sceneJson: string,
    maxSchema: number,
    stills: StillBytes[],
  ): Promise<{ durationFrames: number }>;
  /** Resolves once the frame is committed to the canvas. */
  paint(
    frame: number,
    mode: PaintMode,
    width: number,
    height: number,
  ): Promise<{ exact: boolean; ms: number }>;
  /** Drops queued paints and rejects their promises as superseded; the worker skips them. */
  cancelPaint(): void;
  query(kind: QueryKind, frame: number, args: (string | number)[]): Promise<unknown>;
  still(
    request: Omit<Extract<ToWorker, { type: "still" }>, "type" | "id">,
  ): Promise<{ rgba: Uint8ClampedArray; width: number; height: number }>;
  dispose(): void;
}

export function createEngineClient(worker: WorkerLike): EngineClient {
  let generation = 0;
  let seq = 0;
  let nextId = 0;
  let broken: EngineError | null = null;
  // Requests made while the engine assets are still downloading wait for `init` to go first.
  let initialized = false;
  const outbox: ToWorker[] = [];
  const post = (message: ToWorker) => {
    if (initialized) worker.postMessage(message);
    else outbox.push(message);
  };
  let loading: (Pending<{ durationFrames: number }> & { generation: number }) | null = null;
  const paints = new Map<number, Pending<{ exact: boolean; ms: number }>>();
  const queries = new Map<number, Pending<unknown>>();
  const stills = new Map<
    number,
    Pending<{ rgba: Uint8ClampedArray; width: number; height: number }>
  >();

  const failAll = (error: EngineError) => {
    loading?.reject(error);
    loading = null;
    for (const p of paints.values()) p.reject(error);
    paints.clear();
    for (const p of queries.values()) p.resolve(null);
    queries.clear();
    for (const p of stills.values()) p.reject(error);
    stills.clear();
  };

  const receive = (m: FromWorker) => {
    switch (m.type) {
      case "ready":
        if (loading && m.generation === loading.generation) {
          loading.resolve({ durationFrames: m.durationFrames });
          loading = null;
        }
        return;
      case "painted": {
        if (m.generation !== generation) return;
        const pending = paints.get(m.seq);
        if (!pending) return;
        // The worker paints in order; an older paint that is still waiting was superseded.
        for (const s of [...paints.keys()])
          if (s < m.seq) {
            paints.get(s)?.reject(new EngineError("superseded"));
            paints.delete(s);
          }
        paints.delete(m.seq);
        pending.resolve({ exact: m.exact, ms: m.ms });
        return;
      }
      case "result":
        queries.get(m.id)?.resolve(m.value);
        queries.delete(m.id);
        return;
      case "still": {
        const pending = stills.get(m.id);
        stills.delete(m.id);
        if (!pending) return;
        if (m.rgba) pending.resolve({ rgba: m.rgba, width: m.width, height: m.height });
        else pending.reject(new EngineError(m.code ?? "paint_failed"));
        return;
      }
      case "failed":
        if (m.generation === -1) {
          broken = new EngineError(m.code);
          failAll(broken);
        } else if (m.generation === generation) {
          const error = new EngineError(m.code);
          loading?.reject(error);
          loading = null;
          for (const p of paints.values()) p.reject(error);
          paints.clear();
        }
        return;
    }
  };

  worker.onmessage = (e) => {
    const m = parseFromWorker(e.data);
    if (m) receive(m);
  };

  const refuse = <T>() => Promise.reject<T>(broken ?? new EngineError("engine_unavailable"));

  return {
    init(assets, canvas) {
      assets.then(
        ({ module, fonts }) => {
          if (broken) return;
          // Fonts are copied, not moved: the page engine keeps its own.
          worker.postMessage({ type: "init", module, fonts, canvas }, canvas ? [canvas] : []);
          initialized = true;
          for (const message of outbox.splice(0)) worker.postMessage(message);
        },
        (error: unknown) => {
          broken = error instanceof EngineError ? error : new EngineError("engine_unavailable");
          failAll(broken);
        },
      );
    },
    load(sceneJson, maxSchema, stillBytes) {
      if (broken) return refuse();
      generation += 1;
      loading?.reject(new EngineError("superseded"));
      for (const p of paints.values()) p.reject(new EngineError("superseded"));
      paints.clear();
      const mine = generation;
      return new Promise((resolve, reject) => {
        loading = { resolve, reject, generation: mine };
        post({ type: "load", generation: mine, sceneJson, maxSchema, stills: stillBytes });
      });
    },
    paint(frame, mode, width, height) {
      if (broken) return refuse();
      // Only one paint is current: any still pending is replaced before it reaches the canvas.
      for (const p of paints.values()) p.reject(new EngineError("superseded"));
      paints.clear();
      seq += 1;
      const mine = seq;
      return new Promise((resolve, reject) => {
        paints.set(mine, { resolve, reject });
        post({ type: "render", seq: mine, frame, width, height, mode });
      });
    },
    cancelPaint() {
      if (broken) return;
      for (const p of paints.values()) p.reject(new EngineError("superseded"));
      paints.clear();
      post({ type: "cancel", generation });
    },
    query(kind, frame, args) {
      if (broken) return Promise.resolve(null);
      const id = nextId++;
      return new Promise((resolve, reject) => {
        queries.set(id, { resolve, reject });
        post({ type: "query", id, kind, frame, args });
      });
    },
    still(request) {
      if (broken) return refuse();
      const id = nextId++;
      return new Promise((resolve, reject) => {
        stills.set(id, { resolve, reject });
        post({ type: "still", id, ...request });
      });
    },
    dispose() {
      broken = new EngineError("engine_unavailable");
      failAll(broken);
      worker.onmessage = null;
      worker.terminate();
    },
  };
}
