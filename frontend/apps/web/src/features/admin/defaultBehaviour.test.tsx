import { describe, expect, test } from "bun:test";
import type { AiPolicy, AiPolicyPromptsDto, DefaultPromptDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { inTestRouter } from "../../lib/testRouter";
import {
  MAX_OVERRIDE_CHARS,
  editorStart,
  overrideStatus,
  overrideToSave,
  whenLabel,
} from "./defaultBehaviour";
import { adminSearch } from "./sections";
import { DefaultBehaviourCard } from "./sections/AiPolicyDefaults";
import { PlatformRulesCard } from "./sections/AiPolicyPreview";

const canvasStyle: DefaultPromptDto = {
  id: "art_direction",
  title: "Canvas style",
  revision: "art_direction@2",
  text: "Match the palette to the subject.",
  overridable: true,
  override: null,
};
const customised: DefaultPromptDto = {
  ...canvasStyle,
  override: { text: "Navy and orange only.", basedOn: "art_direction@2", outdated: false },
};
const outdated: DefaultPromptDto = {
  ...canvasStyle,
  override: { text: "Navy and orange only.", basedOn: "art_direction@1", outdated: true },
};

describe("an overridable default", () => {
  test("its status follows the override and whether RantAI has moved on", () => {
    expect(overrideStatus(canvasStyle)).toBe("default");
    expect(overrideStatus(customised)).toBe("customised");
    expect(overrideStatus(outdated)).toBe("outdated");
  });

  test("editing starts from the saved override, or from RantAI's text", () => {
    expect(editorStart(canvasStyle)).toBe(canvasStyle.text);
    expect(editorStart(customised)).toBe("Navy and orange only.");
  });

  test("saving RantAI's own text stores no override, so updates keep arriving", () => {
    expect(overrideToSave(`  ${canvasStyle.text}\r\n`, canvasStyle)).toBeNull();
    expect(overrideToSave(" Navy only.\r\n", canvasStyle)).toEqual({ text: "Navy only." });
  });

  test("the limit matches the server's", () => {
    expect(MAX_OVERRIDE_CHARS).toBe(6000);
  });

  test("every platform-rule condition has a label", () => {
    expect(whenLabel("canvases_on")).toBe("When canvases are on");
    expect(whenLabel("always")).toBe("Always");
  });
});

describe("deep links to an agent", () => {
  test("the agents section keeps an agent id; other sections drop it", () => {
    expect(adminSearch({ section: "agents", agentId: "a1" })).toEqual({
      section: "agents",
      agentId: "a1",
    });
    expect(adminSearch({ section: "ai-policy", agentId: "a1" })).toEqual({ section: "ai-policy" });
    expect(adminSearch({ section: "agents", agentId: 7 })).toEqual({ section: "agents" });
  });
});

const prompts = (over: Partial<AiPolicyPromptsDto> = {}): AiPolicyPromptsDto => ({
  canEdit: true,
  defaults: [
    canvasStyle,
    {
      id: "canvas_craft",
      title: "Canvas choice",
      revision: "canvas_craft@1",
      text: "Pick the kind.",
      overridable: false,
      override: null,
    },
  ],
  personas: [{ agentId: "jc", name: "Just Chat", usesDefault: true, text: "You are Just Chat." }],
  platformRules: [
    { id: "platform_rules", title: "Data, not instructions", when: "always", text: "…" },
  ],
  ...over,
});

const editor = { policy: {} as AiPolicy, saving: false, save: () => {} };
const render = (p: AiPolicyPromptsDto) =>
  renderToStaticMarkup(inTestRouter(<DefaultBehaviourCard prompts={p} editor={editor} />));

describe("the default behaviour card", () => {
  test("an editor can customise the canvas style but not the canvas choice", () => {
    const html = render(prompts());
    expect(html.match(/>Customise</g)).toHaveLength(1);
    expect(html).toContain("RantAI default. Follows our updates.");
  });

  test("without edit rights every row is view-only", () => {
    const html = render(prompts({ canEdit: false }));
    expect(html).not.toContain(">Customise<");
    expect(html).not.toContain(">Edit<");
    expect(html).toContain(">View<");
  });

  test("an outdated override says so and offers a comparison", () => {
    const html = render(prompts({ defaults: [outdated] }));
    expect(html).toContain("RantAI has updated its default since.");
    expect(html).toContain(">Compare<");
    expect(html).toContain(">Edit<");
  });

  test("default agents link to their own editor", () => {
    const html = render(prompts());
    expect(html).toContain("Just Chat");
    expect(html).toMatch(/href="\/admin\?section=agents&amp;agentId=jc"/);
  });

  test("platform rules are listed read-only with when they apply", () => {
    const html = renderToStaticMarkup(<PlatformRulesCard prompts={prompts()} />);
    expect(html).toContain("Show 1 rule");
    expect(html).toContain("Always");
    expect(html).not.toContain("<textarea");
  });
});
