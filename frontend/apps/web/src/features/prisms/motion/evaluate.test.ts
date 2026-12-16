import { describe, expect, test } from "bun:test";
import fixture from "../../../../../../../tests/fixtures/motion-scenes.json";
import {
  apply,
  bounds,
  ease,
  evaluateLayer,
  hitTest,
  hitTestAll,
  invert,
  layerMatrix,
  placedLayers,
  poseAt,
} from "./evaluate";
import type { MotionLayer, MotionScene } from "./scene";

const scene = fixture.validation[0]?.scene as unknown as MotionScene;

describe("the evaluate cases shared with the server", () => {
  for (const c of fixture.evaluate) {
    test(`${c.layer} at frame ${c.frame}`, () => {
      const pose = evaluateLayer(scene, c.layer, c.frame);
      expect(pose).not.toBeNull();
      for (const [prop, want] of Object.entries(c.expect)) {
        const got = pose?.[prop as keyof typeof pose];
        if (typeof want === "boolean") expect(got).toBe(want);
        else expect(Math.abs((got as number) - want)).toBeLessThanOrEqual(1e-6);
      }
    });
  }
});

describe("easing", () => {
  test("each curve starts at 0 and the moving ones end at 1", () => {
    for (const kind of ["linear", "outCubic", "inOutCubic"] as const) {
      expect(ease(kind, 0)).toBe(0);
      expect(ease(kind, 1)).toBe(1);
    }
    expect(ease("hold", 0.99)).toBe(0);
    expect(ease("inOutCubic", 0.25)).toBeCloseTo(0.0625, 12);
    expect(ease("inOutCubic", 0.75)).toBeCloseTo(0.9375, 12);
  });
});

function layer(over: Partial<MotionLayer> & Pick<MotionLayer, "id">): MotionLayer {
  return {
    type: "shape",
    shape: "rect",
    fill: "#000000",
    name: over.id,
    z: 0,
    inFrame: 0,
    outFrameExclusive: 90,
    box: [100, 100, 200, 100],
    ...over,
  } as MotionLayer;
}

function sceneWith(layers: MotionLayer[]): MotionScene {
  return {
    schema: 1,
    width: 1920,
    height: 1080,
    fps: 30,
    durationFrames: 90,
    background: "#ffffff",
    seed: 1,
    assets: [],
    scenes: [{ id: "a", name: "A", startFrame: 0, durationFrames: 90, layers }],
  };
}

const norm = (s: MotionScene, x: number, y: number) => ({ x: x / s.width, y: y / s.height });

describe("matrices", () => {
  test("rotation is clockwise about the box centre and inverts exactly", () => {
    const l = layer({ id: "bar", box: [100, 100, 200, 100] });
    const m = layerMatrix(l, { ...poseAt(l, 0), rotation: 90 });
    // The box's top-right corner turns clockwise to the bottom right of the centre.
    const p = apply(m, { x: 300, y: 100 });
    expect(p.x).toBeCloseTo(250, 9);
    expect(p.y).toBeCloseTo(250, 9);
    const back = apply(invert(m) ?? m, p);
    expect(back.x).toBeCloseTo(300, 9);
    expect(back.y).toBeCloseTo(100, 9);
  });

  test("scale and translate keep the centre plus the offset", () => {
    const l = layer({ id: "bar" });
    const m = layerMatrix(l, { ...poseAt(l, 0), scaleX: 2, scaleY: 3, translateX: 10 });
    const c = apply(m, { x: 200, y: 150 });
    expect(c).toEqual({ x: 210, y: 150 });
    expect(apply(m, { x: 100, y: 100 })).toEqual({ x: 10, y: 0 });
  });

  test("a singular matrix has no inverse", () => {
    expect(invert({ a: 0, b: 0, c: 0, d: 1, e: 0, f: 0 })).toBeNull();
  });
});

describe("hit testing", () => {
  test("a rotated layer is hit inside its turned box, not its original corners", () => {
    const s = sceneWith([
      layer({ id: "bar", keys: { rotation: [{ frame: 0, value: 90, ease: "hold" }] } }),
    ]);
    // Centre (200, 150); after a quarter turn the box spans x 150–250, y 50–250.
    expect(hitTest(s, 0, norm(s, 200, 240))?.layerId).toBe("bar");
    expect(hitTest(s, 0, norm(s, 290, 110))).toBeNull();
    const hit = hitTest(s, 0, norm(s, 250, 250));
    expect(hit?.local.x).toBeCloseTo(1, 9);
    expect(hit?.local.y).toBeCloseTo(0, 9);
  });

  test("overlapping layers answer in reverse paint order: z, then declaration", () => {
    const s = sceneWith([
      layer({ id: "top", z: 2 }),
      layer({ id: "low", z: 1 }),
      layer({ id: "tie-a", z: 2 }),
    ]);
    expect(placedLayers(s, 0).map((p) => p.layer.id)).toEqual(["low", "top", "tie-a"]);
    expect(hitTestAll(s, 0, norm(s, 150, 150)).map((h) => h.layerId)).toEqual([
      "tie-a",
      "top",
      "low",
    ]);
  });

  test("an ellipse is hit inside its curve only, and a transparent layer not at all", () => {
    const s = sceneWith([
      layer({ id: "dot", shape: "ellipse", box: [0, 0, 100, 100] } as Partial<MotionLayer> & {
        id: string;
      }),
      layer({
        id: "ghost",
        box: [500, 500, 50, 50],
        keys: { opacity: [{ frame: 0, value: 0, ease: "hold" }] },
      }),
    ]);
    expect(hitTest(s, 0, norm(s, 50, 50))?.layerId).toBe("dot");
    expect(hitTest(s, 0, norm(s, 5, 5))).toBeNull();
    expect(hitTest(s, 0, norm(s, 520, 520))).toBeNull();
  });

  test("a point in the letterbox is ignored", () => {
    const s = sceneWith([layer({ id: "full", box: [0, 0, 1920, 1080] })]);
    expect(hitTest(s, 0, { x: 0.5, y: 0.5 })?.layerId).toBe("full");
    expect(hitTest(s, 0, { x: -0.01, y: 0.5 })).toBeNull();
    expect(hitTest(s, 0, { x: 0.5, y: 1.2 })).toBeNull();
  });

  test("a layer outside its frame range or shot is neither hit nor bounded", () => {
    expect(hitTest(scene, 29, norm(scene, 960, 860))?.layerId).not.toBe("dot");
    expect(hitTest(scene, 30, norm(scene, 960, 860))?.layerId).toBe("dot");
    expect(bounds(scene, 60, "dot")).toBeNull();
    expect(bounds(scene, 0, "missing")).toBeNull();
  });
});

describe("bounds", () => {
  test("an unrotated layer's bounds are its box moved by the pose", () => {
    const b = bounds(scene, 0, "headline");
    expect(b?.left).toBeCloseTo(120, 9);
    expect(b?.top).toBeCloseTo(360, 9);
    expect(b?.width).toBeCloseTo(1040, 9);
    expect(b?.height).toBeCloseTo(240, 9);
  });

  test("a rotated layer's bounds enclose its turned corners", () => {
    const s = sceneWith([
      layer({ id: "bar", keys: { rotation: [{ frame: 0, value: 90, ease: "hold" }] } }),
    ]);
    const b = bounds(s, 0, "bar");
    expect(b?.left).toBeCloseTo(150, 9);
    expect(b?.top).toBeCloseTo(50, 9);
    expect(b?.width).toBeCloseTo(100, 9);
    expect(b?.height).toBeCloseTo(200, 9);
  });
});
