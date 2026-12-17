import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionCompare } from "./MotionCompare";
import { MotionSavedCompare } from "./MotionSavedCompare";
import {
  type CompareSide,
  type SideHandle,
  createCompareSync,
  createLineageMaps,
  parseSavedScene,
  readVersionLineage,
  savedCompareAt,
  savedLineageMaps,
} from "./compare";
import { provideEngine } from "./engine";
import { base, between, cut, mapsFor, serverLineage } from "./lineageFixtures";
import type { MotionScene } from "./scene";
import { compareView } from "./testProposals";
import { reviewFilm, testEngine, versionOf } from "./testScenes";

// F10/N06: Before and After line up only through explicit server lineage. The base film is
// reveal [0, 120), citrus [120, 240), end [240, 360).

beforeAll(() => provideEngine(testEngine()));
afterAll(() => provideEngine({ status: "loading" }));

describe("F10 Before and After compare one moment through server lineage", () => {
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
    expect(m.maps.toAfterSpans([[159, 213]])).toEqual([[189, 243]]);
    expect(m.maps.toBeforeSpans([[189, 243]])).toEqual([[159, 213]]);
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

  test("a retimed shot is unmatched unless the server declares setShotDuration", () => {
    const after = cut([
      ["reveal", 150],
      ["citrus", 120],
      ["end", 120],
    ]);
    const guessed = between(base, after);
    expect(guessed.toAfter(60)).toBeNull();
    expect(guessed.toBefore(60)).toBeNull();
    // Later shots only moved: their server maps still line up.
    expect(guessed.toAfter(159)).toBe(189);

    const declared = between(base, after, ["reveal"]);
    // A declared hold preserves the local offset.
    expect(declared.toAfter(60)).toBe(60);
    expect(declared.toAfter(119)).toBe(119);
    // The added end hold has no Before.
    expect(declared.toBefore(130)).toBeNull();
    expect(declared.toBefore(119)).toBe(119);
  });

  test("a deleted shot tombstone has no counterpart; the shots around it still match", () => {
    const after = cut([
      ["reveal", 120],
      ["end", 120],
    ]);
    const m = between(base, after);
    expect(m.toAfter(159)).toBeNull();
    expect(m.toAfter(250)).toBe(130);
    expect(m.toAfter(60)).toBe(60);
    expect(m.maps.toAfterSpans([[100, 260]])).toEqual([
      [100, 120],
      [120, 140],
    ]);
    // A tombstone whose stored interval disagrees with the source cut is inconsistent.
    const lineage = serverLineage(base, after);
    const badTombstone = {
      ...lineage,
      tombstones: lineage.tombstones.map((t) => ({ ...t, old: [1, 241] })),
    };
    expect(mapsFor(base, after, badTombstone)).toBeNull();
  });

  test("a duplicated shot id is uncertain lineage, so no map is accepted", () => {
    const twice = cut([
      ["reveal", 120],
      ["reveal", 120],
      ["end", 120],
    ]);
    expect(readVersionLineage(serverLineage(base, twice), 1, 2, base, twice)).toBeNull();
    expect(mapsFor(base, twice, serverLineage(base, twice))).toBeNull();
  });

  test("a different frame rate can't be lined up by frame offset", () => {
    const faster = { ...base, fps: 24 };
    expect(mapsFor(base, faster, serverLineage(base, faster))).toBeNull();
  });

  test("a clipped interval has no counterpart past the new shot end", () => {
    const trimmed = cut([
      ["reveal", 90],
      ["citrus", 120],
      ["end", 120],
    ]);
    const maps = mapsFor(base, trimmed, serverLineage(base, trimmed, { declared: ["reveal"] }));
    if (!maps) throw new Error("declared trim should map");
    expect(maps.toAfter(89)).toBe(89);
    expect(maps.toAfter(90)).toBeNull();
    expect(maps.toAfter(100)).toBeNull();
    expect(maps.toAfter(119)).toBeNull();
    expect(maps.toBefore(95)).toBe(125);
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

describe("F10 the comparison follows validated lineage", () => {
  const after = cut([
    ["intro", 30],
    ["reveal", 120],
    ["citrus", 120],
    ["end", 120],
  ]);
  const maps = mapsFor(base, after, serverLineage(base, after));
  if (!maps) throw new Error("valid lineage did not map");
  const counterpart = (frame: number, from: CompareSide) =>
    from === "before" ? maps.toAfter(frame) : maps.toBefore(frame);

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
          lineage: serverLineage(base, after, { from: 2, to: 3 }),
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
