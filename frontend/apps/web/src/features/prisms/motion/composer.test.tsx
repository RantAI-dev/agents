import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionComposer } from "./MotionComposer";
import { sendDraft } from "./composer";
import { evaluatorGeometry } from "./geometry";
import { pointerCapture, stageToBox } from "./pins";
import { PRISM_ID, memoryStorage, reviewFilm, reviewHarness, versionOf } from "./testScenes";

const film = reviewFilm();
const geometry = evaluatorGeometry(film);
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
