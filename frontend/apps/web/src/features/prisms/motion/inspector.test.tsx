import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope } from "../../../lib/testing";
import { MotionInspector } from "./MotionInspector";
import { type ProposalScript, proposalRoute } from "./testProposals";
import { reviewHarness, versionOf } from "./testScenes";

function editing(script: Partial<ProposalScript> = {}, version = 1) {
  const h = reviewHarness({
    versions: [versionOf(1), versionOf(2)].slice(0, version === 1 ? 1 : 2),
    version: 1,
    route: proposalRoute({ polls: [], ...script }),
  });
  h.snap().editor.toggleOpen();
  return h;
}

const saves = (h: ReturnType<typeof editing>) =>
  h.seen.filter((r) => r.method === "POST" && r.path.endsWith("/versions"));
const inspector = (h: ReturnType<typeof editing>) =>
  renderToStaticMarkup(<MotionInspector review={h.snap()} />);

describe("inspector direct edits", () => {
  test("a text edit previews through the engine and saves as allowlist operations", async () => {
    const h = editing();
    h.snap().editor.select("reveal_headline");
    const { editor } = h.snap();
    expect(editor.groups).toEqual(["text", "style", "shot"]);
    expect(inspector(h)).toContain("Bright by nature.");

    editor.setText("Bright, naturally.");
    expect(h.snap().editor.ops).toHaveLength(1);
    expect(h.snap().editor.draftBody).toContain("Bright, naturally.");
    expect(inspector(h)).toContain("1 unsaved change");
    expect(inspector(h)).toContain("Text · Headline");

    await h.snap().editor.save();
    const [save] = saves(h);
    expect(save?.body).toEqual({
      expectedBaseVersion: 1,
      operations: [
        {
          op: "replaceText",
          sceneId: "reveal",
          layerId: "reveal_headline",
          text: "Bright, naturally.",
        },
      ],
    });
    expect(h.state.saved).toEqual([3]);
    expect(h.state.notices.at(-1)).toBe("Saved v3.");
    expect(h.snap().editor.ops).toHaveLength(0);
  });

  test("setting a field back to what the version has is no longer an edit", () => {
    const h = editing();
    h.snap().editor.select("reveal_headline");
    h.snap().editor.setStyle("style.size", 120);
    expect(h.snap().editor.ops).toHaveLength(1);
    h.snap().editor.setStyle("style.size", 108);
    expect(h.snap().editor.ops).toHaveLength(0);
  });

  test("a shot length needs its own approval before anything is sent", async () => {
    const h = editing();
    h.snap().editor.select("reveal_headline");
    h.snap().editor.setGroup("shot");
    h.snap().editor.setShotDuration(150);
    expect(h.snap().editor.needsApproval).toEqual(["setShotDuration"]);
    let html = inspector(h);
    expect(html).toContain("Allow changing the film&#x27;s length");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>Save version/);

    await h.snap().editor.save();
    expect(saves(h)).toHaveLength(0);
    expect(h.snap().editor.problem).toEqual({ kind: "approval" });

    h.snap().editor.approve("setShotDuration", true);
    html = inspector(h);
    expect(html).not.toMatch(/<button[^>]*disabled[^>]*>Save version/);
    await h.snap().editor.save();
    expect(saves(h)[0]?.body).toEqual({
      expectedBaseVersion: 1,
      operations: [{ op: "setShotDuration", sceneId: "reveal", durationFrames: 150 }],
      approvedOperations: ["setShotDuration"],
    });
  });

  test("a newer version keeps the edits and moves them only when asked", async () => {
    const h = editing({ saveError: errorEnvelope(409, "prism_conflict", "x") });
    h.snap().editor.select("reveal_headline");
    h.snap().editor.setText("Hello");
    await h.snap().editor.save();
    expect(h.snap().editor.problem).toEqual({ kind: "newer" });
    expect(h.snap().editor.ops).toHaveLength(1);
    expect(h.state.saved).toEqual([]);
    const html = inspector(h);
    expect(html).toContain("There&#x27;s a newer version.");
    expect(html).toContain("Move my edits to the latest version");
    h.snap().editor.moveToLatest();
    expect(h.state.showLatest).toBe(1);
    expect(h.snap().editor.ops).toHaveLength(1);
  });

  test("the server's validator speaks last: its code and path are shown", async () => {
    const h = editing({
      saveError: errorEnvelope(400, "motion_invalid", "x", {
        code: "text_too_long",
        path: "scenes[0].layers[2].text",
      }),
    });
    h.snap().editor.select("reveal_headline");
    h.snap().editor.setText("Hello");
    await h.snap().editor.save();
    expect(h.snap().editor.problem).toEqual({
      kind: "invalid",
      code: "text_too_long",
      path: "scenes[0].layers[2].text",
    });
    expect(inspector(h)).toContain("scenes[0].layers[2].text");
  });

  test("edits start only on the latest version", () => {
    const h = editing({}, 2);
    const html = inspector(h);
    expect(html).toContain("Editing starts from the latest version");
    expect(html).toContain("Go to v2");
    h.snap().editor.select("reveal_headline");
    h.snap().editor.setText("Hello");
    expect(h.snap().editor.ops).toHaveLength(0);
  });
});
