import { afterEach, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json } from "../../../lib/testing";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { MotionRevisePanel } from "./MotionRevisePanel";
import { afterSlotKey, afterSlotReady } from "./compare";
import { proposalCompareBuildKey } from "./reviseStore";
import { ALL_ON, resetMotionSwitches } from "./switches";
import { type ProposalScript, proposalOf, proposalRoute } from "./testProposals";
import { PRISM_ID, placedRoot, reviewHarness, settle, versionOf } from "./testScenes";

function revising(script: Partial<ProposalScript> = {}, opts: { version?: number } = {}) {
  const h = reviewHarness({
    versions: [versionOf(1), versionOf(2)],
    version: opts.version ?? 2,
    route: proposalRoute({ polls: [proposalOf("ready")], ...script }),
  });
  h.state.comments = [
    placedRoot("r1", "Say it warmer", { version: 2, layerId: "reveal_headline" }),
    placedRoot("r2", "Bluer can", { version: 2, layerId: "reveal_can" }),
  ];
  return h;
}

const panel = (h: ReturnType<typeof revising>) =>
  renderToStaticMarkup(<MotionRevisePanel review={h.snap()} />);
const sent = (h: ReturnType<typeof revising>, method: string, part: string) =>
  h.seen.filter((r) => r.method === method && r.path.includes(part));

describe("choosing notes for the agent", () => {
  test("up to eight open, placed notes on the latest version; every refusal says why", () => {
    const h = revising();
    h.state.comments = [
      ...Array.from({ length: 9 }, (_, i) => placedRoot(`n${i}`, `Note ${i}`, { version: 2 })),
      placedRoot("done", "Old", { version: 2, status: "resolved" }),
      { ...placedRoot("fresh", "Unsynced", { version: 2 }), placements: [], revision: 1 },
    ];
    for (let i = 0; i < 9; i++) h.snap().revise.toggle(`n${i}`);
    const { revise } = h.snap();
    expect(revise.chosen).toHaveLength(8);
    expect(revise.blockOf("n8")).toBe("Up to 8 notes per request");
    expect(h.state.notices.at(-1)).toBe("Up to 8 notes per request.");
    expect(revise.blockOf("done")).toBe("Resolved notes can't be sent");
    expect(revise.blockOf("fresh")).toBe("Refresh to include this note");

    const html = renderToStaticMarkup(
      <MotionReviewPanel review={h.snap()} filter="open" title="Sola" />,
    );
    expect(html).toContain("8 notes selected");
    expect(html).toContain('title="Up to 8 notes per request"');
    expect(html).toContain("Up to 8 notes per request.</span>");

    h.snap().revise.toggle("n0");
    expect(h.snap().revise.blockOf("n8")).toBeNull();
  });

  test("an older version can't start a request, and a selection never follows a version switch", () => {
    const h = revising({}, { version: 1 });
    expect(h.snap().revise.blockOf("r1")).toBe("Edits start from the latest version");
    const latest = revising();
    latest.snap().revise.toggle("r1");
    expect(latest.snap().revise.chosen).toEqual(["r1"]);
    latest.state.version = 1;
    expect(latest.snap().revise.chosen).toEqual([]);
  });

  test("confirmation names the notes, what may change and every extra permission", () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    let html = panel(h);
    expect(h.snap().revise.stage).toBe("confirm");
    expect(html).toContain("Say it warmer");
    expect(html).not.toContain("Bluer can");
    expect(html).toContain("Only the pinned layer and its shot");
    expect(html).toContain("Text, style and motion only.");
    h.snap().revise.setScope("film");
    h.snap().revise.setApproval("duration", true);
    html = panel(h);
    expect(html).toContain("Anything in the film the notes need");
    expect(html).toContain("and it may change shot lengths.");
    expect(html).toContain('maxLength="2000"');
  });
});

describe("the request and its preview", () => {
  test("sends the observed revisions once, polls at the server's pace and shows progress", async () => {
    const h = revising({
      polls: [proposalOf("generating"), proposalOf("validating"), proposalOf("ready")],
    });
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    h.snap().revise.setInstruction("  Keep it short ");
    const off = h.store.attach();
    await h.snap().revise.submit();

    const [create] = sent(h, "POST", "/motion/proposals");
    expect(create?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(create?.body).toEqual({
      expectedBaseVersion: 2,
      threads: [{ rootId: "r1", threadRevision: 1, placementRevision: 1 }],
      scope: "target_in_scene",
      allowDurationChange: false,
      allowAssetReplacement: false,
      allowReparenting: false,
      instruction: "Keep it short",
    });

    expect(h.snap().revise.stage).toBe("working");
    expect(h.state.timers.map((t) => t.ms)).toEqual([800]);
    expect(panel(h)).toContain("Waiting for the agent…");
    await h.tick();
    expect(panel(h)).toContain("The agent is writing edits…");
    await h.tick();
    expect(h.snap().revise.proposal?.state).toBe("validating");
    await h.tick();
    off();

    const { revise } = h.snap();
    expect(revise.stage).toBe("ready");
    expect([...revise.resolve]).toEqual(["r1"]);
    expect(revise.compare?.after.ok).toBe(true);
    expect(revise.compare?.frames).toEqual([[0, 120]]);
    expect(revise.compare?.nextVersion).toBe(3);
    const html = panel(h);
    expect(html).toContain("Accept as v3");
    expect(html).toContain("Addressed");
    expect(html).toContain("Needs an answer");
    expect(html).toContain("Which blue?");
    expect(html).toContain("Headline · Reveal");
    expect(h.state.notices).toContain("Preview ready. Compare Before and After.");
  });

  test.each([
    ["failed", "The agent couldn&#x27;t make a valid edit"],
    ["needs_input", "The agent needs a decision first"],
    ["expired", "This preview expired"],
    ["stale", "The film or a note changed"],
  ])("a %s proposal ends honestly, with no way to accept it", async (state, title) => {
    const h = revising({
      polls: [proposalOf(state, { diagnostics: ["operations[0].text: too long"] })],
    });
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    const off = h.store.attach();
    await h.tick();
    off();
    expect(h.snap().revise.stage).toBe("ended");
    expect(h.snap().revise.compare).toBeNull();
    const html = panel(h);
    expect(html).toContain(title);
    expect(html).toContain("operations[0].text: too long");
    expect(html).not.toContain("Accept as");
    h.snap().revise.backToSelection();
    expect(h.snap().revise.stage).toBe("select");
    expect(h.snap().revise.chosen).toEqual(["r1"]);
  });

  test("a failed run never shows a stale outcome as Addressed; needs input keeps its questions", async () => {
    const stale = [
      { rootId: "r1", result: "addressed", summary: "Reworded the headline." },
      { rootId: "r2", result: "clarify", summary: "Which blue? Two are in the brand kit." },
    ];
    for (const [state, kept] of [
      ["failed", false],
      ["needs_input", true],
    ] as const) {
      const h = revising({ polls: [proposalOf(state, { outcomes: stale })] });
      h.snap().revise.toggle("r1");
      h.snap().revise.review();
      await h.snap().revise.submit();
      const off = h.store.attach();
      await h.tick();
      off();
      const html = panel(h);
      expect(html).not.toContain("Addressed");
      expect(html).not.toContain("Reworded the headline.");
      expect(html.includes("Which blue?")).toBe(kept);
      expect(h.snap().revise.proposal?.outcomes.length).toBe(kept ? 1 : 0);
    }
  });

  test("a lost connection while creating retries with the same key", async () => {
    let fail = true;
    const route = proposalRoute({ polls: [proposalOf("ready")] });
    const h = reviewHarness({
      versions: [versionOf(1), versionOf(2)],
      version: 2,
      route: (req) => {
        if (fail && req.method === "POST" && req.path.endsWith("/proposals")) {
          fail = false;
          return errorEnvelope(503, "internal", "x");
        }
        return route(req);
      },
    });
    h.state.comments = [placedRoot("r1", "Say it warmer", { version: 2 })];
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    expect(h.snap().revise.problem).toEqual({ kind: "offline" });
    expect(panel(h)).toContain("Couldn&#x27;t reach the server.");
    await h.snap().revise.submit();
    const keys = sent(h, "POST", "/motion/proposals").map((r) => r.headers.get("Idempotency-Key"));
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1] as string);
    expect(h.snap().revise.stage).toBe("working");
  });

  test("a newer version stops the request and offers to start from it, never retargeting", async () => {
    const h = revising({ createError: errorEnvelope(409, "prism_conflict", "x") });
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    expect(h.snap().revise.stage).toBe("confirm");
    expect(h.snap().revise.problem).toEqual({ kind: "newer" });
    expect(panel(h)).toContain("Start from the latest version");
    expect(sent(h, "POST", "/motion/proposals")).toHaveLength(1);
    await h.snap().revise.restart();
    expect(h.state.showLatest).toBe(1);
    expect(h.snap().revise.stage).toBe("select");
  });

  test("a note that moved since it was chosen sends the person back to the notes", async () => {
    const h = revising({ createError: errorEnvelope(409, "conflict", "x") });
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    expect(h.snap().revise.problem).toEqual({ kind: "changed" });
    expect(panel(h)).toContain("A note changed.");
  });
});

async function ready(script: Partial<ProposalScript> = {}) {
  const h = revising(script);
  h.snap().revise.toggle("r1");
  h.snap().revise.review();
  await h.snap().revise.submit();
  const off = h.store.attach();
  await h.tick();
  off();
  expect(h.snap().revise.stage).toBe("ready");
  return h;
}

function afterProof(h: ReturnType<typeof revising>, patch: Record<string, unknown> = {}) {
  const p = h.snap().revise.proposal;
  const compare = h.snap().revise.compare;
  if (!p || !compare) throw new Error("proposal not ready");
  const buildKey = proposalCompareBuildKey(PRISM_ID, p.id);
  return {
    proposalId: p.id,
    candidateDigest: compare.candidateDigest,
    baseVersion: compare.baseVersion,
    nextVersion: compare.nextVersion,
    buildKey,
    slotKey: afterSlotKey(buildKey, compare.nextVersion, compare.candidateDigest),
    generation: 1,
    frame: 0,
    exact: true,
    visible: true,
    ...patch,
  };
}

function acknowledge(h: ReturnType<typeof revising>) {
  h.snap().revise.acknowledgeAfter(afterProof(h));
  expect(h.snap().revise.afterVerified).toBe(true);
}

const acceptButton = (html: string) => html.match(/<button[^>]*>Accept as v3<\/button>/)?.[0] ?? "";

describe("accepting or discarding a preview", () => {
  test("accept sends the base, the digest and only the notes chosen to resolve", async () => {
    const h = await ready();
    acknowledge(h);
    h.snap().revise.toggleResolve("r1");
    expect(panel(h)).toContain("No notes will be resolved.");
    h.snap().revise.toggleResolve("r1");
    await h.snap().revise.accept();
    const [accept] = sent(h, "POST", "/accept");
    expect(accept?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(accept?.body).toEqual({
      expectedBaseVersion: 2,
      candidateDigest: "sha256:abc",
      resolveRootIds: ["r1"],
    });
    expect(h.state.saved).toEqual([3]);
    expect(h.state.notices.at(-1)).toBe("Saved v3.");
    expect(h.snap().revise.stage).toBe("select");
  });

  test("a refused accept keeps the comparison, explains, and restarts only when asked", async () => {
    const h = await ready({ acceptError: errorEnvelope(409, "prism_conflict", "x") });
    acknowledge(h);
    await h.snap().revise.accept();
    expect(h.state.saved).toEqual([]);
    expect(h.snap().revise.stage).toBe("ready");
    const html = panel(h);
    expect(html).toContain("There&#x27;s a newer version.");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>Accept as v3/);
    await h.snap().revise.restart();
    expect(sent(h, "DELETE", "/motion/proposals/pr1")).toHaveLength(1);
    expect(h.state.showLatest).toBe(1);
  });

  test("leaving the comparison keeps the candidate, draft and discussion; reopening and discard work", async () => {
    const h = await ready();
    const proposal = h.snap().revise.proposal;
    h.snap().bindFreeze(() => ({ version: 2, buildKey: "p:2", frame: 72 }));
    h.snap().compose();
    h.snap().edit({ text: "Keep this note open." });
    const key = h.snap().draft?.key ?? "";
    const comments = h.state.comments.length;
    const p = proposal;
    if (!p) throw new Error("proposal missing");

    h.snap().revise.leaveCompare();
    expect(h.snap().revise.comparing).toBe(false);
    expect(h.snap().revise.stage).toBe("ready");
    expect(h.snap().revise.proposal).toBe(p);
    expect(h.snap().draft?.text).toBe("Keep this note open.");
    expect(h.snap().draft?.key).toBe(key);
    expect(h.state.comments).toHaveLength(comments);
    expect(h.state.saved).toEqual([]);
    expect(sent(h, "POST", "/accept")).toHaveLength(0);
    expect(sent(h, "DELETE", "/proposals")).toHaveLength(0);
    const left = panel(h);
    expect(left).toContain("Compare again");
    expect(left).toContain("Discard");
    expect(left).toMatch(/<button[^>]*disabled=""[^>]*>Accept as v3/);

    h.snap().revise.showCompare();
    expect(h.snap().revise.comparing).toBe(true);
    expect(panel(h)).not.toContain("Compare again");
    await h.snap().revise.discard();
    expect(sent(h, "DELETE", "/proposals/pr1")).toHaveLength(1);
    expect(h.snap().revise.stage).toBe("select");
    expect(h.snap().draft?.text).toBe("Keep this note open.");
  });

  test("discard drops the candidate on the server and leaves the film as it was", async () => {
    const h = await ready();
    await h.snap().revise.discard();
    expect(sent(h, "DELETE", "/motion/proposals/pr1")).toHaveLength(1);
    expect(h.snap().revise.stage).toBe("select");
    expect(h.snap().revise.compare).toBeNull();
    expect(h.state.saved).toEqual([]);
  });

  test("an invalid candidate can be discarded but never accepted", async () => {
    const h = await ready({
      polls: [proposalOf("ready", { candidateBody: '{"schema":1}' })],
    });
    expect(h.snap().revise.compare?.after.ok).toBe(false);
    const html = panel(h);
    expect(html).toContain("can&#x27;t be accepted");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>Accept as v3/);
  });
});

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

describe("agent edits paused by the server", () => {
  afterEach(() => resetMotionSwitches());
  const column = (h: ReturnType<typeof revising>) =>
    renderToStaticMarkup(<MotionReviewPanel review={h.snap()} filter="open" title="Sola" />);

  test("the request controls give way to one line; versions stay viewable", () => {
    const h = revising();
    const on = column(h);
    expect(on).toContain("Preview edits");
    expect(on).toContain('class="mr-pick"');
    expect(on).not.toContain("Agent edits are paused.");

    resetMotionSwitches({ ...ALL_ON, proposals: false });
    const off = column(h);
    expect(off).toContain("Agent edits are paused.");
    expect(off).not.toContain("Preview edits");
    expect(off).not.toContain('class="mr-pick"');
    expect(off).toContain('aria-label="Film version"');
    expect(off).toContain("Say it warmer");
  });

  test("a refusal mid-session shows the same line, never a generic error", async () => {
    const h = revising({ createError: errorEnvelope(403, "motion_proposals_disabled", "Off.") });
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    expect(h.snap().revise.problem).toEqual({ kind: "paused" });
    expect(h.snap().switches.proposals).toBe(false);
    const html = panel(h);
    expect(html).toContain("Agent edits are paused.");
    expect(html).not.toContain("You can&#x27;t edit this film anymore.");
    expect(html).toMatch(/<button type="submit"[^>]*disabled/);

    // Control: a plain denial is still a denial, and leaves the switch on.
    resetMotionSwitches();
    const denied = revising({ createError: errorEnvelope(403, "forbidden", "No.") });
    denied.snap().revise.toggle("r1");
    denied.snap().revise.review();
    await denied.snap().revise.submit();
    expect(denied.snap().revise.problem).toEqual({ kind: "denied" });
    expect(denied.snap().switches.proposals).toBe(true);
  });
});
