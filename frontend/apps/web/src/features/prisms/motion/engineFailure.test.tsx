import { afterAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import type { MotionFrameProof } from "@rantai/api-client";
import { engineFingerprint } from "@rantai/motion-engine";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionComposer } from "./MotionComposer";
import { PlayerFailure } from "./MotionPlayer";
import { MotionPreview } from "./MotionPreview";
import { MotionProofFallback } from "./MotionProofFallback";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { newDraft, sendDraft } from "./composer";
import { type EngineState, provideEngine } from "./engine";
import { confirmDisplayedProof, createProofLoader } from "./proof";
import {
  PRISM_ID,
  memoryStorage,
  readyIdentity,
  reviewFilm,
  reviewHarness,
  testEngine,
  testGeometry,
} from "./testScenes";
import type { MotionMedia } from "./useMotionStage";

// F18 (web): after a failed engine start nothing else draws the film and nothing offers to pin a
// frame no engine confirmed. The poster is the server's, shown as a poster.

const failed: EngineState = { status: "failed", code: "engine_unavailable" };
const body = JSON.stringify(reviewFilm());
const media: MotionMedia = {
  posterUrl: "/v1/prisms/p/versions/1/motion/poster",
  still: () => Promise.reject(new Error("unused")),
};
const commentButton = (html: string) =>
  html.match(/<button[^>]*>(?:(?!<\/button>).)*Comment<\/button>/)?.[0] ?? "";

afterAll(() => provideEngine({ status: "loading" }));

describe("F18 a failed engine start is shown as it is", () => {
  test("the film shows the saved poster and says it can't play or take comments", () => {
    provideEngine(failed);
    const html = renderToStaticMarkup(
      <MotionPreview body={body} title="Sola" prismId="p" version={1} media={media} />,
    );
    expect(html).toContain("This film can&#x27;t play in this browser");
    expect(html).toContain("can&#x27;t play or take new comments");
    expect(html).toContain(`src="${media.posterUrl}"`);
    expect(html).toContain("this version&#x27;s saved poster");
    // No second renderer: no canvas, no player controls.
    expect(html).not.toContain("<canvas");
    expect(html).not.toContain('aria-label="Frame"');
  });

  test("the review column turns Comment off and never promises whole-frame comments", () => {
    provideEngine(failed);
    const h = reviewHarness({ engine: failed });
    expect(h.snap().engine).toBe("failed");
    const html = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    expect(commentButton(html)).toContain('disabled=""');
    expect(html).toContain("The player didn&#x27;t start, so new comments are off.");
    expect(html).not.toContain("Whole-frame comments still work");
    // Even a frame handed in directly opens nothing.
    h.snap().compose({ version: 1, buildKey: "p:1", frame: 10 });
    expect(h.snap().draft).toBeNull();
    expect(h.state.notices.at(-1)).toBe("The player didn't start, so new comments are off.");
  });

  test("the player's own failure says comments wait for it", () => {
    const html = renderToStaticMarkup(
      <PlayerFailure reason="engine_unavailable" reviewing onRetry={() => undefined} />,
    );
    expect(html).toContain("The film player couldn&#x27;t start in this browser.");
    expect(html).toContain("New comments need the player");
    expect(html).not.toContain("whole frame");
  });

  test("positive control: a started engine plays the film and takes comments", () => {
    provideEngine(testEngine());
    const html = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={1}
        media={media}
        motionIdentity={readyIdentity(1)}
        contentSha256={readyIdentity(1).sourceSha256}
      />,
    );
    expect(html).toContain("<canvas");
    expect(html).not.toContain("can&#x27;t play");
    const h = reviewHarness();
    const panel = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    expect(commentButton(panel)).not.toContain('disabled=""');
    h.snap().compose({ version: 1, buildKey: "p:1", frame: 10 });
    expect(h.snap().draft).toMatchObject({ version: 1 });
  });
});

const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 4, 5, 6]);

/** The proof slot a test loader binds into the review store, exactly as MotionProofFallback does. */
function proofHarness(
  engine: EngineState = failed,
  storage: ReturnType<typeof memoryStorage> | undefined = undefined,
) {
  testEngine();
  const h = reviewHarness({ engine, ...(storage ? { storage } : {}) });
  const released: string[] = [];
  const fp = engineFingerprint();
  const source = (
    load: (frame: number) => Promise<MotionFrameProof>,
    decode: (bytes: Uint8Array) => Promise<string> = async () => "blob:proof",
    identity: { version: number; buildKey: string } = { version: 1, buildKey: "p:1" },
  ) =>
    createProofLoader({
      ...identity,
      fingerprint: () => fp,
      load: (frame) => load(frame),
      decode,
      release: (url) => released.push(url),
      onConfirmed: (shown) =>
        h.snap().bindProof(
          shown
            ? {
                version: shown.version,
                frame: shown.frame,
                buildKey: shown.buildKey,
                engineFingerprint: shown.engineFingerprint,
              }
            : null,
        ),
    });
  const proof = (frame: number, patch: Partial<MotionFrameProof> = {}): MotionFrameProof => ({
    bytes: PNG,
    version: 1,
    frame,
    engineFingerprint: fp,
    ...patch,
  });
  return { h, source, proof, released, fp };
}

describe("N11 failed_engine_posts_only_confirmed_frame", () => {
  test("only a matching displayed still enables and posts a one-frame note without coordinates", async () => {
    const { h, source, proof } = proofHarness();
    const panel = () =>
      renderToStaticMarkup(<MotionReviewPanel review={h.snap()} filter="open" title="Sola" />);

    // Poster-only/refused before a proof is displayed; nothing can be composed.
    expect(commentButton(panel())).toContain('disabled=""');
    expect(h.snap().proof).toBeNull();
    h.snap().compose();
    expect(h.snap().draft).toBeNull();
    expect(h.state.notices.at(-1)).toBe("The player didn't start, so new comments are off.");

    const loader = source(async (frame) => proof(frame));
    const shown = await loader.request(72);
    expect(shown).toMatchObject({
      version: 1,
      frame: 72,
      buildKey: "p:1",
      engineFingerprint: engineFingerprint(),
      url: "blob:proof",
    });
    expect(h.snap().proof).toEqual({
      version: 1,
      frame: 72,
      buildKey: "p:1",
      engineFingerprint: engineFingerprint(),
    });
    const html = panel();
    expect(commentButton(html)).not.toContain('disabled=""');
    expect(html).toContain(
      "Showing a confirmed still of frame 72. New comments attach to this frame only.",
    );

    h.snap().compose();
    const draft = h.snap().draft;
    expect(draft).toMatchObject({
      version: 1,
      buildKey: "p:1",
      range: { start: 72, endExclusive: 73, reference: 72 },
      choiceId: "frame",
      text: "",
    });
    expect(draft?.choices.map((c) => c.id)).toEqual(["frame"]);
    h.snap().edit({ text: "Keep this frame exactly." });
    const key = h.snap().draft?.key;
    await h.snap().post();
    const [post] = h.seen.filter((r) => r.method === "POST");
    expect(post?.path).toBe(`/v1/prisms/${PRISM_ID}/comments`);
    expect(post?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(post?.body).toMatchObject({
      version: 1,
      anchorKind: "motion",
      body: "Keep this frame exactly.",
      anchor: {
        schema: 1,
        sceneId: "reveal",
        startFrame: 72,
        endFrameExclusive: 73,
        referenceFrame: 72,
        sceneOffsetFrames: 72,
        fps: 30,
        target: { type: "frame" },
      },
    });
    const target = (post?.body as { anchor: { target: Record<string, unknown> } }).anchor.target;
    expect(Object.keys(target)).toEqual(["type"]);
    // No model, export or other request was made.
    expect(h.seen.every((r) => r.path === `/v1/prisms/${PRISM_ID}/comments`)).toBe(true);
    expect(key).toBeTruthy();
  });

  test("late, mismatched, undecodable or version-switched proofs never pin", async () => {
    const { h, source, proof } = proofHarness();

    // Wrong engine fingerprint, frame/version headers and PNG magic are refused before display.
    for (const bad of [
      proof(72, { engineFingerprint: "motion-engine/999" }),
      proof(72, { frame: 73 }),
      proof(72, { version: 2 }),
      proof(72, { bytes: new TextEncoder().encode("not a png") }),
    ]) {
      const loader = source(async () => bad);
      expect(await loader.request(72)).toBeNull();
      expect(h.snap().proof).toBeNull();
      h.snap().compose();
      expect(h.snap().draft).toBeNull();
    }

    // Decoding failure never binds a proof.
    const badDecode = source(
      async (frame) => proof(frame),
      async () => {
        throw new Error("decode_failed");
      },
    );
    expect(await badDecode.request(72)).toBeNull();
    expect(h.snap().proof).toBeNull();

    // A slow frame 0 response cannot replace the newer requested frame 72.
    const waiting = new Map<number, (p: MotionFrameProof) => void>();
    let decodes = 0;
    const outOfOrder = source(
      (frame) => new Promise<MotionFrameProof>((resolve) => waiting.set(frame, resolve)),
      async () => {
        decodes += 1;
        return "blob:proof";
      },
    );
    const old = outOfOrder.request(0);
    const newer = outOfOrder.request(72);
    waiting.get(72)?.(proof(72));
    expect(await newer).toMatchObject({ frame: 72 });
    expect(h.snap().proof?.frame).toBe(72);
    waiting.get(0)?.(proof(0));
    expect(await old).toBeNull();
    expect(decodes).toBe(1);
    expect(h.snap().proof?.frame).toBe(72);

    // Switching version disposes the previous request; its late response cannot bind.
    let releaseOld: (p: MotionFrameProof) => void = () => undefined;
    const oldVersion = source(
      () =>
        new Promise<MotionFrameProof>((resolve) => {
          releaseOld = resolve;
        }),
      async () => "blob:old",
      { version: 1, buildKey: "p:1" },
    );
    const pendingOld = oldVersion.request(72);
    oldVersion.dispose();
    const firstVersion = source(
      async (frame) => proof(frame, { version: 2 }),
      async () => "blob:new",
      { version: 2, buildKey: "p:2" },
    );
    await firstVersion.request(72);
    expect(h.snap().proof).toMatchObject({ version: 2, buildKey: "p:2" });
    releaseOld(proof(72));
    expect(await pendingOld).toBeNull();
    expect(h.snap().proof).toMatchObject({ version: 2, buildKey: "p:2" });

    // A decode that finishes after a version switch releases its URL and cannot bind.
    let startedDecode: () => void = () => undefined;
    const decoding = new Promise<void>((resolve) => {
      startedDecode = resolve;
    });
    let releaseDecode: (url: string) => void = () => undefined;
    const lateDecode = source(
      async (frame) => proof(frame),
      () => {
        startedDecode();
        return new Promise<string>((resolve) => {
          releaseDecode = resolve;
        });
      },
      { version: 1, buildKey: "p:1" },
    );
    const pendingDecode = lateDecode.request(72);
    await decoding;
    lateDecode.dispose();
    const switched = source(
      async (frame) => proof(frame, { version: 2 }),
      async () => "blob:switched",
      { version: 2, buildKey: "p:2" },
    );
    await switched.request(72);
    expect(h.snap().proof).toMatchObject({ version: 2, buildKey: "p:2" });
    expect(h.snap().proof).not.toBeNull();
    releaseDecode("blob:late");
    expect(await pendingDecode).toBeNull();
    expect(h.snap().proof).toMatchObject({ version: 2, buildKey: "p:2" });
  });

  test("proof loss preserves the draft, replies and retry key; the draft still posts its frame", async () => {
    const { h, source, proof } = proofHarness();
    const loader = source(async (frame) => proof(frame));
    await loader.request(72);
    h.snap().compose();
    h.snap().edit({ text: "Retry me." });
    const key = h.snap().draft?.key ?? "";
    // A proof refresh/failure invalidates the pin source but never discards the words.
    h.snap().bindProof(null);
    expect(h.snap().draft?.text).toBe("Retry me.");
    expect(h.snap().draft?.key).toBe(key);
    // A failed post keeps text and frozen frame, and the retry reuses the same key.
    h.server.failNext = 1;
    await h.snap().post();
    expect(h.snap().status).toMatchObject({ kind: "failed", retry: true });
    expect(h.snap().draft?.text).toBe("Retry me.");
    await h.snap().post();
    const posts = h.seen.filter((r) => r.method === "POST");
    expect(posts).toHaveLength(2);
    expect(posts[0]?.headers.get("Idempotency-Key")).toBe(key);
    expect(posts[1]?.headers.get("Idempotency-Key")).toBe(key);
    const root = h.state.comments[0];
    if (!root) throw new Error("root missing");
    // Replies survive proof loss too.
    h.snap().openReply(root.id);
    h.snap().editReply(root.id, "Reply survives.");
    h.snap().bindProof(null);
    expect(h.snap().replyDraft(root.id).text).toBe("Reply survives.");
    await h.snap().postReply(root.id);
    expect(h.state.comments.filter((c) => c.parentId === root.id)).toHaveLength(1);
  });

  test("a proof binds only from the displayed img, not a detached decode or stale event", () => {
    const shown = {
      version: 1,
      frame: 72,
      buildKey: "p:1",
      engineFingerprint: "motion-engine/1",
      url: "blob:proof",
    };
    const slot = { epoch: 3, version: 1, frame: 72, buildKey: "p:1", unsavedEdits: false };
    const bound: unknown[] = [];
    // Positive control: the current displayed image binds its exact frame.
    expect(confirmDisplayedProof(shown, slot, slot, (p) => bound.push(p))).toBe(true);
    expect(bound).toEqual([
      {
        version: 1,
        frame: 72,
        buildKey: "p:1",
        engineFingerprint: "motion-engine/1",
      },
    ]);
    // Stale events from an old epoch/frame/build or with unsaved edits never bind.
    for (const [candidate, current] of [
      [slot, { ...slot, epoch: 4 }],
      [slot, { ...slot, frame: 73 }],
      [slot, { ...slot, version: 2 }],
      [slot, { ...slot, buildKey: "p:2" }],
      [slot, { ...slot, unsavedEdits: true }],
      [{ ...slot, unsavedEdits: true }, slot],
    ] as const) {
      const fresh: unknown[] = [];
      expect(confirmDisplayedProof(shown, candidate, current, (p) => fresh.push(p))).toBe(false);
      expect(fresh).toEqual([]);
    }
    const source = readFileSync(new URL("./MotionProofFallback.tsx", import.meta.url), "utf8");
    expect(source).toContain("onLoad={() => reportLoad(ready, readyEpoch)}");
    expect(source).toContain("const unsavedEdits = (review?.editor.ops.length ?? 0) > 0;");
    expect(source).toContain(
      'active && typeof media?.frameProof === "function" && scene !== null && !unsavedEdits;',
    );
    expect(source).not.toMatch(/setState\(\{ status: "ready", shown \}\);\s*bindProof/);
  });

  test("proof-origin draft stays frame-only through proof loss, refresh and retry", async () => {
    const storage = memoryStorage();
    const first = proofHarness(failed, storage);
    const loader = first.source(async (frame) => first.proof(frame));
    await loader.request(72);
    first.h.snap().compose();
    first.h.snap().edit({ text: "Keep this frame only." });
    const key = first.h.snap().draft?.key ?? "";
    expect(first.h.snap().draft?.frameOnly).toBe(true);
    first.h.snap().bindProof(null);
    expect(first.h.snap().draft?.frameOnly).toBe(true);
    expect(first.h.snap().draft?.choices.map((c) => c.id)).toEqual(["frame"]);
    // Range controls stay guarded after the proof is gone.
    first.h.snap().setBounds(72, 80);
    first.h.snap().setRange({ start: 72, endExclusive: 80, reference: 72 });
    expect(first.h.snap().mark("out", 80)).toBe(false);
    expect(first.h.snap().draft?.range).toEqual({ start: 72, endExclusive: 73, reference: 72 });
    const composer = renderToStaticMarkup(
      <MotionReviewPanel review={first.h.snap()} filter="open" title="Sola" />,
    );
    expect(composer).toMatch(/type="checkbox"[^>]*disabled=""[^>]*>\s*Range/);
    expect(composer).toContain("Keep this frame only.");

    // A refresh loads the same frame-only draft and key; a split/range can't widen it.
    const second = proofHarness(failed, storage);
    expect(second.h.snap().draft).toMatchObject({
      frameOnly: true,
      text: "Keep this frame only.",
      key,
      range: { start: 72, endExclusive: 73, reference: 72 },
    });
    second.h.snap().setBounds(72, 90);
    expect(second.h.snap().draft?.range).toEqual({ start: 72, endExclusive: 73, reference: 72 });
    await second.h.snap().split();
    expect(second.h.snap().draft?.range).toEqual({ start: 72, endExclusive: 73, reference: 72 });
    // A failed post keeps the draft frame-only and the retry reuses the key and [72, 73).
    second.h.server.failNext = 1;
    await second.h.snap().post();
    expect(second.h.snap().status).toMatchObject({ kind: "failed", retry: true });
    expect(second.h.snap().draft?.frameOnly).toBe(true);
    await second.h.snap().post();
    const posts = second.h.seen.filter((r) => r.method === "POST");
    expect(posts).toHaveLength(2);
    for (const post of posts) {
      expect(post.headers.get("Idempotency-Key")).toBe(key);
      expect(post.body).toMatchObject({
        anchor: { startFrame: 72, endFrameExclusive: 73, target: { type: "frame" } },
      });
    }
  });

  test("direct submission sanitizes a corrupted frame-only draft to its own frame", async () => {
    const h = reviewHarness();
    const scene = reviewFilm();
    const geometry = testGeometry(scene);
    try {
      const draft = newDraft({
        prismId: PRISM_ID,
        version: 1,
        buildKey: "p:1",
        frame: 72,
        choices: [],
        frameOnly: true,
      });
      const corrupted = {
        ...draft,
        text: "Still only frame 72.",
        range: { start: 72, endExclusive: 80, reference: 72 },
      };
      const result = await sendDraft(h.api, scene, geometry, corrupted);
      expect(result.ok).toBe(true);
      const [post] = h.seen.filter((r) => r.method === "POST");
      expect(post?.headers.get("Idempotency-Key")).toBe(draft.key);
      expect(post?.body).toMatchObject({
        anchor: { startFrame: 72, endFrameExclusive: 73, target: { type: "frame" } },
      });
    } finally {
      geometry.dispose();
    }
  });

  test("a corrupted stored frame-only draft stays guarded across refresh and submission", async () => {
    const storage = memoryStorage();
    storage.setItem(
      `rantai.motion-review.draft:${PRISM_ID}`,
      JSON.stringify({
        key: "corrupted-key",
        prismId: PRISM_ID,
        version: 1,
        buildKey: "p:1",
        range: { start: 100, endExclusive: 130, reference: 110 },
        choices: [
          {
            id: "layer:reveal_label",
            label: "Can label",
            target: {
              type: "layer",
              layerId: "reveal_label",
              local: [0.5, 0.5],
              stage: [0.5, 0.5],
            },
          },
        ],
        choiceId: "layer:reveal_label",
        text: "Keep frame 110.",
        frameOnly: true,
        repin: null,
      }),
    );
    const h = reviewHarness({ engine: failed, storage });
    expect(h.snap().draft).toMatchObject({
      frameOnly: true,
      key: "corrupted-key",
      text: "Keep frame 110.",
    });
    h.snap().setBounds(100, 140);
    h.snap().setRange({ start: 100, endExclusive: 140, reference: 110 });
    expect(h.snap().mark("out", 130)).toBe(false);
    expect(h.snap().draft?.range).toEqual({ start: 100, endExclusive: 130, reference: 110 });
    await h.snap().split();
    expect(h.seen.filter((r) => r.method === "POST")).toHaveLength(0);
    expect(h.snap().draft?.range).toEqual({ start: 100, endExclusive: 130, reference: 110 });
    const html = renderToStaticMarkup(<MotionComposer review={h.snap()} />);
    expect(html).not.toContain('aria-label="Start in seconds"');
    expect(html).toContain("Keep frame 110.");
    await h.snap().post();
    const [post] = h.seen.filter((r) => r.method === "POST");
    expect(post?.headers.get("Idempotency-Key")).toBe("corrupted-key");
    expect(post?.body).toMatchObject({
      anchor: {
        startFrame: 110,
        endFrameExclusive: 111,
        target: { type: "frame" },
      },
    });
  });

  test("unsaved inspector edits clear and block saved-cut proof fallback", async () => {
    const { h, source, proof } = proofHarness();
    const loader = source(async (frame) => proof(frame));
    await loader.request(72);
    expect(h.snap().proof).not.toBeNull();
    h.snap().editor.toggleOpen();
    h.snap().editor.select("reveal_headline");
    h.snap().editor.setText("Unsaved edit.");
    expect(h.snap().proof).toBeNull();
    h.snap().bindProof({
      version: 1,
      frame: 72,
      buildKey: "p:1",
      engineFingerprint: engineFingerprint(),
    });
    expect(h.store.core.getSnapshot().proof).toBeNull();
    expect(h.snap().proof).toBeNull();
    h.snap().compose();
    expect(h.snap().draft).toBeNull();
    expect(h.state.notices.at(-1)).toBe("Save or discard your edits before commenting on a still.");
    // Positive control: discarding the edits allows a fresh confirmed proof.
    h.snap().editor.discard();
    h.snap().bindProof({
      version: 1,
      frame: 72,
      buildKey: "p:1",
      engineFingerprint: engineFingerprint(),
    });
    expect(h.snap().proof).not.toBeNull();
    h.snap().compose();
    expect(h.snap().draft?.frameOnly).toBe(true);
  });

  test("the fallback shows a loading poster until the confirmed still decodes", () => {
    testEngine();
    provideEngine(failed);
    const mediaWithProof: MotionMedia = {
      ...media,
      frameProof: async (frame) => ({
        bytes: PNG,
        version: 1,
        frame,
        engineFingerprint: engineFingerprint(),
      }),
    };
    const html = renderToStaticMarkup(
      <MotionProofFallback
        scene={reviewFilm()}
        version={1}
        buildKey="p:1"
        media={mediaWithProof}
        failureTitle="This film can't play in this browser"
        failureBody="The player didn't start, so it can't play or take new comments."
        onRetry={() => undefined}
      />,
    );
    expect(html).toContain("Loading the confirmed v1 frame…");
    expect(html).toContain(`src="${media.posterUrl}"`);
    expect(html).not.toContain("<canvas");
    expect(html).toContain('aria-label="Confirmed frame"');
    expect(html).toContain("Retry");
  });
});
