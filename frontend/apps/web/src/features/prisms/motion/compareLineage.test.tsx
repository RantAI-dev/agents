import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionCompare } from "./MotionCompare";
import {
  type CompareSide,
  type SideHandle,
  counterpartFrame,
  counterpartSpans,
  createCompareSync,
} from "./compare";
import { provideEngine } from "./engine";
import { declaredRetimes } from "./reviseModel";
import type { MotionScene } from "./scene";
import { compareView } from "./testProposals";
import { reviewFilm, testEngine } from "./testScenes";

// F10: Before and After line up by shot and offset inside the shot. The base film is
// reveal [0, 120), citrus [120, 240), end [240, 360).

beforeAll(() => provideEngine(testEngine()));
afterAll(() => provideEngine({ status: "loading" }));

const base = reviewFilm();
const none = new Set<string>();

/** The base film re-cut: shots in this order with these lengths; an unknown id is a new shot. */
function cut(shots: [id: string, frames: number][]): MotionScene {
  let at = 0;
  const scenes = shots.map(([id, frames]) => {
    const known = base.scenes.find((s) => s.id === id);
    const shot = {
      ...(known ?? { id, name: id, layers: [] }),
      startFrame: at,
      durationFrames: frames,
    };
    at += frames;
    return shot;
  });
  return { ...base, scenes, durationFrames: at };
}

const between = (before: MotionScene, after: MotionScene, retimed = none) => ({
  toAfter: (f: number) => counterpartFrame(before, after, f, retimed),
  toBefore: (f: number) => counterpartFrame(after, before, f, retimed),
});

describe("F10 Before and After compare one moment, not one absolute frame", () => {
  test("positive control: an unchanged cut maps every frame to itself", () => {
    const same = between(
      base,
      cut([
        ["reveal", 120],
        ["citrus", 120],
        ["end", 120],
      ]),
    );
    for (const f of [0, 72, 119, 120, 159, 239, 240, 359]) expect(same.toAfter(f)).toBe(f);
  });

  test("a shot inserted before: later moments move with their shot", () => {
    const after = cut([
      ["intro", 30],
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const m = between(base, after);
    expect(m.toAfter(159)).toBe(189);
    expect(m.toAfter(72)).toBe(102);
    // The new shot has nothing to compare with.
    expect(m.toBefore(10)).toBeNull();
    expect(m.toBefore(189)).toBe(159);
    // Spec §5: [159, 213) on the old cut is [189, 243) on the new one.
    expect(counterpartSpans(base, after, [[159, 213]], none)).toEqual([[189, 243]]);
  });

  test("a reordered shot keeps its offset inside the shot", () => {
    const after = cut([
      ["citrus", 120],
      ["reveal", 120],
      ["end", 120],
    ]);
    const m = between(base, after);
    expect(m.toAfter(159)).toBe(39);
    expect(m.toAfter(60)).toBe(180);
    expect(m.toAfter(250)).toBe(250);
    expect(m.toBefore(39)).toBe(159);
  });

  test("a retimed shot is unmatched unless the proposal declares its new length", () => {
    const after = cut([
      ["reveal", 150],
      ["citrus", 120],
      ["end", 120],
    ]);
    const guessed = between(base, after);
    expect(guessed.toAfter(60)).toBeNull();
    expect(guessed.toBefore(60)).toBeNull();
    // Later shots only moved: they still line up.
    expect(guessed.toAfter(159)).toBe(189);

    const declared = between(base, after, new Set(["reveal"]));
    expect(declared.toAfter(60)).toBe(60);
    expect(declared.toAfter(119)).toBe(119);
    // The added end hold has no Before.
    expect(declared.toBefore(130)).toBeNull();
    expect(declared.toBefore(119)).toBe(119);
  });

  test("a deleted shot has no counterpart; the shots around it still match", () => {
    const after = cut([
      ["reveal", 120],
      ["end", 120],
    ]);
    const m = between(base, after);
    expect(m.toAfter(159)).toBeNull();
    expect(m.toAfter(250)).toBe(130);
    expect(m.toAfter(60)).toBe(60);
    expect(counterpartSpans(base, after, [[100, 260]], none)).toEqual([
      [100, 120],
      [120, 140],
    ]);
  });

  test("a duplicated shot id is uncertain lineage, so it is unmatched", () => {
    const twice = cut([
      ["reveal", 120],
      ["reveal", 120],
      ["end", 120],
    ]);
    expect(counterpartFrame(base, twice, 60, none)).toBeNull();
    expect(counterpartFrame(twice, base, 60, none)).toBeNull();
  });

  test("only a setShotDuration operation declares a shot's new length", () => {
    const operations = [
      { op: "setShotDuration", sceneId: "reveal", durationFrames: 150 },
      { op: "setTransition", sceneId: "citrus" },
      { op: "replaceKeys", layerId: "reveal_can", sceneId: "end" },
    ];
    expect(declaredRetimes({ operations })).toEqual(["reveal"]);
  });

  test("a different frame rate can't be lined up by frame offset", () => {
    expect(counterpartFrame(base, { ...base, fps: 24 }, 60, none)).toBeNull();
  });
});

function fakeSide() {
  const calls: string[] = [];
  const handle: SideHandle = {
    seek: (f) => calls.push(`seek ${f}`),
    play: () => calls.push("play"),
    pause: () => calls.push("pause"),
  };
  return { calls, handle };
}

describe("F10 the comparison follows lineage", () => {
  const after = cut([
    ["intro", 30],
    ["reveal", 120],
    ["citrus", 120],
    ["end", 120],
  ]);
  const counterpart = (frame: number, from: CompareSide) =>
    from === "before"
      ? counterpartFrame(base, after, frame, none)
      : counterpartFrame(after, base, frame, none);

  test("the hidden cut goes to the same moment, never to the same absolute frame", () => {
    const sync = createCompareSync("after", counterpart);
    const b = fakeSide();
    const a = fakeSide();
    sync.register("before", b.handle);
    sync.register("after", a.handle);
    sync.seek(189);
    expect(a.calls.at(-1)).toBe("seek 189");
    expect(b.calls.at(-1)).toBe("seek 159");
    expect(sync.linked).toBe(true);
    expect(sync.swap("before")).toBe(true);
    expect(sync.side).toBe("before");
    expect(sync.frame).toBe(159);
  });

  test("an unmatched moment is never guessed and the toggle refuses it", () => {
    const sync = createCompareSync("after", counterpart);
    const b = fakeSide();
    sync.register("before", b.handle);
    sync.register("after", fakeSide().handle);
    const seeks = b.calls.length;
    sync.seek(10);
    expect(b.calls.slice(seeks).filter((c) => c.startsWith("seek"))).toEqual([]);
    expect(sync.linked).toBe(false);
    expect(sync.swap("before")).toBe(false);
    expect(sync.side).toBe("after");
    expect(sync.frame).toBe(10);
  });

  test("on screen: an unmatched moment says so and the other cut can't be chosen", () => {
    const html = renderToStaticMarkup(
      <MotionCompare
        compare={{
          ...compareView(testEngine().check(JSON.stringify(after))),
          frames: [[0, 30]],
        }}
        title="Sola"
        prismId="p"
        version={2}
      />,
    );
    expect(html).toContain("This moment isn&#x27;t in v2.");
    expect(html).toMatch(/<input[^>]*disabled=""[^>]*value="before"/);
    expect(html).not.toContain("Both cuts stay at the same moment.");
  });
});
