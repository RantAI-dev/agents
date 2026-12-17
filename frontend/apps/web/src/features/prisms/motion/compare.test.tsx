import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionCompare } from "./MotionCompare";
import { MotionPreview } from "./MotionPreview";
import {
  LEAD_FRAMES,
  type SideHandle,
  changeRange,
  changedOutlines,
  compareEscapeDecision,
  createCompareSync,
  firstChanged,
  inFrames,
} from "./compare";
import { provideEngine } from "./engine";
import { compareView, proposalOf, proposalRoute } from "./testProposals";
import { placedRoot, reviewFilm, reviewHarness, testEngine, versionOf } from "./testScenes";

const engine = testEngine();
beforeAll(() => provideEngine(engine));
afterAll(() => provideEngine({ status: "loading" }));

function fakeSide() {
  const calls: string[] = [];
  const handle: SideHandle = {
    seek: (f) => calls.push(`seek ${f}`),
    play: (r) => calls.push(r ? `play ${r.start}-${r.endExclusive}` : "play"),
    pause: () => calls.push("pause"),
  };
  return { calls, handle };
}

describe("M07 Before and After stay on one frame", () => {
  test("a seek moves both cuts; a swap keeps the frame; only the visible cut plays", () => {
    const sync = createCompareSync("after", (f) => f);
    const before = fakeSide();
    const after = fakeSide();
    sync.register("before", before.handle);
    sync.register("after", after.handle);
    sync.seek(42);
    expect(before.calls.at(-1)).toBe("seek 42");
    expect(after.calls.at(-1)).toBe("seek 42");
    sync.report("after", { frame: 42, playing: false, ready: true, exact: true, pending: false });

    sync.play(null);
    expect(after.calls.at(-1)).toBe("play");
    expect(before.calls).not.toContain("play");

    // The visible side stops at 57: the hidden cut is brought to the same frame.
    sync.report("after", { frame: 50, playing: true, ready: true });
    sync.report("after", { frame: 57, playing: false, ready: true });
    expect(before.calls.at(-1)).toBe("seek 57");
    expect(sync.frame).toBe(57);

    sync.swap("before");
    expect(sync.side).toBe("before");
    expect(before.calls.at(-1)).toBe("seek 57");
    expect(after.calls.at(-1)).toBe("seek 57");
  });

  test("the hidden cut's reports never move the shared frame", () => {
    const sync = createCompareSync("after", (f) => f);
    sync.seek(10);
    sync.report("before", { frame: 99, playing: false, ready: true });
    expect(sync.frame).toBe(10);
  });

  test("N06 stale reports never overwrite a pending seek and live playback still advances", () => {
    const sync = createCompareSync("after", (f) => f);
    const after = fakeSide();
    sync.seek(159);
    sync.report("after", { frame: 0, playing: false, ready: false });
    sync.register("after", after.handle);
    expect(after.calls).toEqual(["seek 159"]);
    // A stale ready frame and a non-exact pending frame cannot settle the requested 159.
    sync.report("after", {
      frame: 20,
      playing: false,
      ready: true,
      exact: true,
      pending: false,
    });
    expect(sync.frame).toBe(159);
    sync.seek(159);
    sync.report("after", {
      frame: 159,
      playing: false,
      ready: true,
      exact: false,
      pending: false,
    });
    expect(sync.frame).toBe(159);
    sync.report("after", {
      frame: 159,
      playing: false,
      ready: true,
      exact: true,
      pending: true,
    });
    expect(sync.frame).toBe(159);
    // Positive control: the first exact visible paint settles it at the requested changed frame.
    sync.report("after", {
      frame: 159,
      playing: false,
      ready: true,
      exact: true,
      pending: false,
    });
    expect(sync.frame).toBe(159);
    // Live playback keeps updating once the pending seek has landed.
    sync.play(null);
    sync.report("after", {
      frame: 160,
      playing: true,
      ready: true,
      exact: false,
      pending: true,
    });
    sync.report("after", {
      frame: 161,
      playing: true,
      ready: true,
      exact: false,
      pending: true,
    });
    expect(sync.frame).toBe(161);
  });

  test("Play change spans every affected frame with a short lead on each side", () => {
    expect(
      changeRange(
        [
          [30, 90],
          [200, 210],
        ],
        360,
      ),
    ).toEqual({ start: 30 - LEAD_FRAMES, endExclusive: 210 + LEAD_FRAMES });
    expect(changeRange([[0, 360]], 360)).toEqual({ start: 0, endExclusive: 360 });
    expect(changeRange([], 360)).toBeNull();
    expect(
      firstChanged([
        [200, 210],
        [30, 90],
      ]),
    ).toBe(30);
    expect(inFrames([[30, 90]], 89)).toBe(true);
    expect(inFrames([[30, 90]], 90)).toBe(false);
  });

  test("changed layers are outlined from the engine's own bounds", () => {
    const geometry = engine.geometryOf(reviewFilm());
    try {
      const [outline] = changedOutlines(geometry, 40, ["reveal_headline", "missing"]);
      expect(outline?.layerId).toBe("reveal_headline");
      expect(outline?.points.split(" ")).toHaveLength(4);
      expect(changedOutlines(geometry, 200, ["reveal_headline"])).toEqual([]);
      expect(changedOutlines(null, 40, ["reveal_headline"])).toEqual([]);
    } finally {
      geometry.dispose();
    }
  });
});

describe("M07 the comparison on screen", () => {
  test("two engine canvases, the change marked on the scrubber, outlined and named", () => {
    const html = renderToStaticMarkup(
      <MotionCompare compare={compareView()} title="Sola" prismId="p" version={2} />,
    );
    expect(html).toContain("Before · v2");
    expect(html).toContain("After · v3");
    expect(html.match(/<canvas/g)).toHaveLength(2);
    expect(html).toContain("mc-layer--hidden");
    expect(html).toContain('class="mc-band"');
    expect(html).toContain("left:8.333");
    expect(html).toContain("Play change");
    expect(html).toContain('aria-label="Frame"');
    expect(html).toContain('aria-label="Previous frame"');
  });

  test("a candidate the engine refuses can't be shown as After", () => {
    const html = renderToStaticMarkup(
      <MotionCompare
        compare={compareView({ ok: false, code: "invalid_color", path: "background" })}
        title="Sola"
        prismId="p"
        version={2}
      />,
    );
    expect(html.match(/<canvas/g)).toHaveLength(1);
    expect(html).toMatch(/<input[^>]*disabled=""[^>]*value="after"/);
    expect(html).toMatch(
      /<input[^>]*checked=""[^>]*value="before"|<input[^>]*value="before"[^>]*checked=""/,
    );
    expect(html).not.toContain("mc-layer--hidden");
    expect(html).toContain("The preview can&#x27;t play");
    expect(html).toContain("invalid_color");
  });

  test("escape_leaves_compare_without_destroying_work", async () => {
    // Nested picker consumes Escape; only a second, unhandled Escape leaves the comparison.
    expect(compareEscapeDecision({ defaultPrevented: false, nestedPicker: true })).toBe("ignore");
    expect(compareEscapeDecision({ defaultPrevented: true, nestedPicker: false })).toBe("ignore");
    expect(compareEscapeDecision({ defaultPrevented: false, nestedPicker: false })).toBe("leave");

    const h = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: proposalRoute({ polls: [proposalOf("ready")] }),
    });
    h.state.comments = [placedRoot("r1", "Say it warmer", { version: 2 })];
    const off = h.store.attach();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    await h.tick();
    off();
    const body = JSON.stringify(reviewFilm());
    const saved = versionOf(2);
    const before = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        review={h.snap()}
        motionIdentity={saved.motionIdentity}
        contentSha256={saved.contentSha256}
      />,
    );
    expect(before).toContain("compare v2 with the preview");

    const proposal = h.snap().revise.proposal;
    h.snap().revise.leaveCompare();
    expect(h.snap().revise.comparing).toBe(false);
    expect(h.snap().revise.stage).toBe("ready");
    expect(h.snap().revise.proposal).toBe(proposal);
    expect(h.snap().revise.compare).not.toBeNull();
    expect(h.state.comments).toHaveLength(1);
    expect(h.seen.filter((r) => r.method === "POST" || r.method === "DELETE")).toHaveLength(1);
    const left = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        review={h.snap()}
        motionIdentity={saved.motionIdentity}
        contentSha256={saved.contentSha256}
      />,
    );
    expect(left).not.toContain("compare v2 with the preview");
    expect(left).toContain("Sola player");

    h.snap().revise.showCompare();
    expect(h.snap().revise.comparing).toBe(true);
    const reopened = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        review={h.snap()}
        motionIdentity={saved.motionIdentity}
        contentSha256={saved.contentSha256}
      />,
    );
    expect(reopened).toContain("compare v2 with the preview");
  });

  test("a ready proposal replaces the player with the comparison on its base version", async () => {
    const h = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: proposalRoute({ polls: [proposalOf("ready")] }),
    });
    h.state.comments = [placedRoot("r1", "Say it warmer", { version: 2 })];
    const off = h.store.attach();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    await h.tick();
    off();
    const body = JSON.stringify(reviewFilm());
    const html = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        review={h.snap()}
        motionIdentity={versionOf(2).motionIdentity}
        contentSha256={versionOf(2).contentSha256}
      />,
    );
    expect(html).toContain("After · v3");
    expect(html).toContain("compare v2 with the preview");

    // Another version on screen never shows this preview.
    h.state.version = 1;
    const other = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={1}
        review={h.snap()}
        motionIdentity={versionOf(1).motionIdentity}
        contentSha256={versionOf(1).contentSha256}
      />,
    );
    expect(other).not.toContain("After · v3");
  });
});
