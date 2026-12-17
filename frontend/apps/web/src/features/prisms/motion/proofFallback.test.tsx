import { afterAll, afterEach, beforeEach, describe, expect, test } from "bun:test";
import type { InviteMotionDto, PrismDetailDto } from "@rantai/api-client";
import { engineFingerprint } from "@rantai/motion-engine";
import { useSyncExternalStore } from "react";
import { errorEnvelope, json, mockApi } from "../../../lib/testing";
import { PrismCanvas } from "../PrismCanvas";
import { PrismPreview } from "../PrismPreview";
import { MotionPreview } from "./MotionPreview";
import { MotionProofFallback } from "./MotionProofFallback";
import { type EngineState, provideEngine } from "./engine";
import { createHookHarness, findElement } from "./hookHarness";
import { InviteMotionReview } from "./invite/InviteMotionReview";
import { inviteMedia } from "./invite/inviteReview";
import { motionMedia } from "./media";
import { proofFingerprint } from "./proof";
import {
  PRISM_ID,
  memoryStorage,
  readyIdentity,
  reviewFilm,
  reviewHarness,
  settle,
  testEngine,
  versionOf,
} from "./testScenes";

const failed: EngineState = { status: "failed", code: "engine_unavailable" };
const body = JSON.stringify(reviewFilm());
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 4, 5, 6]);
const FINGERPRINT = "motion-engine/1";

interface DecodeGlobals {
  createObjectURL?: unknown;
  revokeObjectURL?: unknown;
  Image?: unknown;
}
const globals = globalThis as unknown as {
  Image?: unknown;
  URL: DecodeGlobals;
};

class FakeImage {
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  naturalWidth = 1;
  complete = false;
  private source = "";
  set src(value: string) {
    this.source = value;
    queueMicrotask(() => {
      this.complete = true;
      this.onload?.();
    });
  }
  get src() {
    return this.source;
  }
  decode() {
    return Promise.resolve();
  }
}

let prior: { create: unknown; revoke: unknown; image: unknown } | null = null;

beforeEach(() => {
  prior = {
    create: globals.URL.createObjectURL,
    revoke: globals.URL.revokeObjectURL,
    image: globals.Image,
  };
  globals.URL.createObjectURL = () => "blob:proof";
  globals.URL.revokeObjectURL = () => undefined;
  globals.Image = FakeImage;
});

afterEach(() => {
  if (!prior) return;
  globals.URL.createObjectURL = prior.create;
  globals.URL.revokeObjectURL = prior.revoke;
  globals.Image = prior.image;
  prior = null;
});

afterAll(() => provideEngine({ status: "loading" }));

function proofApi(versionOfFrame: (path: string) => number, fingerprint = FINGERPRINT) {
  return mockApi((req) => {
    const match = /\/frames\/(\d+)$/.exec(req.path);
    if (req.method !== "GET" || !match) return errorEnvelope(404, "not_found", "x");
    const frame = Number(match[1]);
    return new Response(PNG, {
      status: 200,
      headers: {
        "Content-Type": "image/png",
        "X-Motion-Version": String(versionOfFrame(req.path)),
        "X-Motion-Frame": String(frame),
        "X-Motion-Engine-Fingerprint": fingerprint,
      },
    });
  });
}

function Host({
  store,
  mediaFor,
  version,
  buildKey,
}: {
  store: ReturnType<typeof reviewHarness>["store"];
  mediaFor: () => ReturnType<typeof motionMedia>;
  version: number;
  buildKey: string;
}) {
  const review = useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot);
  return (
    <MotionProofFallback
      scene={reviewFilm()}
      version={version}
      buildKey={buildKey}
      media={mediaFor()}
      savedEngineFingerprint={FINGERPRINT}
      review={review}
      failureTitle="This film can't play in this browser"
      failureBody="The player didn't start."
    />
  );
}

describe("N11 stable fallback identity across equivalent rerenders", () => {
  test("member and invite media keep one request and a durable confirmed proof; builds clear", async () => {
    for (const kind of ["member", "invite"] as const) {
      const { api, seen } = proofApi(() => 1);
      const h = reviewHarness({ engine: failed, storage: memoryStorage() });
      const mediaFor = () =>
        kind === "member" ? motionMedia(api, PRISM_ID, 1) : inviteMedia(api, "invite-token", 1);
      const harness = createHookHarness(Host, {
        store: h.store,
        mediaFor,
        version: 1,
        buildKey: "p:1",
      });
      await settle();
      await harness.flush();
      const requests = () => seen.filter((r) => r.path.includes("/frames/")).length;
      expect(requests()).toBe(1);
      const img = findElement(harness.tree, (el) => el.type === "img" && "onLoad" in el.props);
      expect(img).not.toBeNull();
      const onLoad = img?.props.onLoad as () => void;
      onLoad();
      await harness.flush();
      expect(h.snap().proof).toEqual({
        version: 1,
        frame: 0,
        buildKey: "p:1",
        engineFingerprint: FINGERPRINT,
      });
      // Equivalent parent rerenders (new media object each time) keep the proof and request count.
      for (let i = 0; i < 3; i++) {
        harness.rerender({ store: h.store, mediaFor, version: 1, buildKey: "p:1" });
        await harness.flush();
      }
      expect(requests()).toBe(1);
      expect(h.snap().proof).not.toBeNull();
      expect(harness.tree).not.toBeNull();
      harness.unmount();
      expect(h.snap().proof).toBeNull();
    }
  });

  test("a changed build clears the old proof, ignores its stale onLoad and binds only the new frame", async () => {
    const { api, seen } = proofApi((path) => (path.includes("/versions/2/") ? 2 : 1));
    const h = reviewHarness({
      engine: failed,
      storage: memoryStorage(),
      versions: [versionOf(1), versionOf(2)],
    });
    const mediaFor = (version: number) => () => motionMedia(api, PRISM_ID, version);
    const harness = createHookHarness(Host, {
      store: h.store,
      mediaFor: mediaFor(1),
      version: 1,
      buildKey: "p:1",
    });
    await settle();
    await harness.flush();
    const oldImg = findElement(harness.tree, (el) => el.type === "img" && "onLoad" in el.props);
    const oldOnLoad = oldImg?.props.onLoad as () => void;
    oldOnLoad();
    await harness.flush();
    expect(h.snap().proof?.version).toBe(1);

    // Version 2 is a new build: old proof is cleared immediately and a stale callback cannot re-bind it.
    h.state.version = 2;
    h.snap();
    harness.rerender({
      store: h.store,
      mediaFor: mediaFor(2),
      version: 2,
      buildKey: "p:2",
    });
    await harness.flush();
    expect(h.snap().proof).toBeNull();
    oldOnLoad();
    await harness.flush();
    expect(h.snap().proof).toBeNull();
    expect(seen.filter((r) => r.path.includes("/frames/")).length).toBe(2);
    const newImg = findElement(harness.tree, (el) => el.type === "img" && "onLoad" in el.props);
    expect(newImg).not.toBeNull();
    (newImg?.props.onLoad as () => void)();
    await harness.flush();
    expect(h.snap().proof).toEqual({
      version: 2,
      frame: 0,
      buildKey: "p:2",
      engineFingerprint: FINGERPRINT,
    });
    // The confirmed frame still posts one frame-only comment with no coordinates.
    h.snap().compose();
    h.snap().edit({ text: "Only this frame." });
    await h.snap().post();
    const posts = h.seen.filter((r) => r.method === "POST");
    expect(posts).toHaveLength(1);
    expect(posts[0]?.body).toMatchObject({
      version: 2,
      anchor: {
        startFrame: 0,
        endFrameExclusive: 1,
        target: { type: "frame" },
      },
    });
    harness.unmount();
  });

  test("a hidden tab never requests or binds a frame proof; showing the tab does", async () => {
    const { api, seen } = proofApi(() => 1);
    provideEngine(failed);
    const hidden = createHookHarness(MotionPreview, {
      body,
      title: "Sola",
      prismId: PRISM_ID,
      version: 1,
      media: motionMedia(api, PRISM_ID, 1),
      savedEngineFingerprint: FINGERPRINT,
      active: false,
    });
    await settle();
    await hidden.flush();
    expect(seen.filter((r) => r.path.includes("/frames/")).length).toBe(0);
    expect(findElement(hidden.tree, (el) => el.type === "img" && "onLoad" in el.props)).toBeNull();
    hidden.unmount();
    const shown = createHookHarness(MotionPreview, {
      body,
      title: "Sola",
      prismId: PRISM_ID,
      version: 1,
      media: motionMedia(api, PRISM_ID, 1),
      savedEngineFingerprint: FINGERPRINT,
      active: true,
    });
    await settle();
    await shown.flush();
    expect(seen.filter((r) => r.path.includes("/frames/")).length).toBe(1);
    expect(
      findElement(shown.tree, (el) => el.type === "img" && "onLoad" in el.props),
    ).not.toBeNull();
    shown.unmount();
  });

  test("PrismPreview forwards active=false so a hidden member preview never requests a proof", async () => {
    const { api, seen } = proofApi(() => 1);
    provideEngine(failed);
    const hidden = createHookHarness(PrismPreview, {
      kind: "motion",
      title: "Sola",
      body,
      prismId: PRISM_ID,
      version: 1,
      api,
      active: false,
    });
    await settle();
    await hidden.flush();
    expect(seen.filter((r) => r.path.includes("/frames/")).length).toBe(0);
    hidden.unmount();
    const shown = createHookHarness(PrismPreview, {
      kind: "motion",
      title: "Sola",
      body,
      prismId: PRISM_ID,
      version: 1,
      api,
      active: true,
    });
    await settle();
    await shown.flush();
    expect(seen.filter((r) => r.path.includes("/frames/")).length).toBe(1);
    shown.unmount();
  });

  test("a late proof response from a previous build cannot replace the new build", async () => {
    let releaseOld: () => void = () => undefined;
    const oldGate = new Promise<void>((resolve) => {
      releaseOld = resolve;
    });
    const { api } = mockApi(async (req) => {
      const match = /\/frames\/(\d+)$/.exec(req.path);
      if (!match) return errorEnvelope(404, "not_found", "x");
      const version = req.path.includes("/versions/1/") ? 1 : 2;
      if (version === 1) await oldGate;
      return new Response(PNG, {
        status: 200,
        headers: {
          "Content-Type": "image/png",
          "X-Motion-Version": String(version),
          "X-Motion-Frame": "0",
          "X-Motion-Engine-Fingerprint": FINGERPRINT,
        },
      });
    });
    const h = reviewHarness({
      engine: failed,
      storage: memoryStorage(),
      versions: [versionOf(1), versionOf(2)],
    });
    const mediaFor = (version: number) => () => motionMedia(api, PRISM_ID, version);
    const harness = createHookHarness(Host, {
      store: h.store,
      mediaFor: mediaFor(1),
      version: 1,
      buildKey: "p:1",
    });
    await settle();
    await harness.flush();
    h.state.version = 2;
    h.snap();
    harness.rerender({ store: h.store, mediaFor: mediaFor(2), version: 2, buildKey: "p:2" });
    await settle();
    await harness.flush();
    const fresh = findElement(harness.tree, (el) => el.type === "img" && "onLoad" in el.props);
    expect(fresh?.props.alt).toBe("Confirmed frame 0 of v2");
    (fresh?.props.onLoad as () => void)();
    await harness.flush();
    expect(h.snap().proof?.version).toBe(2);
    releaseOld();
    await settle();
    await harness.flush();
    const stale = findElement(harness.tree, (el) => el.type === "img" && "onLoad" in el.props);
    expect(stale?.props.alt).toBe("Confirmed frame 0 of v2");
    expect(h.snap().proof?.version).toBe(2);
    harness.unmount();
  });

  test("saved proof fingerprint verifies when the running engine differs", async () => {
    testEngine();
    const running = engineFingerprint();
    const saved = "motion-engine/777";
    expect(saved).not.toBe(running);
    expect(proofFingerprint(saved, () => running)()).toBe(saved);
    expect(proofFingerprint(null, () => running)()).toBe(running);
    expect(proofFingerprint("bad", () => running)()).toBe(running);
    expect(
      proofFingerprint(null, () => {
        throw new Error("no wasm");
      })(),
    ).toBeNull();
    provideEngine(failed);
    // Positive control: a proof signed by the saved build verifies even though the running engine differs.
    const good = proofApi(() => 1, saved);
    const harness = createHookHarness(MotionPreview, {
      body,
      title: "Sola",
      prismId: PRISM_ID,
      version: 1,
      media: motionMedia(good.api, PRISM_ID, 1),
      savedEngineFingerprint: saved,
    });
    await settle();
    await harness.flush();
    expect(good.seen.filter((r) => r.path.includes("/frames/")).length).toBe(1);
    const img = findElement(harness.tree, (el) => el.type === "img" && "onLoad" in el.props);
    expect(img).not.toBeNull();
    harness.unmount();
    // Negative: a proof signed by the running engine is refused when the saved build differs.
    const wrong = proofApi(() => 1, running);
    const refused = createHookHarness(MotionPreview, {
      body,
      title: "Sola",
      prismId: PRISM_ID,
      version: 1,
      media: motionMedia(wrong.api, PRISM_ID, 1),
      savedEngineFingerprint: saved,
    });
    await settle();
    await refused.flush();
    expect(findElement(refused.tree, (el) => el.type === "img" && "onLoad" in el.props)).toBeNull();
    refused.unmount();
  });

  test("PrismCanvas carries the version identity fingerprint through to the player", async () => {
    testEngine();
    const running = engineFingerprint();
    const saved = "motion-engine/777";
    expect(saved).not.toBe(running);
    const identity = readyIdentity(1, { engineFingerprint: saved });
    const version = {
      ...versionOf(1),
      motionIdentity: identity,
      contentSha256: identity.sourceSha256,
    };
    const detail: PrismDetailDto = {
      prism: {
        id: PRISM_ID,
        title: "Sola",
        kind: "motion",
        latestVersion: 1,
        createdAt: "",
      },
      versions: [version],
    };
    provideEngine(failed);
    const proof = proofApi(() => 1, saved);
    const canvas = createHookHarness(PrismCanvas, {
      api: proof.api,
      detail,
      selected: 1,
      onSelect: () => undefined,
      mode: "pane",
      initialViewport: "desktop",
    });
    await settle();
    await canvas.flush();
    const loaded = findElement(
      canvas.tree,
      (el) =>
        el.type === "img" && typeof el.props.src === "string" && el.props.src.startsWith("blob:"),
    );
    expect(loaded).not.toBeNull();
    canvas.unmount();
  });

  test("InviteMotionReview passes the shown invite fingerprint to the layout player", async () => {
    testEngine();
    const running = engineFingerprint();
    const saved = "motion-engine/778";
    expect(saved).not.toBe(running);
    const identity = readyIdentity(2, { engineFingerprint: saved });
    const invite: InviteMotionDto = {
      title: "Spring launch",
      version: 2,
      body,
      invitedEmail: "reviewer@example.com",
      motionIdentity: identity,
    };
    provideEngine(failed);
    const { api } = mockApi((req) => {
      if (req.method === "GET" && req.path === "/s/invite/tok/motion") {
        return json(invite, 200);
      }
      if (req.method === "GET" && req.path.includes("/comments")) {
        return json({ data: [], nextCursor: null }, 200);
      }
      const match = /\/motion\/frames\/(\d+)$/.exec(req.path);
      if (req.method === "GET" && match) {
        return new Response(PNG, {
          status: 200,
          headers: {
            "Content-Type": "image/png",
            "X-Motion-Version": "2",
            "X-Motion-Frame": match[1] ?? "0",
            "X-Motion-Engine-Fingerprint": saved,
          },
        });
      }
      return errorEnvelope(404, "not_found", "x");
    });
    const harness = createHookHarness(InviteMotionReview, { api, token: "tok" });
    await settle();
    await harness.flush();
    const loaded = findElement(
      harness.tree,
      (el) =>
        el.type === "img" && typeof el.props.src === "string" && el.props.src.startsWith("blob:"),
    );
    expect(loaded).not.toBeNull();
    harness.unmount();
  });
});
