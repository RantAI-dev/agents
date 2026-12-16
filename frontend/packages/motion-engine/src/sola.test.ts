// M02, WebAssembly half: seeking every Sola frame in order and in seeded random order gives the right
// shot and geometry every time, and the same draw lists as the native goldens (D7, D8). Rasters of
// all 360 frames are E04 (`parity.test.ts`); here the cut frames are rendered out of order.

import { describe, expect, test } from "bun:test";
import { SOLA_RASTER, SOLA_SEED, loadSola, seededOrder, sha256, solaGoldens } from "./sola";
import { diskEngine, fixture } from "./testing";

const film = loadSola(diskEngine().fonts);
const golden = solaGoldens();
const doc = fixture<{
  shots: { id: string; startFrame: number; endFrameExclusive: number }[];
  seek: { frame: number; sceneId: string; inTransition: boolean }[];
  anchors: {
    referenceFrame: number;
    target: { type: string; layerId?: string; local?: [number, number]; stage?: [number, number] };
  }[];
}>("motion-sola.json");

const shotOf = (frame: number) =>
  doc.shots.find((s) => frame >= s.startFrame && frame < s.endFrameExclusive)?.id ?? null;

describe("M02 seeking the Sola film", () => {
  test("is 360 frames and the fixture's boundary frames land in their shots", () => {
    expect(film.durationFrames).toBe(360);
    for (const s of doc.seek) {
      expect(film.shotAt(s.frame), `shot at ${s.frame}`).toBe(s.sceneId);
      expect(film.transitionAt(s.frame) !== null, `transition at ${s.frame}`).toBe(s.inTransition);
    }
    expect(film.shotAt(360)).toBeNull();
  });

  test("in order and in seeded random order, every frame has its shot and native draw list", () => {
    const pass = (order: number[]) => {
      const out = new Map<number, string>();
      for (const frame of order) {
        expect(film.shotAt(frame), `shot at ${frame}`).toBe(shotOf(frame));
        out.set(frame, film.drawListHash(frame));
      }
      return out;
    };
    const ordered = pass(Array.from({ length: 360 }, (_, i) => i));
    const random = pass(seededOrder(360, SOLA_SEED));
    for (let frame = 0; frame < 360; frame++) {
      expect(ordered.get(frame), `frame ${frame}`).toBe(golden.get(frame)?.drawList as string);
      expect(random.get(frame), `frame ${frame} out of order`).toBe(ordered.get(frame) as string);
    }
  });

  test(
    "the cut frames, rendered backwards, match the native rasters",
    () => {
      for (const frame of [359, 240, 239, 120, 119, 0]) {
        const raster = film.render(frame, SOLA_RASTER.width, SOLA_RASTER.height);
        expect(raster.length).toBe(SOLA_RASTER.width * SOLA_RASTER.height * 4);
        expect(sha256(raster), `frame ${frame}`).toBe(golden.get(frame)?.raster as string);
      }
      // Six full 720p rasters take ~10 s while the rest of the suite shares the CPU; 5 s default is too tight.
    },
    { timeout: 120_000 },
  );

  test("each layer anchor projects within two design pixels and hits its own layer", () => {
    for (const a of doc.anchors) {
      const frame = a.referenceFrame;
      if (a.target.type !== "layer") {
        expect(film.hitTest(frame, 0.5, 0.5).length > 0 || frame === 359).toBe(true);
        continue;
      }
      const { layerId = "", local = [0, 0], stage = [0, 0] } = a.target;
      const p = film.project(frame, layerId, local[0], local[1]);
      if (!p) throw new Error(`no projection for ${layerId}@${frame}`);
      expect(Math.abs((p[0] - stage[0]) * 1920)).toBeLessThanOrEqual(2);
      expect(Math.abs((p[1] - stage[1]) * 1080)).toBeLessThanOrEqual(2);
      const [top] = film.hitTest(frame, stage[0], stage[1]);
      expect(top?.layerId).toBe(layerId);
      expect(Math.abs((top?.local[0] ?? -1) - local[0])).toBeLessThanOrEqual(0.005);
      expect(film.bounds(frame, layerId)?.width).toBeGreaterThan(0);
    }
  });

  test("frames past the end are refused, and geometry is empty there", () => {
    expect(() => film.drawListHash(360)).toThrow("frame_out_of_range");
    expect(() => film.render(360, 1280, 720)).toThrow("frame_out_of_range");
    expect(() => film.render(0, 1280, 700)).toThrow("invalid_render_target");
    expect(film.hitTest(360, 0.5, 0.5)).toEqual([]);
    expect(film.pose(360, "reveal_can")).toBeNull();
  });
});
