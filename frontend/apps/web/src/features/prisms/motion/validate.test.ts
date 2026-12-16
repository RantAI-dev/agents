import { describe, expect, test } from "bun:test";
import fixture from "../../../../../../../tests/fixtures/motion-scenes.json";
import { parseMotion, validateScene } from "./validate";

describe("the scene cases shared with the server", () => {
  for (const c of fixture.validation) {
    test(c.name, () => {
      const result = validateScene(c.scene);
      if (c.valid) {
        expect(result).toEqual({ ok: true, scene: c.scene as never });
      } else {
        expect(result.ok).toBe(false);
        expect(result.ok ? null : result.code).toBe((c as { error: string }).error as never);
      }
    });
  }

  test("every invalid case names an error", () => {
    for (const c of fixture.validation) expect(c.valid || "error" in c).toBe(true);
  });
});

const base = fixture.validation[0]?.scene;

describe("parseMotion", () => {
  test("a valid body parses into its scene", () => {
    const result = parseMotion(JSON.stringify(base));
    expect(result.ok).toBe(true);
  });

  test("text that is not JSON is reported before any schema check", () => {
    expect(parseMotion('{"schema":1,')).toEqual({ ok: false, code: "invalid_json", path: "" });
  });

  test("a body over 512 KiB is refused without parsing", () => {
    const big = `{"pad":"${"x".repeat(512 * 1024)}"}`;
    expect(parseMotion(big)).toEqual({ ok: false, code: "scene_too_large", path: "" });
  });

  test("an error carries the path of the offending field", () => {
    const scene = structuredClone(base) as { scenes: { layers: { keys: unknown }[] }[] };
    const layer = scene.scenes[0]?.layers[1];
    if (!layer) throw new Error("fixture changed");
    layer.keys = { opacity: [{ frame: 0, value: 2, ease: "linear" }] };
    expect(validateScene(scene)).toEqual({
      ok: false,
      code: "opacity_out_of_range",
      path: "scenes[0].layers[1].keys.opacity[0].value",
    });
  });

  test("a non-object root and a missing required field are refused", () => {
    expect(validateScene([])).toEqual({ ok: false, code: "schema_unsupported", path: "" });
    const { seed: _seed, ...noSeed } = base as Record<string, unknown>;
    expect(validateScene(noSeed)).toEqual({ ok: false, code: "unknown_field", path: "seed" });
  });

  test("a path on a rect and an asset over 16 megapixels are refused", () => {
    const scene = structuredClone(base) as {
      assets: { width: number; height: number }[];
      scenes: { layers: Record<string, unknown>[] }[];
    };
    const dot = scene.scenes[0]?.layers[2];
    if (!dot) throw new Error("fixture changed");
    dot.shape = "rect";
    dot.path = "M0 0";
    expect(validateScene(scene)).toMatchObject({
      code: "unknown_field",
      path: "scenes[0].layers[2].path",
    });
    dot.shape = "ellipse";
    dot.path = undefined;
    const asset = scene.assets[0];
    if (!asset) throw new Error("fixture changed");
    asset.width = 5000;
    asset.height = 5000;
    expect(validateScene(scene)).toMatchObject({
      code: "asset_unsupported",
      path: "assets[0].width",
    });
  });
});
