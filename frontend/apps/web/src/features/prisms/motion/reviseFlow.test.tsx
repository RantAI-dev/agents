import { afterEach, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope } from "../../../lib/testing";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { MotionRevisePanel } from "./MotionRevisePanel";
import { ALL_ON, resetMotionSwitches } from "./switches";
import { type ProposalScript, proposalOf, proposalRoute } from "./testProposals";
import { placedRoot, reviewHarness, settle, versionOf } from "./testScenes";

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

describe("accepting or discarding a preview", () => {
  test("accept sends the base, the digest and only the notes chosen to resolve", async () => {
    const h = await ready();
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
