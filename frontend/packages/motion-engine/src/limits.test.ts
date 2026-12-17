// N13 shipped-binary half: the committed WebAssembly build must match native on the aggregate
// decoded-still budget and the simultaneous surface budget, with positive controls for both.

import { describe, expect, test } from "bun:test";
import { deflateSync } from "node:zlib";
import { EngineError, MotionFilm, type MotionFonts } from "./index";
import { diskEngine, fixture } from "./testing";

const { fonts } = diskEngine();

function sceneWithAssets(count: number): unknown {
  const sola = fixture<{ scene: Record<string, unknown> }>("motion-sola.json");
  const scene = JSON.parse(JSON.stringify(sola.scene)) as Record<string, unknown>;
  scene.assets = Array.from({ length: count }, (_, index) => ({
    id: `a${index}`,
    fileId: "f",
    hash: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    mime: "image/png",
    bytes: 1,
    width: 4000,
    height: 4000,
  }));
  return scene;
}

function crc32(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) {
      crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Uint8Array): Uint8Array {
  const chunk = new Uint8Array(12 + data.length);
  const view = new DataView(chunk.buffer);
  view.setUint32(0, data.length);
  for (let index = 0; index < 4; index++) chunk[4 + index] = type.charCodeAt(index);
  chunk.set(data, 8);
  const crcInput = new Uint8Array(4 + data.length);
  crcInput.set(chunk.subarray(4, 8 + data.length));
  view.setUint32(8 + data.length, crc32(crcInput));
  return chunk;
}

/** A valid transparent RGBA PNG of the requested size; enough for the native decode path. */
function solidPng(width: number, height: number): Uint8Array {
  const header = new Uint8Array(13);
  const headerView = new DataView(header.buffer);
  headerView.setUint32(0, width);
  headerView.setUint32(4, height);
  header[8] = 8;
  header[9] = 6;
  const raw = new Uint8Array((width * 4 + 1) * height);
  const ihdr = pngChunk("IHDR", header);
  const idat = pngChunk("IDAT", deflateSync(raw));
  const iend = pngChunk("IEND", new Uint8Array());
  const signature = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
  const out = new Uint8Array(signature.length + ihdr.length + idat.length + iend.length);
  let offset = 0;
  for (const part of [signature, ihdr, idat, iend]) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function surfaceScene(): unknown {
  const layers: Record<string, unknown>[] = [];
  for (let index = 0; index < 6; index++) {
    layers.push({
      id: `g${index}`,
      type: "group",
      name: `G${index}`,
      z: index,
      inFrame: 0,
      outFrameExclusive: 45,
      box: [0, 0, 1920, 1080],
      keys: { blur: [{ frame: 0, value: 1.0, ease: "linear" }] },
      ...(index > 0 ? { parent: `g${index - 1}` } : {}),
    });
  }
  layers.push({
    id: "target",
    type: "shape",
    name: "Target",
    z: 10,
    inFrame: 0,
    outFrameExclusive: 45,
    box: [100, 100, 400, 300],
    shape: "rect",
    fill: "#ff0000",
    parent: "g5",
    mask: { layer: "source", mode: "alpha" },
    shadow: { color: "#000000ff", offsetX: 1.0, offsetY: 1.0, blur: 1.0 },
    keys: { blur: [{ frame: 0, value: 1.0, ease: "linear" }] },
  });
  layers.push({
    id: "source",
    type: "shape",
    name: "Source",
    z: 9,
    inFrame: 0,
    outFrameExclusive: 45,
    box: [100, 100, 400, 300],
    shape: "rect",
    fill: "#00ff00",
    parent: "g5",
    shadow: { color: "#000000ff", offsetX: 1.0, offsetY: 1.0, blur: 1.0 },
    keys: { blur: [{ frame: 0, value: 1.0, ease: "linear" }] },
  });
  return {
    schema: 2,
    width: 1920,
    height: 1080,
    fps: 30,
    durationFrames: 90,
    background: "#000000",
    seed: 1,
    assets: [
      {
        id: "a0",
        fileId: "f",
        hash: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        mime: "image/png",
        bytes: 1,
        width: 2000,
        height: 2000,
      },
    ],
    scenes: [
      {
        id: "first",
        name: "First",
        startFrame: 0,
        durationFrames: 45,
        layers: [],
      },
      {
        id: "second",
        name: "Second",
        startFrame: 45,
        durationFrames: 45,
        transition: { type: "fade", durationFrames: 10 },
        layers,
      },
    ],
  };
}

function load(scene: unknown, fonts: MotionFonts): MotionFilm {
  return MotionFilm.load(JSON.stringify(scene), 2, fonts);
}

describe("N13 committed Wasm boundaries match native", () => {
  test("committed_wasm_matches_native_aggregate_limit", () => {
    const four = load(sceneWithAssets(4), fonts);
    expect(four.durationFrames).toBe(360);
    four.free();

    let caught: EngineError | null = null;
    try {
      const five = load(sceneWithAssets(5), fonts);
      five.free();
    } catch (error) {
      if (!(error instanceof EngineError)) throw error;
      caught = error;
    }
    expect(caught).not.toBeNull();
    expect(caught?.code).toBe("scene_too_large");
    expect(caught?.path).toBe("/assets");
  });

  test(
    "simultaneous_surface_cap_rejects_oversize_and_allows_control",
    () => {
      const film = load(surfaceScene(), fonts);
      film.addStillPng("a0", solidPng(2000, 2000));
      const small = film.render(45, 320, 180);
      expect(small.length).toBe(320 * 180 * 4);
      let caught: EngineError | null = null;
      try {
        film.render(45, 3840, 2160);
      } catch (error) {
        if (!(error instanceof EngineError)) throw error;
        caught = error;
      }
      expect(caught).not.toBeNull();
      expect(caught?.code).toBe("invalid_render_target");
      film.free();
    },
    { timeout: 60_000 },
  );
});
