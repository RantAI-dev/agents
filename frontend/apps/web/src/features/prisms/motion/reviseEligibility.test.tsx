import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { SeenRequest } from "../../../lib/testing";
import { MotionRevisePanel } from "./MotionRevisePanel";
import { proposalOf, proposalRoute } from "./testProposals";
import { placedRoot, reviewHarness, settle, versionOf } from "./testScenes";

// F05: the request carries only roots the person can see and could check right now. Every case
// reads the body the server actually received, not the store's idea of it.

const routes = proposalRoute({ polls: [proposalOf("ready")] });

function revising(hold?: { replies: Promise<Response> }) {
  const h = reviewHarness({
    versions: [versionOf(1), versionOf(2)],
    version: 2,
    route: (req) => {
      if (hold && req.method === "POST" && req.path.endsWith("/comments")) return hold.replies;
      return routes(req);
    },
  });
  h.state.comments = [
    placedRoot("r1", "Say it warmer", { version: 2, layerId: "reveal_headline" }),
    placedRoot("r2", "Bluer can", { version: 2, layerId: "reveal_can" }),
  ];
  return h;
}

const created = (seen: SeenRequest[]) =>
  seen.filter((r) => r.method === "POST" && r.path.endsWith("/motion/proposals"));
const sentRoots = (seen: SeenRequest[]) =>
  created(seen).flatMap((r) =>
    ((r.body as { threads: { rootId: string }[] }).threads ?? []).map((t) => t.rootId),
  );

describe("F05 only visible, eligible roots travel", () => {
  test("positive control: a visible open root is sent with the revisions shown", async () => {
    const h = revising();
    h.snap().revise.setFilter("open");
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    await settle();
    expect(sentRoots(h.seen)).toEqual(["r1"]);
    const [req] = created(h.seen);
    expect((req?.body as { threads: unknown[] }).threads).toEqual([
      { rootId: "r1", threadRevision: 1, placementRevision: 1 },
    ]);
  });

  test("Open → Resolved hides the checked root: no count, no confirmation, no request", async () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    expect(h.snap().revise.chosen).toEqual(["r1"]);
    h.snap().revise.setFilter("resolved");
    expect(h.snap().revise.chosen).toEqual([]);
    h.snap().revise.review();
    expect(h.snap().revise.stage).toBe("select");
    await h.snap().revise.submit();
    await settle();
    expect(created(h.seen)).toHaveLength(0);
  });

  test("a filter change closes an open confirmation; the hidden root never reaches the body", async () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    h.snap().revise.toggle("r2");
    h.snap().revise.review();
    expect(h.snap().revise.stage).toBe("confirm");
    h.snap().revise.setFilter("resolved");
    expect(h.snap().revise.stage).toBe("select");
    expect(h.state.notices.at(-1)).toBe(
      "The filter changed. Check the selection, then preview again.",
    );
    await h.snap().revise.submit();
    await settle();
    expect(created(h.seen)).toHaveLength(0);
  });

  test("after unhiding, the root is not silently back but can be checked again and sent", async () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    h.snap().revise.setFilter("resolved");
    h.snap().revise.setFilter("all");
    expect(h.snap().revise.chosen).toEqual([]);
    expect(h.snap().revise.blockOf("r1")).toBeNull();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    await h.snap().revise.submit();
    await settle();
    expect(sentRoots(h.seen)).toEqual(["r1"]);
  });

  test("a root with a reply posting, failed or typed is never selectable or sent", async () => {
    let release: (r: Response) => void = () => undefined;
    const replies = new Promise<Response>((r) => {
      release = r;
    });
    const h = revising({ replies });
    const core = h.snap();
    core.openReply("r1");
    core.editReply("r1", "Warmer, but not orange");
    // Typed and not posted.
    expect(h.snap().revise.blockOf("r1")).toBe("Post or discard its reply or re-pin first");
    const posting = h.snap().postReply("r1");
    // Posting.
    expect(h.snap().revise.blockOf("r1")).toBe("Post or discard its reply or re-pin first");
    h.snap().revise.toggle("r1");
    expect(h.snap().revise.chosen).toEqual([]);
    release(
      new Response(JSON.stringify({ error: { code: "internal", message: "x" } }), {
        status: 503,
        headers: { "content-type": "application/json" },
      }),
    );
    await posting;
    // Failed.
    expect(h.snap().replyStatus.kind).toBe("failed");
    expect(h.snap().revise.blockOf("r1")).toBe("Post or discard its reply or re-pin first");
    h.snap().revise.toggle("r1");
    h.snap().revise.toggle("r2");
    h.snap().revise.review();
    await h.snap().revise.submit();
    await settle();
    expect(sentRoots(h.seen)).toEqual(["r2"]);
  });

  test("a root with an unsaved re-pin is not selectable until the re-pin is done", () => {
    const h = revising();
    h.snap().bindFreeze(() => ({ version: 2, buildKey: "p:2", frame: 60 }));
    h.snap().startRepin("r1");
    expect(h.snap().draft?.repin?.rootId).toBe("r1");
    expect(h.snap().revise.blockOf("r1")).toBe("Post or discard its reply or re-pin first");
    h.snap().discard();
    expect(h.snap().revise.blockOf("r1")).toBeNull();
  });

  test("a checked root that becomes pending leaves the selection and the request", async () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    h.snap().revise.toggle("r2");
    h.snap().editReply("r2", "Still too cold");
    expect(h.snap().revise.chosen).toEqual(["r1"]);
    h.snap().revise.review();
    await h.snap().revise.submit();
    await settle();
    expect(sentRoots(h.seen)).toEqual(["r1"]);
  });

  test("a reply that lands during confirmation is shown before anything is sent", async () => {
    const h = revising();
    h.snap().revise.toggle("r1");
    h.snap().revise.review();
    const root = h.state.comments.find((c) => c.id === "r1");
    if (!root) throw new Error("fixture");
    h.state.comments = [
      ...h.state.comments.map((c) => (c.id === "r1" ? { ...c, revision: 2 } : c)),
      { ...root, id: "x1", parentId: "r1", body: "Use the darker amber", placements: [] },
    ];
    expect(h.snap().revise.problem).toEqual({ kind: "changed" });
    const html = renderToStaticMarkup(<MotionRevisePanel review={h.snap()} />);
    expect(html).toContain("Use the darker amber");
    await h.snap().revise.submit();
    await settle();
    expect(created(h.seen)).toHaveLength(0);
    // Confirmed again with the reply on screen: now it travels with the new revision.
    await h.snap().revise.submit();
    await settle();
    const [req] = created(h.seen);
    expect((req?.body as { threads: unknown[] }).threads).toEqual([
      { rootId: "r1", threadRevision: 2, placementRevision: 1 },
    ]);
  });
});
