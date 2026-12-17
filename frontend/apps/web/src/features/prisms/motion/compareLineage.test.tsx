import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionCompare } from "./MotionCompare";
import { MotionSavedCompare } from "./MotionSavedCompare";
import {
  type CompareSide,
  type LineageRecordInput,
  type SideHandle,
  createCompareSync,
  createLineageMaps,
  parseSavedScene,
  readVersionLineage,
  savedCompareAt,
  savedLineageMaps,
} from "./compare";
import { provideEngine } from "./engine";
import type { MotionScene } from "./scene";
import { compareView } from "./testProposals";
import { reviewFilm, testEngine, versionOf } from "./testScenes";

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
    // An incomplete map (a continuing shot omitted) never links any moment.
    const missingReveal = {
      ...good,
      shots: good.shots.filter((s) => s.shotId !== "reveal"),
    };
    expect(readVersionLineage(missingReveal, 1, 2, base, after)).toBeNull();
    expect(mapsFor(base, after, missingReveal)).toBeNull();
    // An undeclared retime disables its own shot only, while all shots stay accounted for.
    const retimed = cut([
      ["reveal", 150],
      ["citrus", 120],
      ["end", 120],
    ]);
    const undeclared = mapsFor(base, retimed, serverLineage(base, retimed));
    expect(undeclared).not.toBeNull();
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

  test("incomplete maps, missing tombstones, duplicate versions and malformed scenes reject", () => {
    const same = cut([
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const incomplete = serverLineage(same, same, { from: 1, to: 2 });
    incomplete.shots.pop();
    expect(readVersionLineage(incomplete, 1, 2, reviewFilm(), reviewFilm())).toBeNull();

    const deleted = cut([
      ["reveal", 120],
      ["end", 120],
    ]);
    const withTombstone = serverLineage(base, deleted, { from: 1, to: 2 });
    expect(withTombstone.tombstones).toHaveLength(1);
    const noTombstone = { ...withTombstone, tombstones: [] };
    expect(readVersionLineage(noTombstone, 1, 2, base, deleted)).toBeNull();

    const v1 = base;
    const v2 = cut([
      ["intro", 30],
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const records = [
      { version: 1, bodyContent: JSON.stringify(v1), lineage: null },
      {
        version: 2,
        bodyContent: JSON.stringify(v2),
        lineage: serverLineage(v1, v2, { from: 1, to: 2 }),
      },
    ];
    expect(savedLineageMaps(records, 1, 2)).not.toBeNull();
    // Duplicate version rows, malformed saved scenes and a missing tombstone all fail closed.
    expect(savedLineageMaps([...records, records[1] as (typeof records)[number]], 1, 2)).toBeNull();
    expect(
      savedLineageMaps(
        records.map((r) => (r.version === 2 ? { ...r, bodyContent: "{not json" } : r)),
        1,
        2,
      ),
    ).toBeNull();
    expect(parseSavedScene(JSON.stringify({ ...v1, durationFrames: 361 }))).toBeNull();
    expect(
      parseSavedScene(
        JSON.stringify({
          ...v1,
          scenes: [{ ...v1.scenes[0], startFrame: 1 }, ...v1.scenes.slice(1)],
        }),
      ),
    ).toBeNull();
    expect(
      parseSavedScene(JSON.stringify({ ...v1, scenes: [v1.scenes[0], v1.scenes[0]] })),
    ).toBeNull();
    const [s0, s1, s2] = v1.scenes;
    if (!s0 || !s1 || !s2) throw new Error("expected three shots");
    expect(
      parseSavedScene(
        JSON.stringify({
          ...v1,
          scenes: [s0, { ...s0, startFrame: s0.durationFrames }, s2],
        }),
      ),
    ).toBeNull();
    // Exact interval mismatches and tombstones for shots still present reject even when every shot
    // is otherwise accounted for.
    const good = serverLineage(v1, v2, { from: 1, to: 2 });
    const badOld = {
      ...good,
      shots: good.shots.map((sh, i) =>
        i === 0 ? { ...sh, old: [1, 121] as [number, number] } : sh,
      ),
    };
    expect(readVersionLineage(badOld, 1, 2, v1, v2)).toBeNull();
    const badNew = {
      ...good,
      shots: good.shots.map((sh, i) =>
        i === 0 ? { ...sh, new: [0, 121] as [number, number] } : sh,
      ),
    };
    expect(readVersionLineage(badNew, 1, 2, v1, v2)).toBeNull();
    const aliveWithTombstone = {
      ...good,
      shots: good.shots.filter((sh) => sh.shotId !== "reveal"),
      tombstones: [{ shotId: "reveal", old: [0, 120] as [number, number] }],
    };
    expect(readVersionLineage(aliveWithTombstone, 1, 2, v1, v2)).toBeNull();
    const missingEdge = [
      records[0],
      records[1]?.version === 2 ? { ...records[1], version: 3 } : records[1],
    ];
    expect(savedLineageMaps(missingEdge as typeof records, 1, 3)).toBeNull();
  });

  test("saved-cut compare follows the selected version and its persisted lineage", () => {
    const v1 = base;
    const v2 = cut([
      ["reveal", 120],
      ["citrus", 120],
      ["end", 120],
    ]);
    const v3 = cut([
      ["intro", 30],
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
    // The selected position chooses its transition: v2 compares v1->v2, v3 compares v2->v3.
    const at2 = savedCompareAt(versions, 2);
    expect(at2).toMatchObject({ baseVersion: 1, nextVersion: 2 });
    expect(at2?.maps?.toAfter(159)).toBe(159);
    const at3 = savedCompareAt(versions, 3);
    expect(at3).toMatchObject({ baseVersion: 2, nextVersion: 3 });
    expect(at3?.maps?.toAfter(159)).toBe(189);
    expect(at3?.maps?.toBefore(189)).toBe(159);
    expect(savedCompareAt(versions, 1)).toBeNull();
    const broken = versions.map((v) =>
      v.version === 3 ? { ...v, bodyContent: '{"schema":1}' } : v,
    );
    expect(savedCompareAt(broken, 3)).toBeNull();

    // On screen the selected saved position renders its own before/after pair from real records.
    const records = versions.map((v) => ({
      ...versionOf(v.version, v.version === 1 ? v1 : v.version === 2 ? v2 : v3),
      lineage: v.lineage,
    }));
    const atTwo = renderToStaticMarkup(
      <MotionSavedCompare prismId="p" title="Sola" versions={records} selectedVersion={2} />,
    );
    // Duplicate saved versions are rejected rather than choosing one silently.
    expect(savedCompareAt([...versions, versions[1] as (typeof versions)[number]], 3)).toBeNull();
    expect(atTwo).toContain("Before · v1");
    expect(atTwo).toContain("After · v2");
    expect(atTwo).not.toContain("After · v3");
    const atThree = renderToStaticMarkup(
      <MotionSavedCompare prismId="p" title="Sola" versions={records} selectedVersion={3} />,
    );
    expect(atThree).toContain("Before · v2");
    expect(atThree).toContain("After · v3");
    const unlinked = renderToStaticMarkup(
      <MotionSavedCompare
        prismId="p"
        title="Sola"
        versions={records.map((r) => (r.version === 3 ? { ...r, lineage: null } : r))}
        selectedVersion={3}
      />,
    );
    expect(unlinked).toContain("After · v3");
    expect(unlinked).not.toContain("Both cuts stay at the same moment.");
    const missing = renderToStaticMarkup(
      <MotionSavedCompare
        prismId="p"
        title="Sola"
        versions={records.map((r) => (r.version === 3 ? { ...r, bodyContent: '{"schema":1}' } : r))}
        selectedVersion={3}
      />,
    );
    expect(missing).toContain("no validated lineage");
    expect(missing).not.toContain("<canvas");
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
