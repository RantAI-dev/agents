import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { fixture as engineFixture } from "@rantai/motion-engine/testing";
import { renderToStaticMarkup } from "react-dom/server";
import fixture from "../../../../../../../tests/fixtures/motion-scenes.json";
import { artifactsIn } from "../../workspace/artifacts";
import { DraftCanvas } from "../PrismCanvasPane";
import { PrismPreview } from "../PrismPreview";
import { thumbOf } from "../PrismThumb";
import { KIND_GLYPHS } from "../canvasGlyphs";
import { KIND_LABELS, PRISM_KINDS, entryFileFor, starterBody } from "../prismModel";
import { BLANK_FORMATS, HUMAN_KIND_LABELS, PRISM_TEMPLATES } from "../prismTemplates";
import { MotionInvalid, MotionPreview } from "./MotionPreview";
import { provideEngine } from "./engine";
import { MOTION_DEFAULTS, motionBrief, starterScene } from "./starter";
import { readyIdentity, testEngine } from "./testScenes";

const BODY = JSON.stringify(fixture.validation[0]?.scene);
const two = fixture.validation.find((c) => c.name === "two contiguous scenes")?.scene;
const SOLA = JSON.stringify(engineFixture<{ scene: unknown }>("motion-sola.json").scene);
const engine = testEngine();

// The page engine is a module singleton; these tests render with the real WASM validator ready.
beforeAll(() => provideEngine(engine));
afterAll(() => provideEngine({ status: "loading" }));

describe("Motion as a Prism kind", () => {
  test("has a label, a glyph, a manifest entry, a blank format and a template", () => {
    expect(PRISM_KINDS).toContain("motion");
    expect(KIND_LABELS.motion).toBe("Motion");
    expect(HUMAN_KIND_LABELS.motion).toBe("Motion");
    expect(KIND_GLYPHS.motion).toBe("film");
    expect(entryFileFor("motion")).toBe("motion.json");
    expect(BLANK_FORMATS.map((f) => f.kind).sort()).toEqual([...PRISM_KINDS].sort());
    expect(PRISM_TEMPLATES.some((t) => t.coverKind === "motion")).toBe(true);
  });

  test("a blank Motion Prism starts as a valid title card in every format", () => {
    expect(engine.check(starterBody("motion", "Launch")).ok).toBe(true);
    for (const format of ["16:9", "9:16", "1:1"] as const) {
      expect(engine.check(JSON.stringify(starterScene("Hi", format))).ok).toBe(true);
    }
  });

  test("the template's format and length travel in the brief", () => {
    expect(motionBrief(" A spot ", MOTION_DEFAULTS)).toBe(
      "A spot\n\nFormat: 16:9 (1920×1080), 10 seconds.",
    );
    expect(motionBrief("A reel", { format: "9:16", seconds: 15 })).toContain("9:16 (1080×1920)");
  });
});

describe("opening a Motion Prism", () => {
  test("a valid version opens paused in the player, with every transport control", () => {
    const html = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={JSON.stringify(two)}
        version={2}
        prismId="p"
        motionIdentity={readyIdentity(2)}
        contentSha256={readyIdentity(2).sourceSha256}
      />,
    );
    expect(html).toContain('aria-label="Sola player"');
    expect(html).toContain("<canvas");
    for (const label of [
      "Play",
      "Previous frame",
      "Next frame",
      "Back 1 second",
      "Forward 1 second",
      "Loop",
    ]) {
      expect(html).toContain(`aria-label="${label}"`);
    }
    expect(html).toContain('aria-label="Playback speed"');
    expect(html).toContain('aria-valuetext="Reveal, 0:00.00, frame 0 of 179"');
    expect(html).toContain("0:06.00");
    expect(html).toContain(">End card<");
    expect(html).toContain("Loading film…");
  });

  test("an invalid version shows the validator's code and path instead of a player", () => {
    const html = renderToStaticMarkup(
      <PrismPreview kind="motion" title="Sola" body={BODY.replace('"#ffd382"', '"red"')} />,
    );
    expect(html).toContain("This version can&#x27;t play");
    expect(html).toContain("invalid_color");
    expect(html).toContain("background");
    expect(html).not.toContain("<canvas");
  });

  test("a body that is not JSON says so", () => {
    const parsed = engine.check("{");
    if (parsed.ok) throw new Error("parsed");
    expect(renderToStaticMarkup(<MotionInvalid result={parsed} />)).toContain(
      "isn&#x27;t valid JSON",
    );
  });

  test("a schema-2 film plays: the engine's validator is the only one", () => {
    expect(engine.check(SOLA).ok).toBe(true);
    const html = renderToStaticMarkup(
      <PrismPreview
        kind="motion"
        title="Sola"
        body={SOLA}
        version={3}
        prismId="p"
        motionIdentity={readyIdentity(3)}
        contentSha256={readyIdentity(3).sourceSha256}
      />,
    );
    expect(html).toContain('aria-label="Sola player"');
    expect(html).toContain("<canvas");
    expect(html).not.toContain("This version can&#x27;t play");
  });

  test("while the engine loads, the server poster stands in and nothing is decoded here", () => {
    provideEngine({ status: "loading" });
    try {
      const media = {
        posterUrl: "/v1/prisms/p/versions/3/motion/poster",
        still: async () => new Uint8Array(),
      };
      const html = renderToStaticMarkup(<MotionPreview body={SOLA} title="Sola" media={media} />);
      expect(html).toContain('src="/v1/prisms/p/versions/3/motion/poster"');
      expect(html).toContain("Loading the player");
      expect(html).not.toContain("<canvas");
      const bare = renderToStaticMarkup(<MotionPreview body={SOLA} title="Sola" />);
      expect(bare).not.toContain("<img");
    } finally {
      provideEngine(engine);
    }
  });

  test("a card draws frame 0 of a valid scene and falls back to the cover otherwise", () => {
    const poster = thumbOf({ kind: "motion", source: BODY });
    expect(renderToStaticMarkup(poster as React.ReactElement)).toContain("mp-poster");
    expect(thumbOf({ kind: "motion", source: '{"schema":2}' })).toBeNull();
  });
});

describe("a Motion artifact streaming in chat", () => {
  test("a half-written tag shows a building state and never the partial scene", () => {
    const partial = `<rantai-artifact id="sola" kind="motion" title="Sola">${BODY.slice(0, 200)}`;
    const [artifact] = artifactsIn(partial, { live: true });
    if (!artifact) throw new Error("no artifact");
    expect(artifact).toMatchObject({ kind: "motion", streaming: true });
    const html = renderToStaticMarkup(
      <DraftCanvas artifact={artifact} onClose={() => undefined} />,
    );
    expect(html).toContain("Building the film…");
    expect(html).not.toContain("headline");
    expect(html).not.toContain("<canvas");
  });

  test("motion is never inferred: a scene in a json fence or an untyped tag is not a film", () => {
    expect(artifactsIn(`\`\`\`json\n${BODY}\n\`\`\``).some((a) => a.kind === "motion")).toBe(false);
    expect(artifactsIn(`<rantai-artifact id="x">${BODY}</rantai-artifact>`)[0]?.kind).not.toBe(
      "motion",
    );
  });
});
