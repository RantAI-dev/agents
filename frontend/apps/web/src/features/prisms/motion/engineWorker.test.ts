// M11 (web part): the engine worker fails closed with a stable code on a mismatched font, a corrupt
// asset, an over-budget scene, a broken engine and messages that are not its own, and a valid film
// works offline. The worker logic runs in-process, bridged to the real client by microtasks, over
// the committed WebAssembly build.

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { deflateSync } from "node:zlib";
import { EngineError, MotionFilm, initEngineSync } from "@rantai/motion-engine";
import { diskEngine, fixture, packagedFontFiles, wasmBytes } from "@rantai/motion-engine/testing";
import { createMotionAdapter } from "./adapter";
import { type EngineClient, type WorkerLike, createEngineClient } from "./engineClient";
import { type HostDeps, createEngineHost, overBudget, p95 } from "./engineHost";
import type { MotionScene } from "./scene";
import { paintSize, renderSize } from "./useMotionStage";
import { type FontBytes, type FromWorker, failureReason } from "./workerProtocol";

const MODULE = new WebAssembly.Module(wasmBytes() as Uint8Array<ArrayBuffer>);
const sola = fixture<{ scene: MotionScene }>("motion-sola.json").scene;
const SOLA = JSON.stringify(sola);
const v2 = fixture<{ validation: { scene: MotionScene }[] }>("motion-scenes-v2.json");
const withStill = v2.validation[0]?.scene as MotionScene;

interface Bridge {
  client: EngineClient;
  /** Every message the worker sent, in order. */
  sent: FromWorker[];
  /** Delivers a message to the client as if the worker had sent it. */
  forge: (data: unknown) => void;
  host: ReturnType<typeof createEngineHost>;
}

function bridge(
  opts: { fonts?: FontBytes[]; deps?: Partial<HostDeps>; assets?: Promise<never> } = {},
): Bridge {
  const sent: FromWorker[] = [];
  const worker: WorkerLike = {
    onmessage: null,
    postMessage: (message) => queueMicrotask(() => void host.handle(message)),
    terminate: () => undefined,
  };
  const host = createEngineHost({
    post: (message) => {
      sent.push(message);
      queueMicrotask(() => worker.onmessage?.({ data: message }));
    },
    initEngine: async (module) => initEngineSync(module),
    now: () => performance.now(),
    ...opts.deps,
  });
  const client = createEngineClient(worker);
  const fonts = opts.fonts ?? packagedFontFiles();
  client.init(opts.assets ?? Promise.resolve({ module: MODULE, fonts }), null);
  return { client, sent, host, forge: (data) => worker.onmessage?.({ data }) };
}

const codeOf = (promise: Promise<unknown>) =>
  promise.then(
    () => "resolved",
    (error: unknown) => (error instanceof EngineError ? error.code : String(error)),
  );

const settle = () => new Promise((r) => setTimeout(r, 5));

// --- A minimal PNG encoder, so the corrupt-asset case has a valid control beside it. ---
const CRC = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
function crc32(bytes: Uint8Array) {
  let c = 0xffffffff;
  for (const b of bytes) c = (CRC[(c ^ b) & 0xff] as number) ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type: string, data: Uint8Array) {
  const out = new Uint8Array(12 + data.length);
  const view = new DataView(out.buffer);
  view.setUint32(0, data.length);
  out.set(new TextEncoder().encode(type), 4);
  out.set(data, 8);
  view.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)));
  return out;
}
function png(width: number, height: number): Uint8Array {
  const header = new Uint8Array(13);
  const view = new DataView(header.buffer);
  view.setUint32(0, width);
  view.setUint32(4, height);
  header.set([8, 6, 0, 0, 0], 8);
  const raw = new Uint8Array((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++)
      raw.set([x % 256, y % 256, 128, 255], y * (width * 4 + 1) + 1 + x * 4);
  }
  const parts = [
    new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", new Uint8Array(deflateSync(raw))),
    chunk("IEND", new Uint8Array()),
  ];
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

// The worker receives no credentials and needs no network: every fetch fails during these tests.
const realFetch = globalThis.fetch;
beforeEach(() => {
  globalThis.fetch = (() => Promise.reject(new Error("network denied"))) as unknown as typeof fetch;
});
afterEach(() => {
  globalThis.fetch = realFetch;
});

describe("M11 valid offline control", () => {
  test("a film loads, paints exact frames and answers geometry with the network denied", async () => {
    const { client } = bridge();
    expect(await client.load(SOLA, 2, [])).toEqual({ durationFrames: 360 });
    const painted = await client.paint(72, "exact", 320, 180);
    expect(painted.exact).toBe(true);
    const direct = MotionFilm.load(SOLA, 2, diskEngine().fonts);
    expect(await client.query("hitTest", 72, [0.5, 0.5])).toEqual(direct.hitTest(72, 0.5, 0.5));
    const frame = await client.still({
      sceneJson: SOLA,
      maxSchema: 2,
      frame: 72,
      width: 320,
      height: 180,
      stills: [],
    });
    expect(frame.rgba).toEqual(direct.render(72, 320, 180));
    direct.free();
  });

  test("a still is accepted as PNG bytes and the film that needs it renders", async () => {
    const { client } = bridge();
    const stills = [{ assetId: "pack", bytes: png(800, 1200) }];
    await client.load(JSON.stringify(withStill), 2, stills);
    expect((await client.paint(0, "exact", 320, 180)).exact).toBe(true);
  });
});

describe("M11 failures stop safely with a stable code", () => {
  test("a font whose hash does not match fails as font_unavailable", async () => {
    const fonts = packagedFontFiles().map((f, i) => {
      if (i !== 0) return f;
      const bytes = new Uint8Array(f.bytes);
      bytes[0] = (bytes[0] ?? 0) ^ 0xff;
      return { ...f, bytes };
    });
    const { client, sent } = bridge({ fonts });
    expect(await codeOf(client.load(SOLA, 2, []))).toBe("font_unavailable");
    expect(sent.find((m) => m.type === "failed")).toMatchObject({
      generation: -1,
      code: "font_unavailable",
    });
    expect(await codeOf(client.paint(0, "exact", 320, 180))).toBe("font_unavailable");
  });

  test("corrupt, mislabelled and missing stills fail as asset_unavailable", async () => {
    const scene = JSON.stringify(withStill);
    const notPng = [{ assetId: "pack", bytes: new TextEncoder().encode("not a png") }];
    expect(await codeOf(bridge().client.load(scene, 2, notPng))).toBe("asset_unavailable");
    const truncated = [{ assetId: "pack", bytes: png(800, 1200).slice(0, 64) }];
    expect(await codeOf(bridge().client.load(scene, 2, truncated))).toBe("asset_unavailable");
    const wrongSize = [{ assetId: "pack", bytes: png(799, 1200) }];
    expect(await codeOf(bridge().client.load(scene, 2, wrongSize))).toBe("asset_unavailable");
    const missing = bridge().client;
    await missing.load(scene, 2, []);
    expect(await codeOf(missing.paint(0, "exact", 320, 180))).toBe("asset_unavailable");
    // Film pixels come only from the server's normalized PNG (§7.5); a JPEG is never decoded here.
    const jpeg = [{ assetId: "pack", bytes: new Uint8Array([0xff, 0xd8, 0xff]) }];
    expect(await codeOf(bridge().client.load(scene, 2, jpeg))).toBe("asset_unavailable");
  });

  test("an over-budget or unknown-field scene reports its engine code; the player shows paint_failed", async () => {
    const huge = SOLA.padEnd(512 * 1024 + 1, " ");
    const { client } = bridge();
    expect(await codeOf(client.load(huge, 2, []))).toBe("scene_too_large");
    const script = JSON.stringify({ ...sola, script: "alert(1)" });
    expect(await codeOf(client.load(script, 2, []))).toBe("unknown_field");
    expect(failureReason("scene_too_large")).toBe("paint_failed");
    // A schema-2 film on a schema-1 reader is refused, not half-drawn.
    expect(await codeOf(client.load(SOLA, 1, []))).not.toBe("resolved");
  });

  test("an engine that cannot start disables the player with engine_unavailable", async () => {
    const broken = bridge({ deps: { initEngine: () => Promise.reject(new Error("no memory")) } });
    expect(await codeOf(broken.client.load(SOLA, 2, []))).toBe("engine_unavailable");
    const noAssets = bridge({ assets: Promise.reject(new EngineError("engine_unavailable")) });
    expect(await codeOf(noAssets.client.load(SOLA, 2, []))).toBe("engine_unavailable");

    const events: unknown[] = [];
    const adapter = createMotionAdapter({
      prepare: () => broken.client.load(SOLA, 2, []).then(() => undefined),
      paint: (_s, frame) => broken.client.paint(frame, "exact", 320, 180),
      now: () => 0,
      requestFrame: () => 0,
      cancelFrame: () => undefined,
    });
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "b", version: 1, generation: 1, scene: sola });
    await settle();
    expect(events).toEqual([{ type: "failed", reason: "engine_unavailable" }]);
  });

  test("render targets off the film's aspect ratio or out of range fail closed", async () => {
    const { client, host, sent } = bridge();
    await client.load(SOLA, 2, []);
    expect(await codeOf(client.paint(0, "exact", 320, 170))).toBe("invalid_render_target");
    await client.load(SOLA, 2, []);
    expect(await codeOf(client.paint(360, "exact", 320, 180))).toBe("frame_out_of_range");
    // Sizes outside 16–3840 never reach the engine: the message itself is refused.
    const before = sent.length;
    await host.handle({ type: "render", seq: 99, frame: 0, width: 8, height: 8, mode: "exact" });
    expect(sent.length).toBe(before);
  });
});

describe("M11 message identity", () => {
  test("the worker drops anything outside the protocol unanswered", async () => {
    const { host, sent, client } = bridge();
    await client.load(SOLA, 2, []);
    const before = sent.length;
    for (const bad of [
      null,
      "render",
      { type: "eval", code: "1" },
      { type: "render", seq: -1, frame: 0, width: 320, height: 180, mode: "exact" },
      { type: "render", seq: 1, frame: 0, width: 320, height: 180, mode: "exact", extra: 1 },
      { type: "render", seq: 1, frame: 0.5, width: 320, height: 180, mode: "exact" },
      { type: "query", id: 1, kind: "eval", frame: 0, args: [] },
      { type: "load", generation: 9, sceneJson: SOLA, maxSchema: 3, stills: [] },
      { type: "init", module: {}, fonts: [], canvas: null },
      { type: "__proto__" },
    ]) {
      await host.handle(bad);
    }
    await settle();
    expect(sent.length).toBe(before);
  });

  test("the client ignores forged, stale and malformed replies; only the real one commits", async () => {
    const { client, forge } = bridge();
    await client.load(SOLA, 2, []);
    let committed: { exact: boolean } | null = null;
    const paint = client.paint(10, "exact", 320, 180).then((r) => {
      committed = r;
      return r;
    });
    const staged = {
      type: "staged",
      generation: 1,
      seq: 1,
      frame: 10,
      mode: "exact",
      exact: true,
      width: 320,
      height: 180,
      receivedAt: 0,
      renderMs: 1,
      pixels: new Uint8ClampedArray(4),
      bitmap: null,
    };
    // seq 1 is this paint; generation 1 is the current load.
    forge({ ...staged, generation: 0 });
    forge({ ...staged, seq: 7, frame: 99 });
    forge({ ...staged, exact: "yes" });
    forge({ ...staged, x: 1 });
    forge({ ...staged, frame: 11 });
    forge({ type: "failed", generation: 0, code: "paint_failed" });
    forge({ type: "ready", generation: 0, durationFrames: 1 });
    await Promise.resolve();
    expect(committed).toBeNull();
    expect((await paint).exact).toBe(true);
  });

  test("a newer load supersedes an older one; the older never reports ready", async () => {
    const { client } = bridge();
    const first = codeOf(client.load(JSON.stringify(withStill), 2, []));
    const second = client.load(SOLA, 2, []);
    expect(await first).toBe("superseded");
    expect(await second).toEqual({ durationFrames: 360 });
  });

  test("a newer paint or load rejects the prior pending paint as superseded", async () => {
    const { client } = bridge();
    await client.load(SOLA, 2, []);
    const first = codeOf(client.paint(0, "exact", 320, 180));
    const second = client.paint(1, "exact", 320, 180);
    expect(await first).toBe("superseded");
    expect((await second).exact).toBe(true);
    const loaded = client.paint(2, "exact", 320, 180);
    const next = client.load(SOLA, 2, []);
    expect(await codeOf(loaded)).toBe("superseded");
    expect(await next).toEqual({ durationFrames: 360 });
  });

  test("renders that arrive while one is painting collapse into the newest", async () => {
    const { client, sent } = bridge();
    await client.load(SOLA, 2, []);
    const all = [0, 1, 2, 3].map((f) => client.paint(f, "live", 320, 180).catch(() => null));
    expect((await all[3])?.exact).toBe(true);
    const frames = sent
      .filter((m) => m.type === "staged")
      .map((m) => (m as { frame: number }).frame);
    expect(frames.at(-1)).toBe(3);
    expect(frames).not.toContain(0);
    expect(frames.length).toBeLessThan(4);
  });

  test("a render from an old generation never paints after a new load starts", async () => {
    const { host, sent } = bridge();
    await host.handle({
      type: "init",
      module: MODULE,
      fonts: packagedFontFiles(),
      canvas: null,
    });
    await host.handle({ type: "load", generation: 1, sceneJson: SOLA, maxSchema: 2, stills: [] });
    const before = sent.filter((m) => m.type === "staged").length;
    const stale = host.handle({
      type: "render",
      seq: 1,
      frame: 10,
      width: 320,
      height: 180,
      mode: "exact",
    });
    const next = host.handle({
      type: "load",
      generation: 2,
      sceneJson: SOLA,
      maxSchema: 2,
      stills: [],
    });
    await Promise.all([stale, next]);
    await settle();
    expect(sent.filter((m) => m.type === "staged")).toHaveLength(before);
    // Positive control: a render for the ready new generation paints.
    await host.handle({
      type: "render",
      seq: 2,
      frame: 12,
      width: 320,
      height: 180,
      mode: "exact",
    });
    await settle();
    expect(
      sent
        .filter((m) => m.type === "staged")
        .slice(before)
        .map((m) => (m as { frame: number }).frame),
    ).toEqual([12]);
  });

  test("client cancelPaint rejects its queued paint before it can reach the canvas", async () => {
    const { client, sent } = bridge();
    await client.load(SOLA, 2, []);
    const before = sent.filter((m) => m.type === "staged").length;
    const pending = client.paint(10, "exact", 320, 180).catch((error: unknown) => error);
    client.cancelPaint();
    const error = await pending;
    expect(error).toBeInstanceOf(EngineError);
    expect((error as EngineError).code).toBe("superseded");
    await settle();
    expect(sent.filter((m) => m.type === "staged")).toHaveLength(before);
    // Positive control: a fresh paint after cancellation commits.
    expect((await client.paint(11, "exact", 320, 180)).exact).toBe(true);
  });

  test("a superseded or canceled render never paints; a later single render does", async () => {
    const { host, sent } = bridge();
    await host.handle({
      type: "init",
      module: MODULE,
      fonts: packagedFontFiles(),
      canvas: null,
    });
    await host.handle({ type: "load", generation: 1, sceneJson: SOLA, maxSchema: 2, stills: [] });
    const before = sent.filter((m) => m.type === "staged").length;
    // Two renders queued before the worker paints: only the newest reaches the canvas.
    const first = host.handle({
      type: "render",
      seq: 1,
      frame: 10,
      width: 320,
      height: 180,
      mode: "exact",
    });
    const second = host.handle({
      type: "render",
      seq: 2,
      frame: 11,
      width: 320,
      height: 180,
      mode: "exact",
    });
    await Promise.all([first, second]);
    await settle();
    const painted = sent.filter((m) => m.type === "staged").slice(before);
    expect(painted.map((m) => (m as { frame: number }).frame)).toEqual([11]);
    expect(painted.every((m) => (m as { seq: number }).seq === 2)).toBe(true);

    // Cancel clears a queued render before it starts; the positive control after it paints.
    const beforeCancel = sent.filter((m) => m.type === "staged").length;
    const queued = host.handle({
      type: "render",
      seq: 3,
      frame: 12,
      width: 320,
      height: 180,
      mode: "exact",
    });
    await host.handle({ type: "cancel", generation: 1 });
    await queued;
    await settle();
    expect(sent.filter((m) => m.type === "staged")).toHaveLength(beforeCancel);
    await host.handle({
      type: "render",
      seq: 4,
      frame: 13,
      width: 320,
      height: 180,
      mode: "exact",
    });
    await settle();
    expect(
      sent
        .filter((m) => m.type === "staged")
        .slice(beforeCancel)
        .map((m) => (m as { frame: number }).frame),
    ).toEqual([13]);
  });
});

describe("N12 live frame timings", () => {
  test("timing stays exact through the actual visible commit, not the worker's staging end", async () => {
    const sent: FromWorker[] = [];
    let hostCalls = 0;
    let committedAt = 0;
    let commitAt = 133.31;
    const previousImageData = (globalThis as unknown as { ImageData?: unknown }).ImageData;
    (globalThis as unknown as { ImageData?: unknown }).ImageData = class {
      constructor(
        readonly data: Uint8ClampedArray,
        readonly width: number,
        readonly height: number,
      ) {}
    };
    try {
      const worker: WorkerLike = {
        onmessage: null,
        postMessage: (message) => queueMicrotask(() => void host.handle(message)),
        terminate: () => undefined,
      };
      const host = createEngineHost({
        post: (message) => {
          sent.push(message);
          queueMicrotask(() => worker.onmessage?.({ data: message }));
        },
        initEngine: async (module) => initEngineSync(module),
        now: () => {
          hostCalls += 1;
          return hostCalls === 1 ? 100 : 120;
        },
      });
      const surface = {
        width: 0,
        height: 0,
        getContext: () => ({
          putImageData: () => {
            committedAt = commitAt;
          },
          drawImage: () => undefined,
        }),
      };
      const client = createEngineClient(worker, {
        now: () => {
          hostCalls += 1;
          return committedAt || 0;
        },
      });
      client.init(Promise.resolve({ module: MODULE, fonts: packagedFontFiles() }), surface);
      await client.load(SOLA, 2, []);
      hostCalls = 0;
      const result = await client.paint(72, "live", 320, 180);
      expect(committedAt).toBe(133.31);
      expect(result).toEqual({ exact: true, ms: 33.31 });
      expect(sent.filter((m) => m.type === "staged").at(-1)).toMatchObject({
        frame: 72,
        mode: "live",
        receivedAt: 100,
        renderMs: 20,
      });
      commitAt = 150.0;
      hostCalls = 0;
      const second = await client.paint(73, "live", 320, 180);
      expect(second.exact).toBe(true);
      expect(second.ms).toBe(50);
    } finally {
      (globalThis as unknown as { ImageData?: unknown }).ImageData = previousImageData;
    }
  });
});

describe("live playback sizing and the fast-path switch", () => {
  test("render targets keep the film's exact aspect ratio inside the engine's limits", () => {
    expect(renderSize(1920, 1080, 1280)).toEqual({ width: 1280, height: 720 });
    expect(renderSize(1920, 1080, 1000)).toEqual({ width: 992, height: 558 });
    expect(renderSize(1920, 1080, 4)).toEqual({ width: 32, height: 18 });
    expect(renderSize(1920, 1080, 99_999)).toEqual({ width: 3840, height: 2160 });
    expect(renderSize(1080, 1920, 540)).toEqual({ width: 540, height: 960 });
  });

  test("live frames cap at a 720-pixel short edge; paused frames at the composition", () => {
    expect(paintSize(sola, 1280, 2, "exact")).toEqual({ width: 1920, height: 1080 });
    expect(paintSize(sola, 1280, 2, "live")).toEqual({ width: 1280, height: 720 });
    expect(paintSize(sola, 640, 1, "live")).toEqual({ width: 640, height: 360 });
  });

  test("the fast path turns on once the last live engine frames' p95 misses 25 ms", () => {
    expect(p95([])).toBe(0);
    expect(p95(Array.from({ length: 20 }, (_, i) => i + 1))).toBe(19);
    expect(overBudget([400, 410])).toBe(false);
    expect(overBudget([400, 410, 420])).toBe(true);
    expect(overBudget(Array(30).fill(10))).toBe(false);
    // One slow frame in 30 is within p95; two are not.
    expect(overBudget([...Array(29).fill(10), 400])).toBe(false);
    expect(overBudget([...Array(28).fill(10), 400, 400])).toBe(true);
    // Only the last 30 count.
    expect(overBudget([400, 400, 400, ...Array(30).fill(10)])).toBe(false);
  });
});
