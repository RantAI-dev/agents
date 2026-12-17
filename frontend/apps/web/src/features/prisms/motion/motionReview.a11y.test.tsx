import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { type FocusTarget, focusAfterClose } from "../focusReturn";
import { MotionCompare } from "./MotionCompare";
import { MotionPlayer } from "./MotionPlayer";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { MotionRevisePanel } from "./MotionRevisePanel";
import { type AdapterEvent, type AdapterHost, createMotionAdapter } from "./adapter";
import { type CompareSide, createCompareSync } from "./compare";
import { keyAction, reviewKeyAction, stepFrame } from "./playback";
import { ALL_ON, resetMotionSwitches } from "./switches";
import { compareView, proposalOf, proposalRoute } from "./testProposals";
import { memoryStorage, placedRoot, reviewFilm, reviewHarness, versionOf } from "./testScenes";

const film = reviewFilm();
const css = readFileSync(new URL("./motionReview.css", import.meta.url), "utf8");
const reviseCss = readFileSync(new URL("./motionRevise.css", import.meta.url), "utf8");
const playerCss = readFileSync(new URL("./motionPlayer.css", import.meta.url), "utf8");
const source = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

/** An adapter on a synchronous painter, with every event it emits and every frame it paints. */
function recordingAdapter() {
  const events: AdapterEvent[] = [];
  const frames: number[] = [];
  let now = 0;
  const host: AdapterHost = {
    paint: (_scene, frame) => {
      frames.push(frame);
    },
    prepare: () => Promise.resolve(),
    now: () => now,
    requestFrame: () => 1,
    cancelFrame: () => undefined,
  };
  const adapter = createMotionAdapter(host);
  adapter.subscribe((e) => events.push(e));
  const ready = async () => {
    adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
    await Promise.resolve();
    await Promise.resolve();
  };
  const playing = () => events.filter((e) => e.type === "playback");
  const isPlaying = () => {
    const last = playing().at(-1);
    return last?.type === "playback" && last.playing;
  };
  return {
    isPlaying,
    adapter,
    events,
    frames,
    ready,
    playing,
    advance: (ms: number) => {
      now += ms;
    },
  };
}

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
    const adapter = createMotionAdapter({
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

describe("revise, compare and accept by keyboard", () => {
  function revising() {
    const h = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: proposalRoute({ polls: [proposalOf("ready")] }),
    });
    h.state.comments = [
      placedRoot("r1", "Say it warmer", { version: 2, layerId: "reveal_headline" }),
      placedRoot("done", "Old", { version: 2, status: "resolved" }),
    ];
    return h;
  }

  test("each open note has a named native checkbox; a blocked one says why to a screen reader", () => {
    const h = revising();
    h.state.version = 1;
    const html = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="all" title="Sola" />,
    );
    const boxes = html.match(/<label class="mr-pick"[\s\S]*?<\/label>/g) ?? [];
    expect(boxes).toHaveLength(1);
    expect(boxes[0]).toContain('type="checkbox"');
    expect(boxes[0]).toContain("in the agent request. Edits start from the latest version.");
    expect(boxes[0]).toContain("disabled");
    expect(html).not.toMatch(/tabindex="[1-9]/);
    expect(reviseCss).toMatch(/\.mr-pick \{[^}]*width: 32px;/);
    expect(reviseCss).toMatch(/\.mr-pick::before \{[^}]*inset: -6px;/);
  });

  test("the confirmation is a form: grouped radios and checkboxes, Enter submits", () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    const html = renderToStaticMarkup(<MotionRevisePanel review={h.snap()} />);
    expect(html).toContain("<form");
    expect(html).toMatch(/<fieldset[^>]*><legend[^>]*>What it may change<\/legend>/);
    expect(html.match(/type="radio"/g)).toHaveLength(2);
    expect(html).toMatch(/<button type="submit"[^>]*aria-describedby="mr-revise-summary"/);
  });

  test("the comparison takes the player's keys; its cut switch and scrubber are native", () => {
    const html = renderToStaticMarkup(
      <MotionCompare compare={compareView()} title="Sola" prismId="p" version={2} />,
    );
    expect(html).toMatch(
      /<section[^>]*aria-label="Sola: compare v2 with the preview"[^>]*tabindex="0"/,
    );
    expect(html).toMatch(/<legend class="sr-only">Cut on screen<\/legend>/);
    expect(html.match(/type="radio"/g)).toHaveLength(2);
    expect(html).toMatch(/<input type="range"[^>]*aria-label="Frame"/);
    expect(html).toContain('aria-live="polite"');
  });

  test("accepting is a button, and each addressed note's resolve box is named", async () => {
    const h = revising();
    const off = h.store.attach();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    await h.tick();
    off();
    const html = renderToStaticMarkup(<MotionRevisePanel review={h.snap()} />);
    expect(html).toMatch(/<button type="button"[^>]*>Accept as v3<\/button>/);
    expect(html).toMatch(/<button type="button"[^>]*>Discard<\/button>/);
    expect(html).toContain('aria-label="Resolve Jon Bell&#x27;s note when accepting"');
  });
});

describe("M13 pilot coverage", () => {
  afterEach(() => resetMotionSwitches());

  test("screen-reader names: a paused review is a named live line and the film is a picture", () => {
    const h = reviewHarness();
    const player = () =>
      renderToStaticMarkup(
        <MotionPlayer scene={film} title="Sola" buildKey="p:1" version={1} review={h.snap()} />,
      );
    expect(player()).toContain('role="button"');
    resetMotionSwitches({ ...ALL_ON, review: false, proposals: false });
    const paused = player();
    expect(paused).not.toContain('role="button"');
    expect(paused).toMatch(/<canvas[^>]*role="img"[^>]*aria-label="Sola, Reveal at 0:00.00"/);
    const column = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    // <output> is a status region: the reason is read when it appears.
    expect(column).toMatch(
      /<output class="mr-panel__note" id="[^"]+">Comments are paused\. Existing threads stay readable\.<\/output>/,
    );
    expect(column).toMatch(
      /<output class="mr-revise-bar mr-revise-bar--paused">Agent edits are paused\.<\/output>/,
    );
    const compare = renderToStaticMarkup(
      <MotionCompare compare={compareView()} title="Sola" prismId="p" version={2} />,
    );
    expect(compare).toContain("Before · v2");
    expect(compare).toContain("After · v3");
    expect(compare).toMatch(/<canvas[^>]*role="img"[^>]*aria-label="After, preview of v3, at /);
  });

  test("reduced motion: nothing plays unless the person asks", async () => {
    const a = recordingAdapter();
    await a.ready();
    // Selecting a thread, a resize repaint, freezing for a pin and a version switch all stay paused.
    a.adapter.seek(72, 1);
    a.adapter.seek(72, 2);
    a.adapter.freeze(3);
    a.adapter.load({ buildKey: "p:2", version: 2, generation: 2, scene: film });
    await Promise.resolve();
    await Promise.resolve();
    expect(a.playing()).toEqual([]);
    a.adapter.play(1);
    expect(a.playing()).toEqual([{ type: "playback", playing: true }]);

    // The comparison opens, seeks and swaps without starting either cut.
    const plays: CompareSide[] = [];
    const sync = createCompareSync("after", (f) => f);
    for (const side of ["before", "after"] as const) {
      sync.register(side, {
        seek: () => undefined,
        play: () => plays.push(side),
        pause: () => undefined,
      });
    }
    sync.seek(30);
    sync.swap("before");
    sync.report("before", { frame: 30, playing: false, ready: true });
    expect(plays).toEqual([]);
    sync.play(null);
    expect(plays).toEqual(["before"]);

    // Interface motion is switched off for reduced-motion users.
    expect(playerCss).toMatch(
      /prefers-reduced-motion: reduce\) \{\s*\.mp-btn,\s*\.mp-shot \{\s*transition: none;/,
    );
    expect(reviseCss).toMatch(
      /prefers-reduced-motion: reduce\) \{\s*\.mr-steps \[aria-current\]::before \{\s*animation: none;/,
    );
  });

  test("focus restoration: closing returns focus to the opener, or to the film when it is gone", () => {
    const target = (connected = true) => {
      const t = {
        isConnected: connected,
        focused: 0,
        focus: () => {
          t.focused += 1;
        },
      };
      return t;
    };
    const body = target();
    const opener = target();
    const film = target();
    // Closing dropped focus on the body: back to the button that opened it.
    expect(focusAfterClose(opener, body, body, () => film)).toBe(opener);
    // Focus sat inside the removed drawer: also lost.
    expect(focusAfterClose(opener, target(false), body, () => film)).toBe(opener);
    // Nothing focused at all.
    expect(focusAfterClose(opener, null, body, undefined)).toBe(opener);
    // The opener went with the closed surface (the agent's button under the comparison): the film.
    expect(focusAfterClose(target(false), body, body, () => film)).toBe(film);
    expect(focusAfterClose(target(false), body, body, () => target(false))).toBeNull();
    // Opened while focus was on the body (the comparison arrives on its own): the film.
    expect(focusAfterClose(body, body, body, () => film)).toBe(film);
    // A click already put focus somewhere real: leave it there.
    const clicked: FocusTarget = target();
    expect(focusAfterClose(opener, clicked, body, () => film)).toBeNull();
    // The comment drawer, every canvas popover and the comparison use it.
    expect(source("../PrismCanvas.tsx")).toContain(
      "useFocusReturn(commentsOpen, () => commentsToggle.current)",
    );
    expect(source("../CanvasMenus.tsx")).toContain("useFocusReturn(open)");
    expect(source("./MotionPreview.tsx")).toContain(
      "useFocusReturn(comparing && active, () => player.current)",
    );
    expect(source("./MotionPreview.tsx")).toContain("r?.revise.compare && r.revise.comparing");
  });

  test("a complete review by keyboard alone: play, pause, step, pin, range, post, reply, compare", async () => {
    const a = recordingAdapter();
    await a.ready();
    const h = reviewHarness();
    let frame = 0;
    const at = () => ({ version: 1, buildKey: "p:1", frame });
    h.snap().bindFreeze(at);
    const key = (k: string, shift = false) => {
      const review = h.snap();
      const draftOpen = review.draft !== null && !review.dismissed;
      const r = reviewKeyAction(k, { onFilm: false, draftOpen });
      if (r === "compose") return review.compose(at());
      if (r === "in" || r === "out") return review.mark(r, frame);
      if (r === "escape") return review.onEscape();
      const move = keyAction(k, shift);
      if (move?.kind === "toggle") {
        if (a.isPlaying()) a.adapter.pause();
        else a.adapter.play(1);
      } else if (move?.kind === "step") {
        frame = stepFrame(frame, move.delta * (move.seconds ? film.fps : 1), film.durationFrames);
        a.adapter.seek(frame, frame + 10);
      }
    };
    key(" ");
    key(" ");
    expect(a.playing()).toEqual([
      { type: "playback", playing: true },
      { type: "playback", playing: false },
    ]);
    key("ArrowRight", true);
    key("ArrowRight", true);
    for (let i = 0; i < 12; i++) key("ArrowRight");
    expect(frame).toBe(72);
    expect(a.frames.at(-1)).toBe(72);

    key("c");
    const label = h.snap().draft?.choices.find((c) => c.label === "Can label");
    if (!label) throw new Error("no label choice");
    h.snap().edit({ choiceId: label.id, text: "Hold it." });
    for (let i = 0; i < 10; i++) key("ArrowRight");
    key("o");
    expect(h.snap().draft?.range).toEqual({ start: 72, endExclusive: 83, reference: 72 });
    // The range is also typed, never dragged: both ends are named number fields.
    const composer = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    expect(composer).toContain('aria-label="Start in seconds"');
    expect(composer).toContain('aria-label="End in seconds"');
    await h.snap().post();
    const root = h.state.comments[0];
    if (!root) throw new Error("no root");
    h.snap().openReply(root.id);
    h.snap().editReply(root.id, "Will do.");
    await h.snap().postReply(root.id);
    expect(h.state.comments).toHaveLength(2);

    // Compare: the cut switch is a native radio group; both cuts hold the same frame.
    const seeks: Record<CompareSide, number[]> = { before: [], after: [] };
    const sync = createCompareSync("after", (f) => f);
    for (const side of ["before", "after"] as const) {
      sync.register(side, {
        seek: (f) => seeks[side].push(f),
        play: () => undefined,
        pause: () => undefined,
      });
    }
    sync.seek(72);
    sync.swap("before");
    expect(seeks.before.at(-1)).toBe(72);
    expect(seeks.after.at(-1)).toBe(72);
  });

  test("comparison binds proofs to its slot/frame and Escape leaves without losing the candidate", () => {
    const src = source("./MotionCompare.tsx");
    expect(src).toContain("const expectedSlot = acknowledgement");
    expect(src).toContain("contentKey: expectedSlot");
    expect(src).toContain("targetFrame: sync.frame");
    expect(src).toContain("durationFrames: scene.durationFrames");
    expect(src).toContain("slotKey: expectedSlot");
    expect(src).toContain("return () => onInvalidated?.(proposalId, generationRef.current)");
    expect(src).toContain(
      "compareEscapeDecision({ defaultPrevented: e.defaultPrevented, nestedPicker })",
    );
    expect(src).toContain("onLeave?.()");
  });

  test("visible-pin timing waits for overlays and the rendered pin's actual paint", () => {
    const src = source("./MotionPlayer.tsx");
    expect(src).toContain("if (asked === null || !draftPin || !overlays) return;");
    expect(src).toMatch(/requestAnimationFrame\(\(\) => \{\s*const second = requestAnimationFrame/);
    expect(src).toContain("motionTelemetry().pinVisible(nowMs() - asked)");
  });

  test("no lost draft on resize: repaint, relayout and remount keep the words and frame", () => {
    const storage = memoryStorage();
    const h = reviewHarness({ storage });
    h.snap().bindFreeze(() => ({ version: 1, buildKey: "p:1", frame: 72 }));
    h.snap().compose();
    h.snap().edit({ text: "Keep me through the resize." });
    const key = h.snap().draft?.key;
    // A resize repaints the same frame: the player's seek is not the composer's business.
    h.snap().bindFreeze(() => ({ version: 1, buildKey: "p:1", frame: 140 }));
    expect(h.snap().draft?.range.reference).toBe(72);
    // The compact layout re-renders the column: the open composer still holds the text.
    const wide = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="S" />,
    );
    const narrow = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="S" />,
    );
    for (const html of [wide, narrow]) expect(html).toContain("Keep me through the resize.");
    // A rotation that remounts the page restores it from storage, ready to resume.
    const after = reviewHarness({ storage }).snap();
    expect(after.draft?.text).toBe("Keep me through the resize.");
    expect(after.draft?.key).toBe(key ?? "missing");
    expect(after.draft?.range.reference).toBe(72);
    const resumed = renderToStaticMarkup(
      <MotionReviewPanel review={after} filter="open" title="S" />,
    );
    expect(resumed).toContain(">Resume<");
  });
});
