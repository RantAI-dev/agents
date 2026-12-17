import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionCompare } from "./MotionCompare";
import {
  type CompareSide,
  type LineageRecordInput,
  type SideHandle,
  createCompareSync,
  createLineageMaps,
  readVersionLineage,
  savedLineageMaps,
} from "./compare";
import { provideEngine } from "./engine";
import type { MotionScene } from "./scene";
import { compareView } from "./testProposals";
import { reviewFilm, testEngine } from "./testScenes";

// F10/N06: Before and After line up only through explicit server lineage. The base film is
// reveal [0, 120), citrus [120, 240), end [240, 360).

beforeAll(() => provideEngine(testEngine()));
afterAll(() => provideEngine({ status: "loading" }));

const base = reviewFilm();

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

const span = (scene: MotionScene, id: string): [number, number] | null => {
  const shot = scene.scenes.find((s) => s.id === id);
  return shot ? [shot.startFrame, shot.startFrame + shot.durationFrames] : null;
};

function serverLineage(
  before: MotionScene,
  after: MotionScene,
  opts: { declared?: readonly string[]; from?: number; to?: number } = {},
) {
  const declared = new Set(opts.declared ?? []);
  const shots = [];
  const tombstones = [];
  for (const shot of before.scenes) {
    const old = span(before, shot.id);
    if (!old) continue;
    const next = span(after, shot.id);
    if (!next) {
      tombstones.push({ shotId: shot.id, old });
      continue;
    }
    const retimed = old[1] - old[0] !== next[1] - next[0];
    shots.push({
      shotId: shot.id,
      old,
      new: next,
      retimed,
      retimedBySetShotDuration: retimed && declared.has(shot.id),
    });
  }
  return {
    schema: 1,
    fromVersion: opts.from ?? 1,
    toVersion: opts.to ?? 2,
    shots,
    tombstones,
  };
}

const mapsFor = (before: MotionScene, after: MotionScene, lineage: unknown, from = 1, to = 2) =>
  createLineageMaps(from, to, [
    { fromVersion: from, toVersion: to, fromScene: before, toScene: after, lineage },
  ]);

const between = (before: MotionScene, after: MotionScene, declared: readonly string[] = []) => {
  const maps = mapsFor(before, after, serverLineage(before, after, { declared }));
  if (!maps) throw new Error("valid lineage did not map");
  return {
    toAfter: (f: number) => maps.toAfter(f),
    toBefore: (f: number) => maps.toBefore(f),
    maps,
  };
};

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

describe("N06 compare_requires_server_lineage", () => {
  test("missing, malformed, non-adjacent and inconsistent records never link", () => {
    const after = cut([
      ["intro", 30],
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const good = serverLineage(base, after);
    expect(mapsFor(base, after, good)).not.toBeNull();
    const rejects: unknown[] = [
      null,
      {},
      { ...good, schema: 2 },
      { ...good, fromVersion: 2, toVersion: 2 },
      { ...good, toVersion: 9 },
      { ...good, extra: true },
      { ...good, shots: [{ ...good.shots[0], old: [1, 121] }] },
      { ...good, shots: [{ ...good.shots[0], new: [0, 121] }] },
      {
        ...good,
        shots: [{ ...good.shots[0], retimed: true }, ...good.shots.slice(1)],
      },
      {
        ...good,
        shots: [
          { ...good.shots[0], retimed: false, retimedBySetShotDuration: true },
          ...good.shots.slice(1),
        ],
      },
      {
        ...good,
        shots: [good.shots[0], good.shots[0]],
      },
      { ...good, tombstones: [{ shotId: "reveal", old: [0, 120] }] },
      {
        ...good,
        tombstones: [{ shotId: "missing", old: [0, 120] }],
      },
    ];
    for (const bad of rejects) {
      expect(mapsFor(base, after, bad)).toBeNull();
    }
    // A missing map for a continuing shot disables only that shot; the others still link.
    const missingReveal = {
      ...good,
      shots: good.shots.filter((s) => s.shotId !== "reveal"),
    };
    const partial = mapsFor(base, after, missingReveal);
    expect(partial?.toAfter(72)).toBeNull();
    expect(partial?.toAfter(159)).toBe(189);
    // An undeclared retime disables its own shot only.
    const retimed = cut([
      ["reveal", 150],
      ["citrus", 120],
      ["end", 120],
    ]);
    const undeclared = mapsFor(base, retimed, serverLineage(base, retimed));
    expect(undeclared?.toAfter(60)).toBeNull();
    expect(undeclared?.toAfter(159)).toBe(189);
  });

  test("persisted versions use each saved transition's lineage and keep tombstones deleted", () => {
    const v1 = base;
    const v2 = cut([
      ["reveal", 120],
      ["end", 120],
    ]);
    const v3 = cut([
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const versions = [
      { version: 1, bodyContent: JSON.stringify(v1), lineage: null },
      {
        version: 2,
        bodyContent: JSON.stringify(v2),
        lineage: serverLineage(v1, v2, { from: 1, to: 2 }),
      },
      {
        version: 3,
        bodyContent: JSON.stringify(v3),
        lineage: serverLineage(v2, v3, { from: 2, to: 3 }),
      },
    ];
    const maps = savedLineageMaps(versions, 1, 3);
    expect(maps).not.toBeNull();
    // Recreating the same id after its tombstone is a new identity, never linked.
    expect(maps?.toAfter(159)).toBeNull();
    expect(maps?.toBefore(159)).toBeNull();
    expect(maps?.toAfter(60)).toBe(60);
    expect(maps?.toAfter(250)).toBe(250);
    // Without a persisted record for one edge the chain cannot link at all.
    const missing = versions.map((v) => (v.version === 3 ? { ...v, lineage: null } : v));
    expect(savedLineageMaps(missing, 1, 3)).toBeNull();
  });

  test("valid server lineage drives both directions, bands and the Play change on screen", () => {
    const after = cut([
      ["intro", 30],
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const compare = {
      ...compareView(testEngine().check(JSON.stringify(after))),
      frames: [[159, 213]] as [number, number][],
      lineage: serverLineage(base, after, { from: 2, to: 3 }),
    };
    expect(compare.lineage).toBeTruthy();
    const html = renderToStaticMarkup(
      <MotionCompare compare={compare} title="Sola" prismId="p" version={2} />,
    );
    expect(html).toContain("After · v3");
    expect(html).toContain("Play change");
    // The changed band on the visible After is [159, 213) of 390; Before's mapped band is
    // [129, 183) of 360 in the opposite direction.
    expect(html).toContain("left:40.769");
    const maps = createLineageMaps(2, 3, [
      {
        fromVersion: 2,
        toVersion: 3,
        fromScene: base,
        toScene: after,
        lineage: compare.lineage,
      },
    ]);
    expect(maps?.toBeforeSpans([[159, 213]])).toEqual([[129, 183]]);

    // Missing lineage never falls back to shot/offset heuristics: the cuts cannot be swapped.
    const noLineage = renderToStaticMarkup(
      <MotionCompare
        compare={{ ...compare, lineage: null }}
        title="Sola"
        prismId="p"
        version={2}
      />,
    );
    expect(noLineage).toMatch(/<input[^>]*disabled=""[^>]*value="before"/);
    expect(noLineage).not.toContain("Both cuts stay at the same moment.");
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
