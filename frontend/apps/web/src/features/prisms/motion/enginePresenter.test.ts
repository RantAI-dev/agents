import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { EngineError } from "@rantai/motion-engine";
import { type FrameSurface, type WorkerLike, createEngineClient } from "./engineClient";
import type { ToWorker } from "./workerProtocol";

const MODULE = {} as WebAssembly.Module;

class FakeWorker implements WorkerLike {
  onmessage: ((e: { data: unknown }) => void) | null = null;
  sent: ToWorker[] = [];
  postMessage(message: ToWorker) {
    this.sent.push(message);
  }
  terminate() {
    return undefined;
  }
  send(data: unknown) {
    this.onmessage?.({ data });
  }
}

function fakeSurface() {
  const draws: { pixels?: number[]; bitmap?: unknown }[] = [];
  let onCommit: (() => void) | undefined;
  const ctx = {
    putImageData: (image: ImageData) => {
      draws.push({ pixels: [...image.data] });
      onCommit?.();
    },
    drawImage: (image: CanvasImageSource) => {
      draws.push({ bitmap: image });
      onCommit?.();
    },
  };
  const surface: FrameSurface = {
    width: 0,
    height: 0,
    getContext: () => ctx,
  };
  return {
    surface,
    draws,
    commitHook: (fn: (() => void) | undefined) => {
      onCommit = fn;
    },
  };
}

const rgba = (r: number, g: number, b: number) => new Uint8ClampedArray([r, g, b, 255]);

function staged(
  seq: number,
  patch: Partial<Extract<import("./workerProtocol").FromWorker, { type: "staged" }>> = {},
) {
  return {
    type: "staged",
    generation: 1,
    seq,
    frame: 10,
    mode: "exact",
    exact: true,
    width: 320,
    height: 180,
    receivedAt: 100,
    renderMs: 2,
    pixels: rgba(255, 0, 0),
    bitmap: null,
    ...patch,
  };
}

let priorImageData: unknown;
let priorImageBitmap: unknown;

class FakeImageBitmap {
  closed = 0;
  close() {
    this.closed += 1;
  }
}

beforeEach(() => {
  const globals = globalThis as unknown as { ImageData?: unknown; ImageBitmap?: unknown };
  priorImageData = globals.ImageData;
  priorImageBitmap = globals.ImageBitmap;
  globals.ImageData = class {
    constructor(
      readonly data: Uint8ClampedArray,
      readonly width: number,
      readonly height: number,
    ) {}
  };
  globals.ImageBitmap = FakeImageBitmap;
});

afterEach(() => {
  const globals = globalThis as unknown as { ImageData?: unknown; ImageBitmap?: unknown };
  globals.ImageData = priorImageData;
  globals.ImageBitmap = priorImageBitmap;
});

async function ready(
  client: ReturnType<typeof createEngineClient>,
  worker: FakeWorker,
  surface: FrameSurface = fakeSurface().surface,
) {
  client.init(Promise.resolve({ module: MODULE, fonts: [] }), surface);
  await Promise.resolve();
  const load = client.load("{}", 2, []);
  const sent = worker.sent.find((m) => m.type === "load") as { generation: number };
  worker.send({ type: "ready", generation: sent.generation, durationFrames: 360 });
  await load;
  return sent.generation;
}

describe("N04 presenter commits only the current staged token", () => {
  test("stale pixels and an in-progress superseded seek never touch the visible surface", async () => {
    const worker = new FakeWorker();
    const s = fakeSurface();
    let clock = 0;
    const client = createEngineClient(worker, { now: () => clock });
    client.init(Promise.resolve({ module: MODULE, fonts: [] }), s.surface);
    await Promise.resolve();
    const initMsg = worker.sent[0];
    expect(initMsg).toMatchObject({ type: "init", canvas: null });
    const load = client.load("{}", 2, []);
    const loadMsg = worker.sent.at(-1) as { type: "load"; generation: number };
    worker.send({ type: "ready", generation: loadMsg.generation, durationFrames: 360 });
    await load;

    const first = client.paint(10, "exact", 320, 180);
    const r1 = worker.sent.at(-1) as { type: "render"; seq: number };
    clock = 110;
    worker.send(staged(r1.seq, { frame: 10, pixels: rgba(255, 0, 0), receivedAt: 100 }));
    expect(await first).toEqual({ exact: true, ms: 10 });
    expect(s.draws).toEqual([{ pixels: [255, 0, 0, 255] }]);

    // A newer request starts while the old render is still in flight on the worker.
    const second = client.paint(20, "exact", 320, 180);
    const r2 = worker.sent.at(-1) as { type: "render"; seq: number };
    // The superseded render finishes late: its staged pixels must never be committed.
    worker.send(staged(r1.seq, { frame: 10, pixels: rgba(0, 0, 255) }));
    expect(s.draws).toEqual([{ pixels: [255, 0, 0, 255] }]);
    worker.send(staged(r2.seq, { frame: 20, pixels: rgba(0, 255, 0) }));
    expect(await second).toEqual({ exact: true, ms: 10 });
    expect(s.draws).toEqual([{ pixels: [255, 0, 0, 255] }, { pixels: [0, 255, 0, 255] }]);

    // Cancel drops the current staged frame as well; a later request still commits.
    const cancelled = client.paint(30, "exact", 320, 180);
    const r3 = worker.sent.at(-1) as { type: "render"; seq: number };
    client.cancelPaint();
    const error = await cancelled.catch((e: unknown) => e);
    expect(error).toBeInstanceOf(EngineError);
    expect((error as EngineError).code).toBe("superseded");
    worker.send(staged(r3.seq, { frame: 30, pixels: rgba(255, 255, 0) }));
    expect(s.draws).toHaveLength(2);
    const afterCancel = client.paint(31, "exact", 320, 180);
    const r4 = worker.sent.at(-1) as { type: "render"; seq: number };
    worker.send(staged(r4.seq, { frame: 31, pixels: rgba(10, 20, 30) }));
    expect((await afterCancel).exact).toBe(true);
    expect(s.draws.at(-1)).toEqual({ pixels: [10, 20, 30, 255] });
  });

  test("an old build's staged frame never displays after a new load starts", async () => {
    const worker = new FakeWorker();
    const s = fakeSurface();
    let clock = 0;
    const client = createEngineClient(worker, { now: () => clock });
    const gen1 = await ready(client, worker, s.surface);
    const old = client.paint(10, "exact", 320, 180);
    const oldRender = worker.sent.at(-1) as { type: "render"; seq: number };
    const nextLoad = client.load("{}", 2, []);
    const rejected = await old.catch((e: unknown) => e);
    expect((rejected as EngineError).code).toBe("superseded");
    const load2 = worker.sent.at(-1) as { type: "load"; generation: number };
    expect(load2.generation).toBe(gen1 + 1);
    worker.send({ type: "ready", generation: load2.generation, durationFrames: 360 });
    await nextLoad;
    // The old build's finished frame arrives after the new load.
    worker.send(staged(oldRender.seq, { generation: gen1, pixels: rgba(0, 0, 255) }));
    clock = 150;
    worker.send(staged(oldRender.seq, { generation: load2.generation, pixels: rgba(0, 0, 255) }));
    expect(s.draws).toHaveLength(0);
    const fresh = client.paint(12, "exact", 320, 180);
    const freshRender = worker.sent.at(-1) as { type: "render"; seq: number };
    worker.send(staged(freshRender.seq, { generation: gen1, frame: 12, pixels: rgba(255, 0, 0) }));
    expect(s.draws).toHaveLength(0);
    worker.send(
      staged(freshRender.seq, {
        generation: load2.generation,
        frame: 12,
        pixels: rgba(0, 255, 0),
      }),
    );
    expect((await fresh).exact).toBe(true);
    expect(s.draws).toEqual([{ pixels: [0, 255, 0, 255] }]);
  });

  test("stale bitmaps are closed without drawing; the current bitmap commits and closes", async () => {
    const worker = new FakeWorker();
    const s = fakeSurface();
    const clock = 0;
    const client = createEngineClient(worker, { now: () => clock });
    await ready(client, worker, s.surface);
    const first = client.paint(10, "live", 320, 180);
    const r1 = worker.sent.at(-1) as { type: "render"; seq: number };
    const second = client.paint(11, "live", 320, 180);
    const r2 = worker.sent.at(-1) as { type: "render"; seq: number };
    const staleBitmap = new FakeImageBitmap();
    const currentBitmap = new FakeImageBitmap();
    worker.send(
      staged(r1.seq, {
        frame: 10,
        mode: "live",
        pixels: null,
        bitmap: staleBitmap as unknown as ImageBitmap,
      }),
    );
    expect((await first.catch((e: unknown) => e)) as EngineError).toMatchObject({
      code: "superseded",
    });
    expect(s.draws).toEqual([]);
    expect(staleBitmap.closed).toBe(1);

    worker.send(
      staged(r2.seq, {
        frame: 11,
        mode: "live",
        pixels: null,
        bitmap: currentBitmap as unknown as ImageBitmap,
      }),
    );
    expect((await second).exact).toBe(true);
    expect(s.draws).toEqual([{ bitmap: currentBitmap }]);
    expect(currentBitmap.closed).toBe(1);
    // A stale bitmap that arrives after a newer paint cannot draw either.
    const third = client.paint(12, "live", 320, 180);
    const r3 = worker.sent.at(-1) as { type: "render"; seq: number };
    const late = new FakeImageBitmap();
    worker.send(
      staged(r3.seq + 1, {
        frame: 12,
        mode: "live",
        pixels: null,
        bitmap: late as unknown as ImageBitmap,
      }),
    );
    expect(s.draws).toHaveLength(1);
    expect(late.closed).toBe(1);
    expect(worker.sent.at(-1)).toMatchObject({ type: "render", seq: r3.seq });
    client.cancelPaint();
    await third.catch(() => undefined);
  });

  test("the visible commit happens before resolution and includes transport and commit time", async () => {
    const worker = new FakeWorker();
    const s = fakeSurface();
    let clock = 100;
    const order: string[] = [];
    s.commitHook(() => {
      order.push("commit");
      clock = 133.31;
    });
    const client = createEngineClient(worker, { now: () => clock });
    await ready(client, worker, s.surface);
    const paint = client.paint(72, "live", 320, 180);
    const render = worker.sent.at(-1) as { type: "render"; seq: number };
    worker.send(staged(render.seq, { frame: 72, mode: "live", receivedAt: 100, renderMs: 20 }));
    const result = await paint.then((r) => {
      order.push("resolved");
      return r;
    });
    expect(order).toEqual(["commit", "resolved"]);
    expect(result).toEqual({ exact: true, ms: 33.31 });
  });
});
