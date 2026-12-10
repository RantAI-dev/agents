import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { InstructionsField } from "./InstructionsField";
import { type DefaultPromptState, draftUsesDefault } from "./defaultPrompt";

const onDefault: DefaultPromptState = { builtIn: true, savedUsesDefault: true, savedPrompt: "" };
const legacySeed: DefaultPromptState = {
  builtIn: true,
  savedUsesDefault: true,
  savedPrompt: "You are a helpful assistant.",
};
const customised: DefaultPromptState = {
  builtIn: true,
  savedUsesDefault: false,
  savedPrompt: "Answer like a pirate.",
};

describe("whether a draft answers with RantAI's default instructions", () => {
  test("an empty draft on a built-in agent uses the default", () => {
    expect(draftUsesDefault(onDefault, "")).toBe(true);
    expect(draftUsesDefault(customised, "  \n")).toBe(true);
  });

  test("the untouched seed text still counts as the default", () => {
    expect(draftUsesDefault(legacySeed, legacySeed.savedPrompt)).toBe(true);
  });

  test("editing the seed text, or a saved custom prompt, is custom", () => {
    expect(draftUsesDefault(legacySeed, `${legacySeed.savedPrompt} Be brief.`)).toBe(false);
    expect(draftUsesDefault(customised, customised.savedPrompt)).toBe(false);
  });

  test("agents people build never use the default", () => {
    expect(draftUsesDefault({ ...onDefault, builtIn: false }, "")).toBe(false);
  });
});

describe("the instructions field", () => {
  const render = (value: string, defaults?: DefaultPromptState) =>
    renderToStaticMarkup(
      <InstructionsField value={value} onChange={() => {}} defaults={defaults} />,
    );

  test("a built-in agent on the default shows the state, not an editor", () => {
    const html = render("", onDefault);
    expect(html).toContain("Uses RantAI&#x27;s default instructions");
    expect(html).toContain("Customise");
    expect(html).not.toContain("<textarea");
  });

  test("a customised built-in agent edits its text and can go back", () => {
    const html = render(customised.savedPrompt, customised);
    expect(html).toContain("<textarea");
    expect(html).toContain("Answer like a pirate.");
    expect(html).toContain("Use RantAI&#x27;s default");
  });

  test("agents people build get the plain editor with no default to go back to", () => {
    const html = render("Be a tutor.");
    expect(html).toContain("<textarea");
    expect(html).not.toContain("RantAI&#x27;s default");
  });
});
