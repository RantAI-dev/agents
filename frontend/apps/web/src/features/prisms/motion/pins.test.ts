import { describe, expect, test } from "bun:test";
import { MotionFilm } from "@rantai/motion-engine";
import { diskEngine } from "@rantai/motion-engine/testing";
import { createMotionAdapter } from "./adapter";
import { buildMotionAnchor } from "./anchor";
import {
  type Rect,
  captureChoices,
  capturePin,
  clientToStage,
  contentRect,
  groupPins,
  layerChoices,
  pinSpot,
  pointerCapture,
  stageToBox,
} from "./pins";
import { reviewFilm, testGeometry } from "./testScenes";

const film = reviewFilm();
const geometry = testGeometry(film);
const at72 = { version: 1, buildKey: "p:1", frame: 72 };

/** The client point over a layer's local point at a frame, for an element box. */
function clientOver(box: Rect, layerId: string, frame: number, local = { x: 0.5, y: 0.5 }) {
  const stage = geometry.stageOf(frame, layerId, local);
  if (!stage) throw new Error(`${layerId} is not visible at ${frame}`);
  const p = stageToBox(box, film.width, film.height, stage);
  return { x: box.left + p.x, y: box.top + p.y };
}

function captured(box: Rect, x: number, y: number, frozen = at72) {
  const c = capturePin(geometry, frozen, box, x, y);
  if (c.kind !== "captured") throw new Error(c.kind);
  return c;
}

/** Design-pixel distance between two stage points. */
const designPx = (a: { x: number; y: number }, b: { x: number; y: number }) =>
  Math.hypot((a.x - b.x) * film.width, (a.y - b.y) * film.height);

describe("M03 pointer to stage", () => {
  const box = { left: 40, top: 120, width: 960, height: 540 };

  test("clicking the rotating label at frame 72 selects it at its own local point", () => {
    const p = clientOver(box, "reveal_label", 72, { x: 0.3, y: 0.7 });
    const c = captured(box, p.x, p.y);
    expect(c.hits[0]?.layerId).toBe("reveal_label");
    expect(c.hits[0]?.local.x).toBeCloseTo(0.3, 9);
    expect(c.hits[0]?.local.y).toBeCloseTo(0.7, 9);
  });

  test("1× and 2× pixel ratios give the same anchor: only the CSS box counts", () => {
    const p = clientOver(box, "reveal_label", 72);
    const element = (scale: number) => ({
      width: box.width * scale,
      height: box.height * scale,
      getBoundingClientRect: () => box,
    });
    const one = pointerCapture(geometry, at72, element(1), p.x, p.y);
    const two = pointerCapture(geometry, at72, element(2), p.x, p.y);
    expect(two).toEqual(one);
    expect(one.kind === "captured" && one.hits[0]?.layerId).toBe("reveal_label");
  });

  test("a letterboxed player ignores clicks in the bars and maps the picture exactly", () => {
    const square = { left: 0, top: 0, width: 1000, height: 1000 };
    const content = contentRect(square, film.width, film.height);
    expect(content.top).toBeCloseTo(218.75, 9);
    expect(content.height).toBeCloseTo(562.5, 9);
    expect(capturePin(geometry, at72, square, 500, 100)).toEqual({ kind: "letterbox" });
    expect(capturePin(geometry, at72, square, 500, 900)).toEqual({ kind: "letterbox" });
    const stage = clientToStage(square, film.width, film.height, 500, 218.75 + 562.5 / 4);
    expect(stage?.x).toBeCloseTo(0.5, 9);
    expect(stage?.y).toBeCloseTo(0.25, 9);
    const p = clientOver(square, "reveal_label", 72);
    expect(captured(square, p.x, p.y).hits[0]?.layerId).toBe("reveal_label");
  });

  test("resizing keeps the anchor: the pin lands on the same stage point at any size", () => {
    const p = clientOver(box, "reveal_label", 72, { x: 0.2, y: 0.4 });
    const hit = captured(box, p.x, p.y).hits[0];
    if (!hit) throw new Error("no hit");
    for (const size of [
      { width: 320, height: 180 },
      { width: 1280, height: 720 },
    ]) {
      const spot = geometry.project(72, hit.layerId, hit.local);
      if (!spot) throw new Error("hidden");
      const placed = stageToBox(size, film.width, film.height, spot);
      const back = clientToStage(
        { left: 0, top: 0, ...size },
        film.width,
        film.height,
        placed.x,
        placed.y,
      );
      expect(designPx(back ?? { x: -1, y: -1 }, spot)).toBeLessThan(1e-6);
    }
  });

  test("a click is resolved on the frozen frame even after the playhead moves", () => {
    let painted = -1;
    const adapter = createMotionAdapter({
      paint: (_s, f) => {
        painted = f;
      },
      prepare: () => Promise.resolve(),
      now: () => 0,
      requestFrame: () => 0,
      cancelFrame: () => undefined,
    });
    adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
    return Promise.resolve().then(() => {
      adapter.seek(72, 1);
      const frozen = adapter.freeze(2);
      expect(frozen?.frame).toBe(72);
      const p = clientOver(box, "reveal_label", 72);
      adapter.seek(110, 3);
      expect(painted).toBe(110);
      const c = captured(box, p.x, p.y, {
        version: 1,
        buildKey: "p:1",
        frame: frozen?.frame ?? -1,
      });
      expect(c.at.frame).toBe(72);
      expect(c.hits[0]?.layerId).toBe("reveal_label");
      expect(capturePin(geometry, null, box, p.x, p.y)).toEqual({ kind: "unconfirmed" });
    });
  });
});

describe("M03 targets", () => {
  const box = { left: 0, top: 0, width: 1920, height: 1080 };

  test("a fully transparent layer cannot be hit and offers only point and frame", () => {
    const c = captured(box, 100, 100);
    expect(c.hits).toEqual([]);
    expect(captureChoices(c).map((x) => x.id)).toEqual(["point", "frame"]);
    expect(layerChoices(geometry, 72).map((x) => x.label)).not.toContain("Ghost");
  });

  test("overlapping layers keep the top one and list the one beneath as an alternative", () => {
    const p = clientOver(box, "reveal_label", 72);
    const choices = captureChoices(captured(box, p.x, p.y));
    expect(choices.map((x) => x.id)).toEqual([
      "layer:reveal_label",
      "layer:reveal_can",
      "point",
      "frame",
    ]);
  });

  test("a keyboard user can choose every visible layer by name at its centre, or the frame", () => {
    expect(layerChoices(geometry, 72).map((x) => x.label)).toEqual([
      "Can label",
      "Can",
      "Headline",
      "Frame only",
    ]);
  });

  test("reprojection on every frame of the shot stays within two design pixels", () => {
    const local = { x: 0.85, y: 0.15 };
    const p = clientOver(box, "reveal_label", 72, local);
    const [choice] = captureChoices(captured(box, p.x, p.y));
    if (choice?.target.type !== "layer") throw new Error("no layer");
    const anchor = buildMotionAnchor(
      film,
      { start: 72, endExclusive: 73, reference: 72 },
      choice.target,
    );
    if (!anchor) throw new Error("no anchor");
    const engineFilm = MotionFilm.load(JSON.stringify(film), 2, diskEngine().fonts);
    for (let frame = 0; frame < 120; frame++) {
      const b = engineFilm.bounds(frame, "reveal_label");
      const spot = pinSpot(geometry, anchor, frame);
      if (!b || !spot) throw new Error(`hidden at ${frame}`);
      // Independent of the matrix inverse: interpolate the transformed box corners.
      const [[x0, y0], [x1, y1], , [x3, y3]] = b.corners;
      const expected = {
        x: (x0 + local.x * (x1 - x0) + local.y * (x3 - x0)) / film.width,
        y: (y0 + local.x * (y1 - y0) + local.y * (y3 - y0)) / film.height,
      };
      expect(designPx(spot.at, expected)).toBeLessThanOrEqual(2);
      expect(spot.current).toBe(frame === 72);
    }
    expect(pinSpot(geometry, anchor, 150)).toBeNull();
    engineFilm.free();
  });

  test("a pin hides when its layer is covered, and a point shows only on its interval", () => {
    const covered = buildMotionAnchor(
      film,
      { start: 72, endExclusive: 73, reference: 72 },
      { type: "layer", layerId: "reveal_can", local: [0.5, 0.5], stage: [0.72, 0.5] },
    );
    if (!covered) throw new Error("no anchor");
    expect(pinSpot(geometry, covered, 72)).toBeNull();
    const point = { sceneId: "reveal", startFrame: 10, endFrameExclusive: 20 } as const;
    const target = { type: "point", stage: [0.1, 0.1] } as const;
    expect(pinSpot(geometry, { ...point, target }, 15)?.at).toEqual({ x: 0.1, y: 0.1 });
    expect(pinSpot(geometry, { ...point, target }, 20)).toBeNull();
    expect(pinSpot(geometry, { ...point, target: { type: "frame" } }, 15)).toBeNull();
  });

  test("pins closer than 24 CSS pixels group into one count", () => {
    const groups = groupPins([
      { id: "a", x: 100, y: 100 },
      { id: "b", x: 115, y: 110 },
      { id: "c", x: 300, y: 100 },
      { id: "d", x: 130, y: 120 },
    ]);
    expect(groups.map((g) => g.map((p) => p.id))).toEqual([["a", "b", "d"], ["c"]]);
    expect(
      groupPins([
        { x: 0, y: 0 },
        { x: 24, y: 0 },
      ]),
    ).toHaveLength(2);
  });
});
