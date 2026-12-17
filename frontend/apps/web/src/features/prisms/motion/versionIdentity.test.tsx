import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { InviteMotionDto, PrismDetailDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, mockApi } from "../../../lib/testing";
import { PrismCanvasPane } from "../PrismCanvasPane";
import { PrismPreview } from "../PrismPreview";
import { PrismStudio } from "../PrismStudio";
import { MotionPreview } from "./MotionPreview";
import { provideEngine } from "./engine";
import { InviteReviewLayout } from "./invite/InviteMotionReview";
import { inviteVersion } from "./invite/inviteReview";
import { readyIdentity, reviewFilm, reviewHarness, testEngine, versionOf } from "./testScenes";
import type { MotionMedia } from "./useMotionStage";
import {
  checkMotionIdentity,
  checkSavedVersion,
  loadedPlayerIdentity,
  playbackBuildKeyFor,
} from "./versionIdentity";
import { createVersionIdentityAdapter } from "./versionIdentityAdapter";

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
        contentSha256={n.sourceSha256}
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
        contentSha256={nPlusOne.sourceSha256}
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
        contentSha256={nPlusOne.sourceSha256}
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
        contentSha256={n.sourceSha256}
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
        contentSha256={unavailable.sourceSha256}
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

  test("a ready v1 identity cannot play or expose geometry as v2; correct number/source works", () => {
    const wrong = { ...versionOf(2), motionIdentity: readyIdentity(1) };
    const h = reviewHarness({ versions: [wrong], version: 2 });
    expect(h.snap().geometry?.objects).toBe(false);
    const html = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        motionIdentity={h.versions[0]?.motionIdentity}
        contentSha256={h.versions[0]?.contentSha256}
        review={h.snap()}
      />,
    );
    expect(html).not.toContain("<canvas");
    expect(html).toContain("saved build could not be verified");
    const direct = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        motionIdentity={wrong.motionIdentity}
        contentSha256={wrong.contentSha256}
      />,
    );
    expect(direct).not.toContain("<canvas");

    const good = versionOf(2);
    const positive = reviewHarness({ versions: [good], version: 2 });
    expect(positive.snap().geometry?.objects).toBe(true);
    const playing = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        motionIdentity={positive.versions[0]?.motionIdentity}
        contentSha256={positive.versions[0]?.contentSha256}
        review={positive.snap()}
      />,
    );
    expect(playing).toContain("<canvas");
    expect(playing).toContain('aria-label="Sola player"');
  });

  test("a conflicting source digest blocks playback and geometry; matching source is positive", () => {
    const conflict = { ...versionOf(2), contentSha256: "9".repeat(64) };
    const h = reviewHarness({ versions: [conflict], version: 2 });
    expect(h.snap().geometry?.objects).toBe(false);
    const blocked = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={body}
        prismId="p"
        version={2}
        motionIdentity={conflict.motionIdentity}
        contentSha256={conflict.contentSha256}
      />,
    );
    expect(blocked).not.toContain("<canvas");
    expect(blocked).toContain("saved build could not be verified");
    const missingSource = { ...versionOf(2), contentSha256: "" };
    const loaded = loadedPlayerIdentity(testEngine());
    if (!loaded) throw new Error("test engine not ready");
    expect(checkSavedVersion(missingSource, loaded).ok).toBe(false);
    expect(
      renderToStaticMarkup(
        <PrismPreview
          kind="motion"
          title="Sola"
          body={body}
          prismId="p"
          version={2}
          motionIdentity={missingSource.motionIdentity}
          contentSha256={missingSource.contentSha256}
        />,
      ),
    ).not.toContain("<canvas");
    const badBuild = readyIdentity(2, { buildKey: null });
    expect(
      checkMotionIdentity(badBuild, loaded, {
        version: 2,
        contentSha256: badBuild.sourceSha256,
      }).ok,
    ).toBe(false);
    const badMedia = readyIdentity(2, { mediaManifestSha256: null });
    expect(
      checkMotionIdentity(badMedia, loaded, {
        version: 2,
        contentSha256: badMedia.sourceSha256,
      }).ok,
    ).toBe(false);

    const good = versionOf(2);
    const positive = reviewHarness({ versions: [good], version: 2 });
    expect(positive.snap().geometry?.objects).toBe(true);
    const ok = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={body}
        prismId="p"
        version={2}
        motionIdentity={good.motionIdentity}
        contentSha256={good.contentSha256}
      />,
    );
    expect(ok).toContain("<canvas");
  });

  test("invite playback and geometry bind the identity to the invited version and digest", () => {
    const wrong = inviteOf(2, readyIdentity(1));
    const h = reviewHarness({
      versions: [inviteVersion(wrong)],
      version: 2,
      canEdit: false,
    });
    expect(h.snap().geometry?.objects).toBe(false);
    const blocked = renderToStaticMarkup(
      <InviteReviewLayout
        invite={wrong}
        review={h.snap()}
        media={media}
        filter="open"
        onFilter={() => undefined}
        notice={null}
        commentsFailed={false}
        onReloadComments={() => undefined}
      />,
    );
    expect(blocked).not.toContain("<canvas");
    expect(blocked).toContain("saved build could not be verified");

    const good = inviteOf(2, readyIdentity(2));
    const hp = reviewHarness({
      versions: [inviteVersion(good)],
      version: 2,
      canEdit: false,
    });
    expect(hp.snap().geometry?.objects).toBe(true);
    const playing = renderToStaticMarkup(
      <InviteReviewLayout
        invite={good}
        review={hp.snap()}
        media={media}
        filter="open"
        onFilter={() => undefined}
        notice={null}
        commentsFailed={false}
        onReloadComments={() => undefined}
      />,
    );
    expect(playing).toContain("<canvas");
    expect(playing).toContain('aria-label="Spring launch player"');
  });

  test("the build-owned adapter supplies verified build keys, engine fingerprints and notices", () => {
    const loaded = loadedPlayerIdentity(testEngine());
    if (!loaded) throw new Error("test engine not ready");
    const good = versionOf(2);
    const clash = { ...versionOf(1), motionIdentity: readyIdentity(2) };
    const adapter = createVersionIdentityAdapter({
      versions: [good, clash],
      loaded,
    });
    expect(adapter.checkVersion(good).ok).toBe(true);
    expect(adapter.identityOf(2)).toEqual({ ok: true, buildKey: "c".repeat(64) });
    expect(adapter.savedEngineFingerprint(good)).toBe(loaded.engineFingerprint);
    expect(adapter.savedEngineFingerprint(clash)).toBeNull();
    const digestConflict = { ...versionOf(2), contentSha256: "9".repeat(64) };
    expect(adapter.savedEngineFingerprint(digestConflict)).toBeNull();
    expect(adapter.checkVersion(digestConflict).ok).toBe(false);
    const blocked = adapter.identityOf(1);
    expect(blocked.ok).toBe(false);
    expect(renderToStaticMarkup(<div>{blocked.notice}</div>)).toContain(
      "saved build could not be verified",
    );
    expect(adapter.identityOf(99).ok).toBe(false);
    const ready = adapter.checkVersion(good);
    if (!ready.ok) throw new Error("expected ready identity check");
    const keyOne = playbackBuildKeyFor({
      savedVersion: true,
      check: ready,
      prismId: "p",
      version: 2,
      edited: false,
    });
    expect(keyOne).toBe("c".repeat(64));
    expect(
      playbackBuildKeyFor({
        savedVersion: true,
        check: ready,
        prismId: "p",
        version: 2,
        edited: true,
      }),
    ).toBe(`${"c".repeat(64)}:edit`);
    expect(
      playbackBuildKeyFor({
        savedVersion: true,
        check: { ...ready, buildKey: "e".repeat(64) },
        prismId: "p",
        version: 2,
        edited: false,
      }),
    ).toBe("e".repeat(64));
  });

  test("a pending saved build offers an actionable check-again control", () => {
    const pending = readyIdentity(2, {
      state: "pending",
      buildKey: null,
      posterSha256: null,
      proofAvailable: false,
    });
    const html = renderToStaticMarkup(
      <MotionPreview
        body={body}
        title="Sola"
        prismId="p"
        version={2}
        motionIdentity={pending}
        contentSha256={pending.sourceSha256}
        identityRefresh={{
          state: { status: "exhausted", attempts: 4 },
          onRetry: () => undefined,
        }}
      />,
    );
    expect(html).toContain("still being prepared");
    expect(html).toContain("Check again");
    expect(html).toContain("still isn&#x27;t ready");
    expect(html).not.toContain("<canvas");
  });

  test("member and invite pending views expose the bounded refresh retry action", () => {
    const pending = readyIdentity(2, {
      state: "pending",
      buildKey: null,
      posterSha256: null,
      proofAvailable: false,
    });
    const version = { ...versionOf(2), motionIdentity: pending };
    const detail: PrismDetailDto = {
      prism: { id: "p", title: "Sola", kind: "motion", latestVersion: 2, createdAt: "" },
      versions: [version],
    };
    const offline = mockApi(() => errorEnvelope(500, "x", "x")).api;
    const studio = renderToStaticMarkup(
      <PrismStudio
        api={offline}
        prismId="p"
        onBack={() => undefined}
        onDeleted={() => undefined}
        initialDetail={detail}
      />,
    );
    expect(studio).toContain("still being prepared");
    expect(studio).toContain("Check again");
    expect(studio).not.toContain("<canvas");
    const pane = renderToStaticMarkup(
      <PrismCanvasPane
        api={offline}
        target={{ type: "prism", prismId: "p", version: 2 }}
        onClose={() => undefined}
        initialDetail={detail}
      />,
    );
    expect(pane).toContain("still being prepared");
    expect(pane).toContain("Check again");
    expect(pane).not.toContain("<canvas");
    const invite = inviteOf(2, pending);
    const guest = reviewHarness({
      versions: [inviteVersion(invite)],
      version: 2,
      canEdit: false,
    });
    const inviteHtml = renderToStaticMarkup(
      <InviteReviewLayout
        invite={invite}
        review={guest.snap()}
        media={media}
        identityRefresh={{
          state: { status: "waiting", attempts: 2 },
          onRetry: () => undefined,
        }}
        filter="open"
        onFilter={() => undefined}
        notice={null}
        commentsFailed={false}
        onReloadComments={() => undefined}
      />,
    );
    expect(inviteHtml).toContain("still being prepared");
    expect(inviteHtml).toContain("Check again");
    expect(inviteHtml).not.toContain("<canvas");
  });
});
