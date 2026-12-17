import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { InviteMotionDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { PrismPreview } from "../PrismPreview";
import { MotionPreview } from "./MotionPreview";
import { provideEngine } from "./engine";
import { InviteReviewLayout } from "./invite/InviteMotionReview";
import { inviteVersion } from "./invite/inviteReview";
import { readyIdentity, reviewFilm, reviewHarness, testEngine } from "./testScenes";
import type { MotionMedia } from "./useMotionStage";

const body = JSON.stringify(reviewFilm());
const media: MotionMedia = {
  posterUrl: "/v1/prisms/p/versions/1/motion/poster",
  still: async () => new Uint8Array(),
};

beforeAll(() => provideEngine(testEngine()));
afterAll(() => provideEngine({ status: "loading" }));

function inviteOf(version: number, identity = readyIdentity(version)): InviteMotionDto {
  return {
    title: "Spring launch",
    version,
    body,
    invitedEmail: "reviewer@example.com",
    motionIdentity: identity,
  };
}

describe("N09 saved build gates playback and geometry", () => {
  test("N matches the loaded Wasm and N+1 mismatch offers proof/update, then rollback plays N", () => {
    const n = readyIdentity(1);
    const playing = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={body}
        version={1}
        prismId="p"
        motionIdentity={n}
      />,
    );
    expect(playing).toContain('aria-label="Sola player"');
    expect(playing).toContain("<canvas");
    expect(playing).not.toContain("Update player");

    const nPlusOne = readyIdentity(2, { engineFingerprint: "motion-engine/2" });
    const mismatch = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={body}
        version={2}
        prismId="p"
        motionIdentity={nPlusOne}
      />,
    );
    expect(mismatch).toContain("This version was saved with a different player build");
    expect(mismatch).toContain("Update player");
    expect(mismatch).not.toContain("<canvas");
    expect(mismatch).not.toContain('aria-label="Sola player"');
    const proof = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        media={media}
        motionIdentity={nPlusOne}
      />,
    );
    expect(proof).toContain(`src="${media.posterUrl}"`);

    const rolledBack = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={body}
        version={1}
        prismId="p"
        motionIdentity={n}
      />,
    );
    expect(rolledBack).toContain("<canvas");
    expect(rolledBack).not.toContain("different player build");
  });

  test("a missing or unavailable saved identity never plays or exposes object coordinates", () => {
    const missing = renderToStaticMarkup(
      <MotionPreview body={body} title="Sola" prismId="p" version={1} media={media} />,
    );
    expect(missing).toContain("no verified saved build");
    expect(missing).not.toContain("<canvas");

    const unavailable = readyIdentity(1, {
      state: "unavailable",
      buildKey: null,
      errorCode: "identity_unavailable",
    });
    const html = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={1}
        media={media}
        motionIdentity={unavailable}
      />,
    );
    expect(html).toContain("saved build is unavailable");
    expect(html).toContain(`src="${media.posterUrl}"`);
    expect(html).not.toContain("<canvas");

    const h = reviewHarness({ versions: [inviteVersion(inviteOf(1, unavailable))] });
    expect(h.snap().geometry?.objects).toBe(false);
  });

  test("invite review applies the same saved-build gate and rollback", () => {
    const n = inviteOf(1);
    const guestN = reviewHarness({
      versions: [inviteVersion(n)],
      canEdit: false,
    });
    expect(guestN.snap().geometry?.objects).toBe(true);
    const htmlN = renderToStaticMarkup(
      <InviteReviewLayout
        invite={n}
        review={guestN.snap()}
        media={media}
        filter="open"
        onFilter={() => undefined}
        notice={null}
        commentsFailed={false}
        onReloadComments={() => undefined}
      />,
    );
    expect(htmlN).toContain('aria-label="Spring launch player"');
    expect(htmlN).toContain("<canvas");

    const nPlusOne = inviteOf(2, readyIdentity(2, { engineFingerprint: "motion-engine/2" }));
    const guestN1 = reviewHarness({
      versions: [inviteVersion(nPlusOne)],
      version: 2,
      canEdit: false,
    });
    expect(guestN1.snap().geometry?.objects).toBe(false);
    const htmlN1 = renderToStaticMarkup(
      <InviteReviewLayout
        invite={nPlusOne}
        review={guestN1.snap()}
        media={media}
        filter="open"
        onFilter={() => undefined}
        notice={null}
        commentsFailed={false}
        onReloadComments={() => undefined}
      />,
    );
    expect(htmlN1).toContain("different player build");
    expect(htmlN1).toContain("Update player");
    expect(htmlN1).not.toContain("<canvas");

    const rolledBack = renderToStaticMarkup(
      <InviteReviewLayout
        invite={n}
        review={guestN.snap()}
        media={media}
        filter="open"
        onFilter={() => undefined}
        notice={null}
        commentsFailed={false}
        onReloadComments={() => undefined}
      />,
    );
    expect(rolledBack).toContain("<canvas");
    expect(guestN.snap().geometry?.objects).toBe(true);
  });
});
