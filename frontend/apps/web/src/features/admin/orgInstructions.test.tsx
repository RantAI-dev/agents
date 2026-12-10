import { describe, expect, test } from "bun:test";
import type { AiPolicy } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import {
  MAX_ORG_INSTRUCTIONS_CHARS,
  followSaved,
  instructionsLength,
  isDirty,
  normalizeInstructions,
} from "./orgInstructions";
import { InstructionsCard } from "./sections/AiPolicyInstructions";

describe("normalising like the server", () => {
  test("line endings unify and outer whitespace goes", () => {
    expect(normalizeInstructions("  a\r\nb\rc  \n")).toBe("a\nb\nc");
  });

  test("length counts characters, not UTF-16 units", () => {
    expect(instructionsLength("🙂🙂")).toBe(2);
    expect(instructionsLength("  ab  ")).toBe(2);
  });

  test("only a change the server would store is dirty", () => {
    expect(isDirty("Hello  \r\n", "Hello")).toBe(false);
    expect(isDirty("Hello!", "Hello")).toBe(true);
  });
});

describe("a draft following the saved text", () => {
  test("an untouched draft follows someone else's save", () => {
    expect(followSaved("old", "old", "new")).toEqual({ draft: "new", base: "new", stale: false });
  });

  test("an edited draft is never overwritten, and says it is stale", () => {
    expect(followSaved("mine", "old", "theirs")).toEqual({
      draft: "mine",
      base: "old",
      stale: true,
    });
  });

  test("after my own save the draft settles on what the server stored", () => {
    expect(followSaved("mine  ", "old", "mine")).toEqual({
      draft: "mine  ",
      base: "mine",
      stale: false,
    });
  });
});

function render(text: string | undefined) {
  const policy = { instructions: text === undefined ? undefined : { text } } as unknown as AiPolicy;
  return renderToStaticMarkup(
    <InstructionsCard editor={{ policy, saving: false, save: () => {} }} />,
  );
}

describe("instructions card", () => {
  test("a policy saved before the field existed shows an empty editor", () => {
    const html = render(undefined);
    expect(html).toContain("0 / 3,000");
    expect(html).not.toContain("Save instructions");
  });

  test("saved text shows with its count and no pending actions", () => {
    const html = render("Answer in formal Bahasa Indonesia.");
    expect(html).toContain("Answer in formal Bahasa Indonesia.</textarea>");
    expect(html).toContain("34 / 3,000");
    expect(html).not.toContain("Discard");
  });

  test("the limit matches the server", () => {
    expect(MAX_ORG_INSTRUCTIONS_CHARS).toBe(3000);
  });
});
