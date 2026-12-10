import { describe, expect, test } from "bun:test";
import type { AgentDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { GeneralPane } from "./EditorPanes";
import { MAX_ROUTE_EXAMPLES, draftFromAgent, draftToUpdate, emptyDraft } from "./agentDraft";

describe("routing fields on an agent", () => {
  test("a new agent is routable with no examples", () => {
    expect(emptyDraft()).toMatchObject({ routable: true, routeExamples: [] });
  });

  test("agents saved before routing existed open as routable", () => {
    const saved = {
      name: "HR helper",
      description: "",
      intendedPurpose: "",
      modelId: "nano",
      systemPrompt: "",
      openingQuestions: [],
      kbIds: [],
      toolIds: [],
      citeSources: false,
      onlyFromSources: false,
      riskTier: "low",
      memoryEnabled: false,
      answerLength: "balanced",
      refusedTopics: "",
    } as unknown as AgentDto;
    const legacy = draftFromAgent(saved);
    expect(legacy.routable).toBe(true);
    expect(legacy.routeExamples).toEqual([]);
  });

  test("saving trims, drops blanks and caps the examples", () => {
    const many = Array.from({ length: MAX_ROUTE_EXAMPLES + 3 }, (_, i) => ` Contoh ${i} `);
    const body = draftToUpdate(
      { ...emptyDraft(), routeExamples: ["", ...many], routable: false },
      false,
    );
    expect(body.routeExamples).toHaveLength(MAX_ROUTE_EXAMPLES);
    expect(body.routeExamples?.[0]).toBe("Contoh 0");
    expect(body.routable).toBe(false);
  });

  test("the General pane asks for example prompts only while Auto can pick the agent", () => {
    const on = renderToStaticMarkup(
      <GeneralPane
        draft={{ ...emptyDraft(), routeExamples: ["Apa kebijakan cuti kita?"] }}
        onChange={() => undefined}
      />,
    );
    expect(on).toContain("Auto can pick this agent");
    expect(on).toContain("Example prompts");
    expect(on).toContain("Apa kebijakan cuti kita?");
    const off = renderToStaticMarkup(
      <GeneralPane draft={{ ...emptyDraft(), routable: false }} onChange={() => undefined} />,
    );
    expect(off).not.toContain("Example prompts");
  });
});
