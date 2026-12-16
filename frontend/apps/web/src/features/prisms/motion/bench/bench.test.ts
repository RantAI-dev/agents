import { describe, expect, test } from "bun:test";
import { diffFrames, withinT3 } from "./fastPathParity";
import { summarize } from "./playbackBench";

describe("E05 tier T3 arithmetic", () => {
  const px = (n: number, rgba: number[]) =>
    new Uint8ClampedArray(Array.from({ length: n }, () => rgba).flat());

  test("identical frames differ by nothing", () => {
    const a = px(100, [10, 20, 30, 255]);
    expect(diffFrames(0, a, a)).toEqual({ frame: 0, meanAbs: 0, farShare: 0 });
  });

  test("a small even drift passes; one far pixel in 200 is exactly the limit", () => {
    const d = diffFrames(1, px(200, [100, 100, 100, 255]), px(200, [102, 100, 100, 255]));
    expect(d.meanAbs).toBeCloseTo(0.5 / 255, 12);
    expect(withinT3(d)).toBe(true);
    const far = px(200, [0, 0, 0, 255]);
    far[0] = 33;
    const one = diffFrames(2, px(200, [0, 0, 0, 255]), far);
    expect(one.farShare).toBe(0.005);
    expect(withinT3(one)).toBe(true);
    far[4] = 33;
    expect(withinT3(diffFrames(3, px(200, [0, 0, 0, 255]), far))).toBe(false);
  });

  test("a channel exactly 32 apart is not far", () => {
    const b = px(1, [32, 0, 0, 255]);
    expect(diffFrames(4, px(1, [0, 0, 0, 255]), b).farShare).toBe(0);
  });
});

describe("E09 summary", () => {
  test("p95 and the share over 33.3 ms decide the budget", () => {
    const fast = summarize("live", Array(100).fill(8), 97);
    expect(fast).toMatchObject({ p95: 8, slowPct: 0, pass: true, fastFrames: 97 });
    const slow = summarize("engine", [...Array(98).fill(10), 400, 400], 0);
    expect(slow.p95).toBe(10);
    expect(slow.slowPct).toBe(2);
    expect(slow.pass).toBe(false);
  });
});
