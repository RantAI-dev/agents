import { afterAll, describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { PlayerFailure } from "./MotionPlayer";
import { MotionPreview } from "./MotionPreview";
import { MotionReviewPanel } from "./MotionReviewPanel";
import { type EngineState, provideEngine } from "./engine";
import { readyIdentity, reviewFilm, reviewHarness, testEngine } from "./testScenes";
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
