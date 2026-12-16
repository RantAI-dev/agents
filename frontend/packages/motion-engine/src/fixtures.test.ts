// E01, WebAssembly half: every case of the shared fixtures reports its exact code, and evaluation,
// easing, transitions and hit-tests match within 1e-6 (T0). Schema-1 results are the same under
// maxSchema 2, except the `schema 2` case, which becomes valid. Mirrors `tests/fixtures.rs`.

import { describe, expect, test } from "bun:test";
import { EngineError, MotionFilm, evalEase } from "./index";
import { diskEngine, fixture } from "./testing";

const { fonts } = diskEngine();

interface ValidationCase {
  name: string;
  valid: boolean;
  error?: string;
  scene: unknown;
}

/** The validator's code for a scene, or null when it loads. */
function codeOf(scene: unknown, maxSchema: number): string | null {
  try {
    MotionFilm.load(JSON.stringify(scene), maxSchema, fonts).free();
    return null;
  } catch (error) {
    if (error instanceof EngineError) return error.code;
    throw error;
  }
}

/** Every field `expected` names matches `actual`; numbers within 1e-6, unit lists by `unit`. */
function expectMatch(expected: unknown, actual: unknown, path: string): void {
  if (expected === null) return;
  if (typeof expected === "number") {
    expect(typeof actual, path).toBe("number");
    expect(Math.abs((actual as number) - expected), path).toBeLessThanOrEqual(1e-6);
    return;
  }
  if (typeof expected === "boolean" || typeof expected === "string") {
    expect(actual, path).toBe(expected);
    return;
  }
  if (Array.isArray(expected)) {
    expect(Array.isArray(actual), path).toBe(true);
    const items = actual as unknown[];
    const byUnit =
      expected.length > 0 && expected.every((e) => e && typeof e === "object" && "unit" in e);
    if (byUnit) {
      for (const e of expected as { unit: number }[]) {
        const match = items.find((a) => (a as { unit?: number }).unit === e.unit);
        expect(match, `${path}[unit=${e.unit}]`).toBeDefined();
        expectMatch(e, match, `${path}[unit=${e.unit}]`);
      }
      return;
    }
    expect(items.length, `${path} length`).toBe(expected.length);
    expected.forEach((e, i) => expectMatch(e, items[i], `${path}[${i}]`));
    return;
  }
  expect(actual !== null && typeof actual === "object", path).toBe(true);
  for (const [key, value] of Object.entries(expected as Record<string, unknown>)) {
    const got = (actual as Record<string, unknown>)[key];
    expect(got, `${path}.${key}`).toBeDefined();
    expectMatch(value, got, `${path}.${key}`);
  }
}

describe("E01 schema 1 (motion-scenes.json)", () => {
  const doc = fixture<{
    validation: ValidationCase[];
    evaluate: { layer: string; frame: number; expect: Record<string, unknown> }[];
  }>("motion-scenes.json");

  test("every case reports its exact code under maxSchema 1 and 2", () => {
    expect(doc.validation.length).toBeGreaterThan(0);
    for (const c of doc.validation) {
      if (c.name === "schema 2") {
        expect(codeOf(c.scene, 1), c.name).toBe("schema_unsupported");
        expect(codeOf(c.scene, 2), c.name).toBeNull();
        continue;
      }
      const want = c.valid ? null : (c.error ?? "");
      expect(codeOf(c.scene, 1), `${c.name} max 1`).toBe(want);
      expect(codeOf(c.scene, 2), `${c.name} max 2`).toBe(want);
    }
  });

  test("the evaluate cases are unchanged under maxSchema 1 and 2", () => {
    const scene = JSON.stringify(doc.validation[0]?.scene);
    for (const maxSchema of [1, 2]) {
      const film = MotionFilm.load(scene, maxSchema, fonts);
      for (const c of doc.evaluate) {
        const pose = film.pose(c.frame, c.layer);
        expect(pose, `${c.layer}@${c.frame}`).not.toBeNull();
        expectMatch(c.expect, pose, `${c.layer}@${c.frame} max ${maxSchema}`);
      }
      film.free();
    }
  });
});

describe("E01 schema 2 (motion-scenes-v2.json)", () => {
  const doc = fixture<{
    maxSchema: number;
    validation: ValidationCase[];
    evaluate: { scene: string; layer: string; frame: number; expect: unknown }[];
    ease: { ease: unknown; t: number; segmentFrames?: number; expect: number }[];
    transitions: { scene: string; frame: number; expect: unknown }[];
    hitTest: { scene: string; frame: number; point: [number, number]; expect: string[] }[];
  }>("motion-scenes-v2.json");
  const films = new Map<string, MotionFilm>();

  test("every case reports its exact code", () => {
    expect(doc.maxSchema).toBe(2);
    for (const c of doc.validation) {
      const code = codeOf(c.scene, 2);
      expect(code, c.name).toBe(c.valid ? null : (c.error ?? ""));
      if (c.valid) films.set(c.name, MotionFilm.load(JSON.stringify(c.scene), 2, fonts));
    }
  });

  const film = (name: string) => {
    const f = films.get(name);
    if (!f) throw new Error(`no valid case named ${name}`);
    return f;
  };

  test("evaluate", () => {
    expect(doc.evaluate.length).toBeGreaterThan(0);
    for (const c of doc.evaluate) {
      const label = `${c.scene}.${c.layer}@${c.frame}`;
      expectMatch(c.expect, film(c.scene).pose(c.frame, c.layer), label);
    }
  });

  test("ease", () => {
    expect(doc.ease.length).toBeGreaterThan(0);
    for (const c of doc.ease) {
      const got = evalEase(c.ease, c.t, c.segmentFrames ?? 30);
      expect(Math.abs(got - c.expect), JSON.stringify(c)).toBeLessThanOrEqual(1e-6);
    }
  });

  test("transitions", () => {
    expect(doc.transitions.length).toBeGreaterThan(0);
    for (const c of doc.transitions) {
      const got = film(c.scene).transitionAt(c.frame);
      const label = `${c.scene} transition@${c.frame}`;
      if (c.expect === null) expect(got, label).toBeNull();
      else expectMatch(c.expect, got, label);
    }
  });

  test("hitTest", () => {
    expect(doc.hitTest.length).toBeGreaterThan(0);
    for (const c of doc.hitTest) {
      const hits = film(c.scene).hitTest(c.frame, c.point[0], c.point[1]);
      expect(
        hits.map((h) => h.layerId),
        `${c.scene} @${c.frame} (${c.point})`,
      ).toEqual(c.expect);
    }
  });
});
