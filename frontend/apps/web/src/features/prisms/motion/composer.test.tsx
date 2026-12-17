import { afterEach, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json } from "../../../lib/testing";
import { MotionComposer } from "./MotionComposer";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { MotionThreads } from "./MotionThreads";
import { createMotionAdapter } from "./adapter";
import { sendDraft } from "./composer";
import { pointerCapture, stageToBox } from "./pins";
import { reviewKeyAction } from "./playback";
import { ALL_ON, resetMotionSwitches } from "./switches";
import {
  PRISM_ID,
  memoryStorage,
  placedRoot,
  reviewFilm,
  reviewHarness,
  testGeometry,
  versionOf,
} from "./testScenes";

const film = reviewFilm();
const geometry = testGeometry(film);
const box = { left: 0, top: 0, width: 960, height: 540 };
const element = { getBoundingClientRect: () => box };

/** A pointer down on the can's label while frame `frame` is the picture on screen. */
function clickLabel(frame: number) {
  const stage = geometry.stageOf(frame, "reveal_label", { x: 0.4, y: 0.6 });
  if (!stage) throw new Error("label hidden");
  const p = stageToBox(box, film.width, film.height, stage);
  return pointerCapture(geometry, { version: 1, buildKey: "p:1", frame }, element, p.x, p.y);
}

const posts = (h: ReturnType<typeof reviewHarness>) =>
  h.seen.filter((r) => r.method === "POST" && r.path === `/v1/prisms/${PRISM_ID}/comments`);

describe("M05 posting a motion comment", () => {
  test("moving the playhead before sending keeps the original frame and target", async () => {
    const h = reviewHarness();
    let shown = 72;
    h.snap().bindFreeze(() => ({ version: 1, buildKey: "p:1", frame: shown }));
    h.snap().capture(clickLabel(72));
    h.snap().edit({ text: "Keep the can upright." });
    // The film plays on and the reviewer scrubs elsewhere before pressing Post.
    shown = 101;
    h.snap().compose();
    await h.snap().post();
    const [sent] = posts(h);
    expect(sent?.body).toMatchObject({
      version: 1,
      anchorKind: "motion",
      body: "Keep the can upright.",
      anchor: {
        schema: 1,
        sceneId: "reveal",
        startFrame: 72,
        endFrameExclusive: 73,
        referenceFrame: 72,
        sceneOffsetFrames: 72,
        fps: 30,
        target: { type: "layer", layerId: "reveal_label" },
      },
    });
    const local = (sent?.body as { anchor: { target: { local: number[] } } }).anchor.target.local;
    expect(local[0]).toBeCloseTo(0.4, 9);
    expect(local[1]).toBeCloseTo(0.6, 9);
    expect(h.snap().draft).toBeNull();
  });

  test("a failed post keeps the text and frozen location; the retry sends the same key", async () => {
    const h = reviewHarness();
    h.snap().capture(clickLabel(72));
    h.snap().edit({ text: "Slow this down." });
    h.server.failNext = 1;
    await h.snap().post();
    const failed = h.snap();
    expect(failed.status).toMatchObject({ kind: "failed", retry: true });
    expect(failed.draft?.text).toBe("Slow this down.");
    expect(failed.draft?.range).toEqual({ start: 72, endExclusive: 73, reference: 72 });
    expect(failed.pending).toEqual([]);
    await h.snap().post();
    const [first, second] = posts(h);
    const key = first?.headers.get("Idempotency-Key");
    expect(key).toBeTruthy();
    expect(second?.headers.get("Idempotency-Key")).toBe(key ?? "");
    expect(second?.body).toEqual(first?.body);
    expect(h.state.comments.filter((c) => !c.parentId)).toHaveLength(1);
  });

  test("a reconnect that repeats the post still makes one root, and one reply", async () => {
    const h = reviewHarness();
    h.snap().capture(clickLabel(72));
    h.snap().edit({ text: "Bigger can." });
    const draft = h.snap().draft;
    await h.snap().post();
    // The same request again, as a client would resend it after losing the response.
    if (!draft) throw new Error("no draft");
    const replay = await sendDraft(h.api, film, geometry, draft);
    const root = h.state.comments[0];
    if (!root || !replay.ok) throw new Error("no root");
    expect(replay.comment?.id).toBe(root.id);
    const [first, again] = posts(h);
    expect(again?.headers.get("Idempotency-Key")).toBe(first?.headers.get("Idempotency-Key") ?? "");
    h.snap().openReply(root.id);
    h.snap().editReply(root.id, "Agreed, 10% bigger.");
    h.server.failNext = 1;
    await h.snap().postReply(root.id);
    expect(h.snap().replyStatus).toMatchObject({ kind: "failed", retry: true });
    expect(h.snap().replyDraft(root.id).text).toBe("Agreed, 10% bigger.");
    await h.snap().postReply(root.id);
    const replies = posts(h).filter((r) => (r.body as { parentId?: string }).parentId === root.id);
    expect(replies).toHaveLength(2);
    expect(replies[1]?.headers.get("Idempotency-Key")).toBe(
      replies[0]?.headers.get("Idempotency-Key") ?? "",
    );
    expect(replies[0]?.body).toEqual({
      version: 1,
      parentId: root.id,
      body: "Agreed, 10% bigger.",
    });
    expect(h.state.comments.filter((c) => !c.parentId)).toHaveLength(1);
    expect(h.state.comments.filter((c) => c.parentId === root.id)).toHaveLength(1);
    // Posting a note never calls anything but the comments route: no model, no job.
    expect(h.seen.every((r) => r.path === `/v1/prisms/${PRISM_ID}/comments`)).toBe(true);
  });

  test("lost access keeps the text for copying and offers no retry", async () => {
    const h = reviewHarness();
    h.snap().capture(clickLabel(72));
    h.snap().edit({ text: "Note" });
    h.server.failNext = 1;
    h.server.status = 403;
    await h.snap().post();
    expect(h.snap().status).toMatchObject({ kind: "failed", retry: false });
    expect(h.snap().draft?.text).toBe("Note");
  });
});

describe("M05 composer", () => {
  test("shows time, target, version and the frozen frame's layers", () => {
    const h = reviewHarness();
    h.snap().capture(clickLabel(72));
    const html = renderToStaticMarkup(<MotionComposer review={h.snap()} />);
    expect(html).toContain("Comment at ");
    expect(html).toContain("0:02.40");
    expect(html).toContain(">v1<");
    expect(html).toContain('aria-label="Pin to"');
    expect(html).toContain("Can label");
    expect(html).toContain('aria-label="Comment"');
    expect(html).toContain("Post comment");
  });

  test("a range is set by numbers or I/O, stays in its shot, and splits on a cut", () => {
    const h = reviewHarness();
    h.snap().capture(clickLabel(100));
    h.snap().edit({ text: "Hold here" });
    expect(h.snap().mark("in", 110)).toBe(false);
    expect(h.snap().mark("in", 90)).toBe(true);
    expect(h.snap().mark("out", 129)).toBe(true);
    expect(h.snap().draft?.range).toEqual({ start: 90, endExclusive: 130, reference: 100 });
    const html = renderToStaticMarkup(<MotionComposer review={h.snap()} />);
    expect(html).toContain("crosses the cut at 0:04.00");
    expect(html).toContain("Split into two comments");
    expect(html).toContain('aria-label="Start in seconds"');
    h.snap().setBounds(90, 120);
    expect(renderToStaticMarkup(<MotionComposer review={h.snap()} />)).not.toContain(
      "crosses the cut",
    );
  });

  test("Split into two comments posts one note per shot", async () => {
    const h = reviewHarness();
    h.snap().capture(clickLabel(100));
    h.snap().edit({ text: "Smooth the cut" });
    h.snap().setBounds(100, 130);
    await h.snap().split();
    const sent = posts(h).map((r) => (r.body as { anchor: Record<string, unknown> }).anchor);
    expect(sent.map((a) => [a.startFrame, a.endFrameExclusive, a.sceneId])).toEqual([
      [100, 120, "reveal"],
      [120, 130, "citrus"],
    ]);
    expect((sent[1]?.target as { type: string }).type).toBe("frame");
    expect(new Set(posts(h).map((r) => r.headers.get("Idempotency-Key"))).size).toBe(2);
  });

  test("a version change offers posting to the original or re-pinning; never retargets", () => {
    const versions = [versionOf(1), versionOf(2)];
    const h = reviewHarness({ versions });
    h.snap().capture(clickLabel(72));
    h.snap().edit({ text: "Upright" });
    const key = h.snap().draft?.key;
    h.state.version = 2;
    const moved = h.snap();
    expect(moved.draft?.version).toBe(1);
    const html = renderToStaticMarkup(<MotionComposer review={moved} />);
    expect(html).toContain("Post to v1");
    expect(html).toContain("Re-pin on v2");
    moved.bindFreeze(() => ({ version: 2, buildKey: "p:2", frame: 40 }));
    h.snap().repinHere();
    const repinned = h.snap().draft;
    expect(repinned).toMatchObject({ version: 2, text: "Upright" });
    expect(repinned?.range.reference).toBe(40);
    expect(repinned?.key).not.toBe(key);
  });

  test("a dismissed draft survives a refresh", () => {
    const storage = memoryStorage();
    const before = reviewHarness({ storage });
    before.snap().capture(clickLabel(72));
    before.snap().edit({ text: "Remember me" });
    before.snap().dismiss();
    const after = reviewHarness({ storage }).snap();
    expect(after.draft?.text).toBe("Remember me");
    expect(after.draft?.range.reference).toBe(72);
    expect(after.dismissed).toBe(true);
  });
});

describe("review paused by the server", () => {
  afterEach(() => resetMotionSwitches());
  const PAUSED = "Comments are paused. Existing threads stay readable.";

  test("Comment and pin placement are off with the reason shown; threads stay readable", async () => {
    const h = reviewHarness();
    h.snap().bindFreeze(() => ({ version: 1, buildKey: "p:1", frame: 72 }));
    h.snap().compose();
    h.snap().edit({ text: "Bigger can" });
    await h.snap().post();
    const root = h.state.comments[0];
    if (!root) throw new Error("no root");
    const commentButton =
      /<button(?=[^>]*disabled="")(?=[^>]*aria-describedby=")[^>]*title="Comment/;
    // Control: with review on, Comment and Reply work.
    const on = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="S" />,
    );
    expect(on).not.toContain(PAUSED);
    expect(on).not.toMatch(commentButton);
    expect(on).toContain(
      '<button type="button" class="mr-link" aria-expanded="false">Reply</button>',
    );

    resetMotionSwitches({ ...ALL_ON, review: false });
    const off = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="S" />,
    );
    expect(off).toContain(PAUSED);
    expect(off).toMatch(commentButton);
    expect(off).toContain("Bigger can");
    expect(off).toMatch(/<button[^>]*aria-expanded="false"[^>]*disabled=""[^>]*>Reply</);

    // Neither a click on the film nor C starts a pin; the reason is announced instead.
    h.snap().capture(clickLabel(72));
    h.snap().compose();
    expect(h.snap().draft).toBeNull();
    expect(h.state.notices.at(-1)).toBe(PAUSED);
  });

  test("a refusal while posting keeps the words and frame and shows the same line", async () => {
    const h = reviewHarness({
      route: (req) =>
        req.method === "POST" && req.path.endsWith("/comments")
          ? errorEnvelope(409, "motion_review_paused", "Off.")
          : null,
    });
    h.snap().capture(clickLabel(72));
    h.snap().edit({ text: "Keep the can upright." });
    await h.snap().post();
    const review = h.snap();
    expect(review.switches.review).toBe(false);
    expect(review.draft?.text).toBe("Keep the can upright.");
    expect(review.draft?.range.reference).toBe(72);
    expect(review.status).toEqual({ kind: "failed", retry: false, message: PAUSED });
    const html = renderToStaticMarkup(<MotionComposer review={review} />);
    expect(html).toContain(PAUSED);
    expect(html).not.toContain("Couldn&#x27;t post");
    expect(html).toMatch(/<button type="submit"[^>]*disabled=""/);
    expect(html).toContain("Keep the can upright.");
  });

  test("an open reply keeps its words but can't be sent", async () => {
    const h = reviewHarness();
    h.snap().bindFreeze(() => ({ version: 1, buildKey: "p:1", frame: 72 }));
    h.snap().compose();
    h.snap().edit({ text: "Root" });
    await h.snap().post();
    const root = h.state.comments[0];
    if (!root) throw new Error("no root");
    h.snap().openReply(root.id);
    h.snap().editReply(root.id, "On it");
    resetMotionSwitches({ ...ALL_ON, review: false });
    const html = renderToStaticMarkup(<MotionThreads review={h.snap()} filter="open" />);
    expect(html).toContain("On it");
    expect(html).toContain(PAUSED);
    expect(html).toMatch(/<button type="submit"[^>]*disabled=""[^>]*>Post reply</);
  });
});

describe("N15 re-pin idempotency key", () => {
  test("re-pin PUT sends the durable draft key; retry reuses it and a changed target gets a new key", async () => {
    const puts: SeenRequest[] = [];
    let fail = true;
    const h = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: (req) => {
        if (req.method !== "PUT" || !req.path.includes("/placements/")) return null;
        puts.push(req);
        if (fail) {
          fail = false;
          return errorEnvelope(503, "internal", "Try again");
        }
        const body = req.body as { anchor: unknown; expectedPlacementRevision: number };
        return json(
          {
            version: 2,
            anchor: body.anchor,
            mappingState: "manually_pinned",
            placementRevision: body.expectedPlacementRevision + 1,
            provenance: { source: "manual_pin" },
            updatedAt: "2026-12-16T10:00:00.000Z",
          },
          200,
        );
      },
    });
    h.state.comments = [
      placedRoot("r1", "Re-pin me", { version: 2, layerId: "reveal_label", frame: 60 }),
    ];
    h.snap().bindFreeze(() => ({ version: 2, buildKey: "p:2", frame: 60 }));
    h.snap().startRepin("r1");
    expect(h.snap().draft?.repin).toEqual({ rootId: "r1", expectedRevision: 1 });
    const key = h.snap().draft?.key;
    expect(key).toBeTruthy();
    await h.snap().post();
    expect(h.snap().status).toMatchObject({ kind: "failed", retry: true });
    expect(h.snap().draft?.key).toBe(key ?? "missing");
    await h.snap().post();
    expect(puts).toHaveLength(2);
    expect(puts[0]?.headers.get("Idempotency-Key")).toBe(key ?? "");
    expect(puts[1]?.headers.get("Idempotency-Key")).toBe(key ?? "");
    expect(puts[1]?.body).toEqual(puts[0]?.body);
    expect((puts[0]?.body as { expectedPlacementRevision: number }).expectedPlacementRevision).toBe(
      1,
    );
    expect(h.snap().draft).toBeNull();

    // A fresh re-pin is a new intent: editing its target rotates the key, while retry reuses it.
    h.snap().startRepin("r1");
    const firstIntent = h.snap().draft;
    if (!firstIntent) throw new Error("no re-pin draft");
    const otherChoice = firstIntent.choices.find((choice) => choice.id !== firstIntent.choiceId);
    if (!otherChoice) throw new Error("no alternate target");
    h.snap().edit({ choiceId: otherChoice.id });
    expect(h.snap().draft?.key).not.toBe(firstIntent.key);
    const changedKey = h.snap().draft?.key;
    fail = true;
    await h.snap().post();
    expect(h.snap().status).toMatchObject({ kind: "failed", retry: true });
    await h.snap().post();
    expect(puts).toHaveLength(4);
    expect(puts[2]?.headers.get("Idempotency-Key")).toBe(changedKey ?? "");
    expect(puts[3]?.headers.get("Idempotency-Key")).toBe(changedKey ?? "");
  });
});

describe("N04 posted frame and geometry follow the confirmed frame", () => {
  test("resize, pause, step, pointer, keyboard and re-pin post their own frame and geometry", async () => {
    const ticks = new Map<number, () => void>();
    let now = 0;
    let nextTick = 1;
    const adapter = createMotionAdapter({
      paint: () => undefined,
      prepare: () => Promise.resolve(),
      now: () => now,
      requestFrame: (cb) => {
        ticks.set(nextTick, cb);
        return nextTick++;
      },
      cancelFrame: (handle) => ticks.delete(handle),
    });
    const advance = (ms: number) => {
      now += ms;
      const due = [...ticks.values()];
      ticks.clear();
      for (const cb of due) cb();
    };
    adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
    await Promise.resolve();
    await Promise.resolve();
    let seq = 1;
    const freeze = () => {
      seq += 1;
      const shown = adapter.freeze(seq);
      return shown ? { version: 1, buildKey: "p:1", frame: shown.frame } : null;
    };
    const h = reviewHarness({
      route: (req) => {
        if (req.method === "PUT" && req.path.includes("/placements/")) {
          return json({ ok: true });
        }
        return null;
      },
    });
    h.snap().bindFreeze(() => freeze());
    const localAt = (frame: number, local: { x: number; y: number }) => {
      const stage = geometry.stageOf(frame, "reveal_label", local);
      if (!stage) throw new Error(`label hidden at ${frame}`);
      return stage;
    };
    const captureLabel = (frame: number, local: { x: number; y: number }, rect = box) => {
      const stage = localAt(frame, local);
      const p = stageToBox(rect, film.width, film.height, stage);
      return pointerCapture(
        geometry,
        freeze(),
        { getBoundingClientRect: () => rect },
        rect.left + p.x,
        rect.top + p.y,
      );
    };
    const sentAnchors = () =>
      h.seen
        .filter((r) => r.method === "POST" && r.path.endsWith("/comments"))
        .map(
          (r) =>
            (
              r.body as {
                anchor: {
                  startFrame: number;
                  target: { type: string; layerId?: string; local?: number[]; stage?: number[] };
                };
              }
            ).anchor,
        );
    const assertAnchor = (
      anchor: ReturnType<typeof sentAnchors>[number],
      frame: number,
      local?: { x: number; y: number },
    ) => {
      expect(anchor.startFrame).toBe(frame);
      if (!local) return;
      expect(anchor.target.type).toBe("layer");
      expect(anchor.target.layerId).toBe("reveal_label");
      expect(anchor.target.local?.[0]).toBeCloseTo(local.x, 6);
      expect(anchor.target.local?.[1]).toBeCloseTo(local.y, 6);
      const stage = localAt(frame, local);
      expect(anchor.target.stage?.[0]).toBeCloseTo(stage.x, 6);
      expect(anchor.target.stage?.[1]).toBeCloseTo(stage.y, 6);
    };

    // Resize: the same frame repaints at a different CSS box; the posted local point is unchanged.
    adapter.seek(72, ++seq);
    h.snap().capture(
      captureLabel(72, { x: 0.3, y: 0.6 }, { left: 20, top: 10, width: 640, height: 360 }),
    );
    h.snap().edit({ text: "Resize note" });
    await h.snap().post();
    assertAnchor(sentAnchors().at(-1) as ReturnType<typeof sentAnchors>[number], 72, {
      x: 0.3,
      y: 0.6,
    });

    // Pause during playback, then a keyboard compose at the confirmed paused frame.
    adapter.seek(0, ++seq);
    adapter.play(1);
    advance(2400);
    const paused = freeze();
    expect(paused?.frame).toBe(72);
    expect(reviewKeyAction("Enter", { onFilm: true, draftOpen: false })).toBe("compose");
    h.snap().compose(paused);
    const pausedChoice = h.snap().draft?.choices.find((c) => c.label === "Can label");
    if (!pausedChoice) throw new Error("no keyboard layer choice");
    h.snap().edit({ choiceId: pausedChoice.id, text: "Paused note" });
    await h.snap().post();
    assertAnchor(sentAnchors().at(-1) as ReturnType<typeof sentAnchors>[number], 72, {
      x: 0.5,
      y: 0.5,
    });

    // Step one frame: pointer geometry is evaluated at 73, not at the previous picture.
    adapter.seek(73, ++seq);
    h.snap().capture(captureLabel(73, { x: 0.4, y: 0.4 }));
    h.snap().edit({ text: "Step note" });
    await h.snap().post();
    assertAnchor(sentAnchors().at(-1) as ReturnType<typeof sentAnchors>[number], 73, {
      x: 0.4,
      y: 0.4,
    });

    // Keyboard compose at another frame uses that frame's layer projection.
    adapter.seek(110, ++seq);
    const at110 = freeze();
    expect(at110?.frame).toBe(110);
    h.snap().compose(at110);
    const choice110 = h.snap().draft?.choices.find((c) => c.label === "Can label");
    if (!choice110) throw new Error("no layer choice at 110");
    h.snap().edit({ choiceId: choice110.id, text: "Keyboard note" });
    await h.snap().post();
    assertAnchor(sentAnchors().at(-1) as ReturnType<typeof sentAnchors>[number], 110, {
      x: 0.5,
      y: 0.5,
    });

    // Re-pin an existing root at the confirmed frame posts the placement anchor for that frame.
    h.state.comments = [
      ...h.state.comments,
      placedRoot("r-repin", "Move this pin", { version: 1, layerId: "reveal_headline" }),
    ];
    adapter.seek(40, ++seq);
    expect(freeze()?.frame).toBe(40);
    h.snap().startRepin("r-repin");
    const repinChoice = h.snap().draft?.choices.find((c) => c.label === "Can label");
    if (!repinChoice) throw new Error("no repin choice");
    h.snap().edit({ choiceId: repinChoice.id });
    await h.snap().post();
    const rePin = h.seen.find((r) => r.method === "PUT" && r.path.includes("/placements/1"));
    expect(rePin?.path).toBe(`/v1/prisms/${PRISM_ID}/comments/r-repin/placements/1`);
    const body = rePin?.body as {
      expectedPlacementRevision: number;
      anchor: { startFrame: number; target: { type: string; local?: number[]; stage?: number[] } };
    };
    expect(body.expectedPlacementRevision).toBe(1);
    expect(body.anchor.startFrame).toBe(40);
    const stage40 = localAt(40, { x: 0.5, y: 0.5 });
    expect(body.anchor.target).toMatchObject({
      type: "layer",
      layerId: "reveal_label",
    });
    expect(body.anchor.target.local?.[0]).toBeCloseTo(0.5, 6);
    expect(body.anchor.target.local?.[1]).toBeCloseTo(0.5, 6);
    expect(body.anchor.target.stage?.[0]).toBeCloseTo(stage40.x, 6);
    expect(body.anchor.target.stage?.[1]).toBeCloseTo(stage40.y, 6);
  });
});
