import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionPlayer } from "./MotionPlayer";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { type AdapterEvent, createInProcessAdapter } from "./adapter";
import { keyAction, reviewKeyAction, stepFrame } from "./playback";
import { memoryStorage, reviewFilm, reviewHarness } from "./testScenes";

const film = reviewFilm();
const css = readFileSync(new URL("./motionReview.css", import.meta.url), "utf8");

/** A keyboard-only reviewer: keys go through the player's own key maps, nothing is clicked. */
function keyboard(h: ReturnType<typeof reviewHarness>) {
  let frame = 0;
  const at = () => ({ version: 1, buildKey: "p:1", frame });
  h.snap().bindFreeze(at);
  const press = (key: string, shift = false, onFilm = false) => {
    const review = h.snap();
    const draftOpen = review.draft !== null && !review.dismissed;
    const action = reviewKeyAction(key, { onFilm, draftOpen });
    if (action === "escape") return review.onEscape();
    if (action === "compose") return review.compose(at());
    if (action) return review.mark(action, frame);
    const move = keyAction(key, shift);
    if (move?.kind === "step") {
      frame = stepFrame(frame, move.delta * (move.seconds ? film.fps : 1), film.durationFrames);
    } else if (move?.kind === "edge") frame = move.end ? film.durationFrames - 1 : 0;
    return true;
  };
  return { press, frame: () => frame };
}

describe("M13 keyboard-only review", () => {
  test("seek, comment on a layer chosen by name, keep the draft, post, reply and resolve", async () => {
    const storage = memoryStorage();
    const h = reviewHarness({ storage });
    const k = keyboard(h);
    k.press("ArrowRight", true);
    k.press("ArrowRight", true);
    for (let i = 0; i < 12; i++) k.press("ArrowRight");
    expect(k.frame()).toBe(72);

    k.press("Enter", false, true);
    let review = h.snap();
    expect(review.draft?.range.reference).toBe(72);
    // The frame alone is the default; a layer is chosen by its name and pinned at its centre.
    expect(review.draft?.choiceId).toBe("frame");
    const label = review.draft?.choices.find((c) => c.label === "Can label");
    if (!label) throw new Error("no label choice");
    review.edit({ choiceId: label.id, text: "Keep the can upright." });

    // Escape never discards words: the draft closes and waits, here and in storage.
    k.press("Escape");
    review = h.snap();
    expect(review.dismissed).toBe(true);
    expect(review.draft?.text).toBe("Keep the can upright.");
    expect([...storage.data.values()].join()).toContain("Keep the can upright.");

    // C again brings the same draft back rather than starting another.
    k.press("c");
    review = h.snap();
    expect(review.dismissed).toBe(false);
    expect(review.draft?.text).toBe("Keep the can upright.");
    await review.post();
    const root = h.state.comments[0];
    expect(root?.anchor).toMatchObject({
      startFrame: 72,
      target: { type: "layer", layerId: "reveal_label", local: [0.5, 0.5] },
    });
    if (!root) throw new Error("no root");

    // From the thread: go to its frame, reply, resolve.
    k.press("Home");
    h.snap().select(root.id);
    expect(h.snap().command).toMatchObject({ kind: "seek", frame: 72, version: 1 });
    h.snap().openReply(root.id);
    h.snap().editReply(root.id, "Done in the next cut.");
    await h.snap().postReply(root.id);
    expect(h.state.comments.filter((c) => c.parentId === root.id)).toHaveLength(1);
    await h.snap().setStatusOf(root.id, "resolved");
    expect(h.state.comments.find((c) => c.id === root.id)?.status).toBe("resolved");
  });

  test("Escape leaves a range loop first, and closes an empty composer", () => {
    const h = reviewHarness();
    const k = keyboard(h);
    k.press("c");
    expect(h.snap().draft).not.toBeNull();
    k.press("Escape");
    expect(h.snap().draft).toBeNull();
    h.state.comments = [
      {
        id: "r1",
        prismId: "p",
        version: 1,
        anchorKind: "motion",
        anchor: {
          schema: 1,
          sceneId: "citrus",
          startFrame: 159,
          endFrameExclusive: 213,
          referenceFrame: 159,
          sceneOffsetFrames: 39,
          fps: 30,
          target: { type: "frame" },
        },
        body: "Slow this slice",
        authorLabel: "Jon Bell",
        status: "open",
        createdAt: "2026-12-16T09:00:00.000Z",
        revision: 0,
      },
    ];
    h.snap().playRange("r1");
    expect(h.snap().loopRange).toEqual({ start: 159, endExclusive: 213 });
    k.press("Escape");
    expect(h.snap().loopRange).toBeNull();
    expect(h.snap().command).toMatchObject({ kind: "stop" });
  });

  test("I and O work only while composing and never leave out the pinned frame", () => {
    const h = reviewHarness();
    const k = keyboard(h);
    expect(reviewKeyAction("i", { onFilm: false, draftOpen: false })).toBeNull();
    for (let i = 0; i < 100; i++) k.press("ArrowRight");
    k.press("c");
    for (let i = 0; i < 10; i++) k.press("ArrowLeft");
    k.press("i");
    for (let i = 0; i < 25; i++) k.press("ArrowRight");
    k.press("o");
    expect(h.snap().draft?.range).toEqual({ start: 90, endExclusive: 116, reference: 100 });
  });
});

describe("M13 names, states and layout", () => {
  function seeded() {
    const h = reviewHarness();
    h.snap().bindFreeze(() => ({ version: 1, buildKey: "p:1", frame: 72 }));
    return h;
  }

  test("the player names the film, its pins and markers, and starts paused", async () => {
    const h = seeded();
    h.snap().compose();
    h.snap().edit({ choiceId: "layer:reveal_label", text: "Upright" });
    await h.snap().post();
    const html = renderToStaticMarkup(
      <MotionPlayer scene={film} title="Sola" buildKey="p:1" version={1} review={h.snap()} />,
    );
    expect(html).toContain(
      'aria-label="Pause to comment on an object, or press Enter to choose a layer"',
    );
    expect(html).toContain('role="button"');
    expect(html).toContain('aria-label="Show comment pins" aria-pressed="true"');
    expect(html).toContain('aria-label="Comment 1 at 0:02.40, Can label: Upright"');
    expect(html).toContain('aria-label="Play"');
    expect(html).not.toContain("autoplay");
  });

  test("the review column names every control and shows replies on request", async () => {
    const h = seeded();
    h.snap().compose();
    h.snap().edit({ text: "Bigger can" });
    await h.snap().post();
    const root = h.state.comments[0];
    if (!root) throw new Error("no root");
    h.snap().editReply(root.id, "Sure");
    h.snap().openReply(root.id);
    await h.snap().postReply(root.id);
    // Posting shows the conversation it joined.
    const html = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    for (const name of [
      'aria-label="Film version"',
      'aria-label="Download review JSON"',
      'aria-label="Go to 0:02.40"',
      'aria-label="Comment by Maya Chen at 0:02.40"',
      'aria-label="Replies to Maya Chen"',
    ]) {
      expect(html).toContain(name);
    }
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain("Hide replies");
    expect(html).toContain(">Resolve<");
    expect(html).toContain("Whole frame · Reveal");
    h.snap().toggleReplies(root.id);
    const folded = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    expect(folded).toContain('aria-expanded="false">1 reply<');
    expect(folded).not.toContain("Replies to");
  });

  test("empty and earlier-version states say what to do", () => {
    const h = reviewHarness();
    const html = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    expect(html).toContain("No open comments. Click the film to start a thread.");
    expect(
      renderToStaticMarkup(<MotionReviewPanel review={h.snap()} filter="resolved" title="S" />),
    ).toContain("No resolved comments yet.");
  });

  test("the film never starts on its own", async () => {
    const events: AdapterEvent[] = [];
    const adapter = createInProcessAdapter({
      paint: () => undefined,
      prepare: () => Promise.resolve(),
      now: () => 0,
      requestFrame: () => 0,
      cancelFrame: () => undefined,
    });
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
    await Promise.resolve();
    await Promise.resolve();
    expect(events.map((e) => e.type)).toEqual(["ready", "presented"]);
    expect(events.some((e) => e.type === "playback")).toBe(false);
  });

  test("touch targets reach 44 CSS px, motion can be reduced, phones review below the film", () => {
    // Pin 30 px + 2 × 7 px; marker 22 px + 2 × 11 px; handle 22 px tall + 2 × 11 px.
    expect(css).toMatch(/\.mr-pin \{[^}]*width: 30px;/);
    expect(css).toMatch(/\.mr-pin::before \{[^}]*inset: -7px;/);
    expect(css).toMatch(/\.mr-tick \{[^}]*width: 22px;/);
    expect(css).toMatch(/\.mr-tick::before \{[^}]*inset: -11px;/);
    expect(css).toMatch(/\.mr-handle::before \{[^}]*inset: -11px -17px;/);
    expect(css).toMatch(/\.mr-group__item \{[^}]*min-height: 44px;/);
    expect(css).toMatch(/prefers-reduced-motion: reduce\) \{\s*\.mr-pin \{\s*transition: none;/);
    expect(css).toMatch(
      /max-width: 780px\) \{\s*\.pc-stage-wrap--motion \{\s*flex-direction: column;/,
    );
  });
});
