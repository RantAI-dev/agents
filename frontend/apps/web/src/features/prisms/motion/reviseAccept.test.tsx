import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { json } from "../../../lib/testing";
import { MotionPreview } from "./MotionPreview";
import { MotionRevisePanel } from "./MotionRevisePanel";
import { afterSlotKey, afterSlotReady } from "./compare";
import { provideEngine } from "./engine";
import { createHookHarness } from "./hookHarness";
import { proposalCompareBuildKey } from "./reviseStore";
import { acceptButton, acknowledge, afterProof, panel, ready, sent } from "./reviseTestKit";
import { proposalOf, proposalRoute } from "./testProposals";
import {
  PRISM_ID,
  placedRoot,
  readyIdentity,
  reviewFilm,
  reviewHarness,
  testEngine,
  versionOf,
} from "./testScenes";

beforeAll(() => provideEngine(testEngine()));
afterAll(() => provideEngine({ status: "loading" }));

describe("N05 acceptance waits for the presented candidate", () => {
  test("only a visible settled exact After slot of this build can acknowledge", () => {
    expect(afterSlotKey("b", 3, "digest-a")).not.toBe(afterSlotKey("b", 3, "digest-b"));
    const expected = { buildKey: "p:proposal:pr1", version: 3 };
    const slot = afterSlotKey(expected.buildKey, expected.version, "sha256:abc");
    const good = {
      status: "ready" as const,
      exact: true,
      pending: false,
      playing: false,
      buildKey: expected.buildKey,
      version: expected.version,
      slotKey: slot,
      generation: 1,
      frame: 72,
    };
    const bound = { ...expected, slotKey: slot, targetFrame: 72, durationFrames: 360 };
    expect(afterSlotReady(good, bound)).toBe(true);
    for (const bad of [
      { ...good, status: "loading" as const },
      { ...good, status: "failed" as const },
      { ...good, exact: false },
      { ...good, pending: true },
      { ...good, playing: true },
      { ...good, buildKey: "p:proposal:other" },
      { ...good, version: 4 },
      { ...good, slotKey: "other" },
      { ...good, generation: 0 },
      { ...good, frame: -1 },
      { ...good, frame: 360 },
    ]) {
      expect(afterSlotReady(bad, bound)).toBe(false);
    }
    // The initial frame 0 before the compare seek lands cannot acknowledge a requested change.
    expect(afterSlotReady({ ...good, frame: 0 }, { ...bound, targetFrame: 159 })).toBe(false);
    expect(afterSlotReady({ ...good, frame: 159 }, { ...bound, targetFrame: 159 })).toBe(true);
    expect(afterSlotReady({ ...good, frame: 360 }, { ...bound, targetFrame: 360 })).toBe(false);
    expect(afterSlotReady(good, { ...bound, generation: 2 })).toBe(false);
  });

  test("accept_waits_for_presented_candidate_digest", async () => {
    const h = await ready();
    const p = h.snap().revise.proposal;
    if (!p) throw new Error("proposal missing");
    expect(h.snap().revise.compare?.after.ok).toBe(true);
    expect(h.snap().revise.afterVerified).toBe(false);
    let html = panel(h);
    expect(acceptButton(html)).toContain('disabled=""');
    expect(html).toContain("Review the exact After frame in the comparison, then accept.");

    // Store submission is refused while only the parsed candidate exists.
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    expect(h.state.saved).toEqual([]);

    // Stalled, failed, wrong version/generation/digest/build or invisible After proof cannot ack.
    for (const patch of [
      { exact: false, visible: false },
      { exact: false, visible: true },
      { exact: true, visible: false },
      { generation: 0 },
      { frame: -1 },
      { nextVersion: 99 },
      { baseVersion: 1 },
      { proposalId: "other" },
      { candidateDigest: "sha256:stale" },
      { buildKey: "wrong" },
    ]) {
      h.snap().revise.acknowledgeAfter(afterProof(h, patch));
      expect(h.snap().revise.afterVerified).toBe(false);
      await h.snap().revise.accept();
      expect(sent(h, "POST", "/accept")).toHaveLength(0);
    }

    // Verified exact visible After permits one explicit accept.
    acknowledge(h);
    html = panel(h);
    expect(acceptButton(html)).not.toContain('disabled=""');
    h.snap().revise.toggleResolve("r1");
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(1);
    expect(h.state.saved).toEqual([3]);
    expect(h.snap().revise.afterVerified).toBe(false);

    // Replacing the proposal resets the acknowledgement and rejects the old candidate's proof.
    let currentId = "pr1";
    const baseRoute = proposalRoute({ polls: [proposalOf("ready")] });
    const replaced = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: (req) => {
        if (req.method === "POST" && req.path.endsWith("/motion/proposals")) {
          return json({ id: currentId, state: "queued", retryAfterMs: 800 }, 202);
        }
        if (
          req.method === "GET" &&
          req.path === `/v1/prisms/${PRISM_ID}/motion/proposals/${currentId}`
        ) {
          return json(
            proposalOf("ready", {
              id: currentId,
              candidateDigest: currentId === "pr1" ? "sha256:abc" : "sha256:def",
            }),
          );
        }
        return baseRoute(req);
      },
    });
    replaced.state.comments = [placedRoot("r1", "Say it warmer", { version: 2 })];
    replaced.snap().revise.toggle("r1");
    replaced.snap().revise.review();
    await replaced.snap().revise.submit();
    let off = replaced.store.attach();
    await replaced.tick();
    off();
    expect(replaced.snap().revise.afterVerified).toBe(false);
    const first = afterProof(replaced);
    replaced.snap().revise.acknowledgeAfter(first);
    expect(replaced.snap().revise.afterVerified).toBe(true);
    replaced.snap().revise.invalidateAfter(first.proposalId);
    expect(replaced.snap().revise.afterVerified).toBe(false);

    await replaced.snap().revise.restart();
    currentId = "pr2";
    if (!replaced.snap().revise.chosen.includes("r1")) replaced.snap().revise.toggle("r1");
    replaced.snap().revise.review();
    await replaced.snap().revise.submit();
    off = replaced.store.attach();
    await replaced.tick();
    off();
    expect(replaced.snap().revise.proposal?.id).toBe("pr2");
    expect(replaced.snap().revise.afterVerified).toBe(false);
    // The old candidate's proof no longer verifies the replacement.
    replaced.snap().revise.acknowledgeAfter(first);
    expect(replaced.snap().revise.afterVerified).toBe(false);
    await replaced.snap().revise.accept();
    expect(sent(replaced, "POST", "/accept")).toHaveLength(0);
    // Only the replacement's own digest and build key verify.
    replaced
      .snap()
      .revise.acknowledgeAfter(afterProof(replaced, { candidateDigest: "sha256:abc" }));
    expect(replaced.snap().revise.afterVerified).toBe(false);
    replaced.snap().revise.acknowledgeAfter(afterProof(replaced));
    expect(replaced.snap().revise.afterVerified).toBe(true);
  });

  test("leaving and invalidation reject a replayed proof, and only the active comparison can accept", async () => {
    const h = await ready();
    const p = h.snap().revise.proposal;
    if (!p) throw new Error("proposal missing");
    const good = afterProof(h);
    h.snap().revise.acknowledgeAfter(good);
    expect(h.snap().revise.afterVerified).toBe(true);
    // Leaving drops the proof immediately and ends the comparison session.
    h.snap().revise.leaveCompare();
    expect(h.snap().revise.comparing).toBe(false);
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.invalidateAfter(good.proposalId, good.generation);
    h.snap().revise.acknowledgeAfter(good);
    expect(h.snap().revise.afterVerified).toBe(false);
    // Even a proof carrying the current (inactive) epoch cannot arm a left comparison.
    const inactive = afterProof(h);
    h.snap().revise.acknowledgeAfter(inactive);
    expect(h.snap().revise.afterVerified).toBe(false);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    // Reopening is a new epoch: the old proof cannot replay, a fresh one can, and accept then posts.
    h.snap().revise.showCompare();
    expect(h.snap().revise.compare?.slotEpoch).not.toBe(good.slotEpoch);
    h.snap().revise.acknowledgeAfter(good);
    expect(h.snap().revise.afterVerified).toBe(false);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    const fresh = afterProof(h);
    expect(fresh.slotEpoch).not.toBe(good.slotEpoch);
    h.snap().revise.acknowledgeAfter(fresh);
    expect(h.snap().revise.afterVerified).toBe(true);
    // A hidden comparison invalidates immediately; replaying the old epoch fails after it returns.
    h.snap().revise.setCompareVisible(false);
    expect(h.snap().revise.afterVerified).toBe(false);
    expect(panel(h)).toMatch(/<button[^>]*disabled=""[^>]*>Accept as v3/);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    h.snap().revise.acknowledgeAfter(fresh);
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter(afterProof(h));
    expect(h.snap().revise.afterVerified).toBe(false);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    h.snap().revise.setCompareVisible(true);
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter(fresh);
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter(afterProof(h));
    expect(h.snap().revise.afterVerified).toBe(true);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(1);
  });

  test("a proof must name the exact candidate slot and a concurrent accept posts once", async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const base = proposalRoute({ polls: [proposalOf("ready")] });
    const h = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: (req) => {
        if (req.method === "POST" && req.path.endsWith("/accept")) {
          return gate.then(() => json(versionOf(3), 201));
        }
        return base(req);
      },
    });
    h.state.comments = [placedRoot("r1", "Say it warmer", { version: 2 })];
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    const off = h.store.attach();
    await h.tick();
    off();
    // Missing and wrong slot keys never verify; the exact slot one does.
    const { slotKey: _omitted, ...withoutSlot } = afterProof(h);
    h.snap().revise.acknowledgeAfter(withoutSlot as ReturnType<typeof afterProof>);
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter({
      ...afterProof(h),
      slotKey: "p:proposal:other:3:sha256:abc",
    });
    expect(h.snap().revise.afterVerified).toBe(false);
    const good = afterProof(h);
    h.snap().revise.acknowledgeAfter(good);
    expect(h.snap().revise.afterVerified).toBe(true);
    // Two barrier-synchronized accept calls share one idempotency key and one POST.
    const pair = Promise.all([h.snap().revise.accept(), h.snap().revise.accept()]);
    release();
    await pair;
    expect(sent(h, "POST", "/accept")).toHaveLength(1);
    expect(h.state.saved).toEqual([3]);
  });

  test("a hidden comparison tab cannot arm acceptance or clear an open draft", async () => {
    const h = await ready();
    h.snap().bindFreeze(() => ({ version: 2, buildKey: "p:2", frame: 72 }));
    h.snap().compose();
    h.snap().edit({ text: "Keep this draft through the tab switch." });
    const key = h.snap().draft?.key ?? "missing";
    expect(key).not.toBe("missing");
    const base = h.snap();
    const visible: boolean[] = [];
    const verified: unknown[] = [];
    const review = {
      ...base,
      revise: {
        ...base.revise,
        setCompareVisible: (on: boolean) => {
          visible.push(on);
          base.revise.setCompareVisible(on);
        },
        acknowledgeAfter: (proof: Parameters<typeof base.revise.acknowledgeAfter>[0]) => {
          verified.push(proof);
          base.revise.acknowledgeAfter(proof);
        },
      },
    };
    const body = JSON.stringify(reviewFilm());
    const identity = readyIdentity(2);
    const priorDocument = (globalThis as unknown as { document?: unknown }).document;
    (globalThis as unknown as { document?: unknown }).document = {
      activeElement: null,
      body: {},
    };
    try {
      const hidden = createHookHarness(MotionPreview, {
        body,
        title: "Sola",
        prismId: PRISM_ID,
        version: 2,
        review,
        motionIdentity: identity,
        contentSha256: identity.sourceSha256,
        active: false,
      });
      await hidden.flush();
      expect(visible).toContain(false);
      expect(verified).toEqual([]);
      expect(h.snap().revise.afterVerified).toBe(false);
      expect(h.snap().draft?.text).toBe("Keep this draft through the tab switch.");
      expect(h.snap().draft?.key).toBe(key);
      hidden.unmount();
      // Positive control: a visible comparison reports itself visible and the store is not fenced.
      const shown = createHookHarness(MotionPreview, {
        body,
        title: "Sola",
        prismId: PRISM_ID,
        version: 2,
        review: base,
        motionIdentity: identity,
        contentSha256: identity.sourceSha256,
        active: true,
      });
      await shown.flush();
      expect(base.revise.comparing).toBe(true);
      acknowledge(h);
      expect(h.snap().revise.afterVerified).toBe(true);
      shown.unmount();
      await Promise.resolve();
    } finally {
      (globalThis as unknown as { document?: unknown }).document = priorDocument;
    }
  });

  test("proofs bind the displayed slot, valid frame range and current generation", async () => {
    const h = await ready();
    const p = h.snap().revise.proposal;
    if (!p) throw new Error("proposal missing");
    const good = afterProof(h, { generation: 4, frame: 72 });
    // Wrong slot key, out-of-range frame and stale positive generation are rejected.
    h.snap().revise.acknowledgeAfter({ ...good, slotKey: "wrong-slot" });
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter(afterProof(h, { generation: 4, frame: 360 }));
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter(good);
    expect(h.snap().revise.afterVerified).toBe(true);
    // A reload of this candidate raises the generation floor: the older positive generation is stale.
    h.snap().revise.invalidateAfter(p.id, 5);
    expect(h.snap().revise.afterVerified).toBe(false);
    h.snap().revise.acknowledgeAfter(good);
    expect(h.snap().revise.afterVerified).toBe(false);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    // A pending repaint invalidates the acknowledgement but the same generation can verify again.
    h.snap().revise.invalidateAfter(p.id);
    expect(h.snap().revise.afterVerified).toBe(false);
    // Positive control: the current generation of the same visible exact candidate verifies.
    h.snap().revise.acknowledgeAfter(afterProof(h, { generation: 5, frame: 72 }));
    expect(h.snap().revise.afterVerified).toBe(true);
    await h.snap().revise.accept();
    expect(sent(h, "POST", "/accept")).toHaveLength(1);
  });
});
