import { afterEach, describe, expect, test } from "bun:test";
import type { InviteMotionDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi } from "../../../../lib/testing";
import { reviewKeyAction } from "../playback";
import { resetMotionSwitches } from "../switches";
import { placedRoot, readyIdentity, reviewFilm, reviewHarness } from "../testScenes";
import { InviteMotionReview, InviteReviewLayout, InviteStateView } from "./InviteMotionReview";
import {
  inviteDraftScope,
  inviteReviewApi,
  inviteVersion,
  loadInviteComments,
  readInviteToken,
} from "./inviteReview";

const TOKEN = "inv_Tok-123";
const film = reviewFilm();
const invite: InviteMotionDto = {
  title: "Spring launch",
  version: 1,
  body: JSON.stringify(film),
  invitedEmail: "reviewer@example.com",
  motionIdentity: readyIdentity(1),
};

/** A guest's review store: comment-only, writes routed through the invite token. */
function guest() {
  const h = reviewHarness({
    versions: [inviteVersion(invite)],
    canEdit: false,
    wrapApi: (api) => inviteReviewApi(api, TOKEN),
  });
  let frame = 0;
  const at = () => ({ version: 1, buildKey: "invite:1", frame });
  h.snap().bindFreeze(at);
  const press = (key: string) => {
    const review = h.snap();
    const action = reviewKeyAction(key, {
      onFilm: false,
      draftOpen: review.draft !== null && !review.dismissed,
    });
    if (action === "compose") return review.compose(at());
    if (action === "in" || action === "out") return review.mark(action, frame);
    return false;
  };
  const seek = (f: number) => {
    frame = f;
  };
  return { h, press, seek };
}

const layout = (h: ReturnType<typeof reviewHarness>, notice: string | null = null) =>
  renderToStaticMarkup(
    <InviteReviewLayout
      invite={invite}
      review={h.snap()}
      filter="open"
      onFilter={() => undefined}
      notice={notice}
      commentsFailed={false}
      onReloadComments={() => undefined}
    />,
  );

describe("invite link", () => {
  test("the token is read from the fragment only in the shape the server accepts", () => {
    expect(readInviteToken(`#${TOKEN}`)).toBe(TOKEN);
    expect(readInviteToken(TOKEN)).toBe(TOKEN);
    expect(readInviteToken("")).toBeNull();
    expect(readInviteToken("#a/b")).toBeNull();
    expect(readInviteToken(`#${"x".repeat(129)}`)).toBeNull();
  });

  test("drafts are kept under a name that does not reveal the token", () => {
    const scope = inviteDraftScope(TOKEN);
    expect(scope).toBe(inviteDraftScope(TOKEN));
    expect(scope).not.toContain(TOKEN);
    expect(scope).not.toBe(inviteDraftScope(`${TOKEN}x`));
  });

  test("no token, a missing invite and a failed load each say what to do", () => {
    const none = renderToStaticMarkup(
      <InviteMotionReview api={mockApi(() => json({})).api} token={null} />,
    );
    expect(none).toContain("This invite isn&#x27;t available");
    expect(none).toContain("Ask the person who sent it for a new one.");
    const failed = renderToStaticMarkup(
      <InviteStateView load={{ kind: "failed" }} onRetry={() => undefined} />,
    );
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("Try again");
    const loading = renderToStaticMarkup(
      <InviteStateView load={{ kind: "loading" }} onRetry={() => undefined} />,
    );
    expect(loading).toContain('aria-label="Loading the invite"');
  });

  test("the scene and comments are read through the token, every page", async () => {
    const { api, seen } = mockApi((req) => {
      if (req.path.startsWith(`/s/invite/${TOKEN}/motion`)) return json(invite);
      if (req.path.includes("cursor=c1")) {
        return json({ canResolve: false, data: [placedRoot("c2", "Second")], nextCursor: null });
      }
      return json({ canResolve: false, data: [placedRoot("c1", "First")], nextCursor: "c1" });
    });
    expect(await api.getInviteMotion(TOKEN)).toEqual(invite);
    const all = await loadInviteComments(api, TOKEN);
    expect(all.map((c) => c.id)).toEqual(["c1", "c2"]);
    expect(seen.map((r) => r.path)).toEqual([
      `/s/invite/${TOKEN}/motion`,
      `/s/invite/${TOKEN}/comments?limit=100`,
      `/s/invite/${TOKEN}/comments?limit=100&cursor=c1`,
    ]);
  });

  test("an ended invite is a 404 the page can tell from an outage", async () => {
    const { api } = mockApi(() => errorEnvelope(404, "not_found", "Not found"));
    await expect(api.getInviteMotion(TOKEN)).rejects.toMatchObject({ status: 404 });
  });
});

describe("invite motion review", () => {
  test("the invited version is pinned and no editor, revise, export or version control shows", () => {
    const { h } = guest();
    const review = h.snap();
    expect(review.revise.available).toBe(false);
    expect(review.editor.available).toBe(false);
    const html = layout(h);
    expect(html).toContain("Spring launch");
    expect(html).toContain("Version 1 · Invited as reviewer@example.com");
    expect(html).toContain('class="mr-panel__pinned">Version 1<');
    expect(html).not.toContain('aria-label="Film version"');
    expect(html).not.toContain("Latest version");
    expect(html).not.toContain("Download review JSON");
    expect(html).not.toContain('aria-label="Edit"');
    expect(html).not.toContain("Export");
    expect(html).not.toContain("Ask for changes");
    expect(html).toContain(">Comment<");
  });

  test("keyboard only: a range comment on a layer posts to the invite with a retry key", async () => {
    const { h, press, seek } = guest();
    seek(30);
    press("c");
    press("i");
    seek(75);
    press("o");
    let review = h.snap();
    const label = review.draft?.choices.find((c) => c.label === "Can label");
    if (!label) throw new Error("no label choice");
    review.edit({ choiceId: label.id, text: "Hold the label longer." });
    await review.post();
    const post = h.seen.find((r) => r.method === "POST");
    expect(post?.path).toBe(`/s/invite/${TOKEN}/comments`);
    expect(post?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(post?.body).toMatchObject({
      version: 1,
      body: "Hold the label longer.",
      anchor: { startFrame: 30, target: { type: "layer", layerId: "reveal_label" } },
    });
    expect(h.seen.some((r) => r.path.startsWith("/v1/"))).toBe(false);
    review = h.snap();
    expect(review.views).toHaveLength(1);
    // A guest replies but never resolves or re-pins.
    const html = layout(h);
    expect(html).toContain("Hold the label longer.");
    expect(html).not.toContain(">Resolve<");
    expect(html).not.toContain("Re-pin on this version");
  });

  test("a frame comment is the default and announces through the live region", async () => {
    const { h, press, seek } = guest();
    seek(12);
    press("c");
    const review = h.snap();
    expect(review.draft?.choiceId).toBe("frame");
    review.edit({ text: "Too dark here." });
    await review.post();
    const post = h.seen.find((r) => r.method === "POST");
    expect(post?.body).toMatchObject({ anchor: { startFrame: 12, target: { type: "frame" } } });
    const html = layout(h, "Comment posted.");
    expect(html).toContain('aria-live="polite"');
    expect(html).toContain("Comment posted.");
  });
});

describe("invite review paused by the server", () => {
  afterEach(() => resetMotionSwitches());

  test("a refused post pauses commenting on the page; the threads stay readable", async () => {
    const { h, press, seek } = guest();
    seek(12);
    press("c");
    h.snap().edit({ text: "First note." });
    await h.snap().post();
    expect(layout(h)).toContain("Pause on a frame and press C to comment.");

    const paused = reviewHarness({
      versions: [inviteVersion(invite)],
      canEdit: false,
      wrapApi: (api) => inviteReviewApi(api, TOKEN),
      route: (req) =>
        req.method === "POST" ? errorEnvelope(403, "motion_review_disabled", "Off.") : null,
    });
    paused.state.comments = h.state.comments;
    paused.snap().bindFreeze(() => ({ version: 1, buildKey: "invite:1", frame: 40 }));
    paused.snap().compose();
    paused.snap().edit({ text: "Second note." });
    await paused.snap().post();
    expect(paused.snap().draft?.text).toBe("Second note.");
    const html = layout(paused);
    expect(html).toContain("Comments are paused. Existing threads stay readable.");
    expect(html).not.toContain("Pause on a frame and press C to comment.");
    expect(html).toContain("First note.");
  });
});
