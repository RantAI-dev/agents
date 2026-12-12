import { describe, expect, test } from "bun:test";
import type { AgentDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ModePicker } from "./ComposerContext";
import { turnTarget } from "./turnTarget";

const base = {
  selectedAgentId: null,
  defaultJustChatId: "just",
  defaultKnowledgeId: "kb",
  model: "nano",
  modelChosen: false,
};

describe("turn target", () => {
  test("Auto sends no agent and lets the routed agent keep its own model", () => {
    expect(turnTarget({ ...base, chatMode: "auto" })).toEqual({
      agentId: null,
      mode: null,
      routing: "auto",
      model: null,
    });
  });

  test("a model the person picked still applies in Auto", () => {
    expect(turnTarget({ ...base, chatMode: "auto", model: "prime", modelChosen: true }).model).toBe(
      "prime",
    );
  });

  test("a named agent always wins over Auto and is never routed", () => {
    expect(turnTarget({ ...base, chatMode: "auto", selectedAgentId: "legal" })).toEqual({
      agentId: "legal",
      mode: null,
      routing: null,
      model: null,
    });
  });

  test("a named agent runs on its own model until the person picks one", () => {
    const named = { ...base, chatMode: "auto" as const, selectedAgentId: "legal", model: "prime" };
    expect(turnTarget(named).model).toBeNull();
    expect(turnTarget({ ...named, modelChosen: true }).model).toBe("prime");
  });

  test("Just Chat and Knowledge Chat keep sending their default agents", () => {
    expect(turnTarget({ ...base, chatMode: "knowledge-chat" }).agentId).toBe("kb");
    expect(turnTarget({ ...base, chatMode: "just-chat" }).agentId).toBe("just");
    expect(turnTarget({ ...base, chatMode: "just-chat", defaultJustChatId: null })).toMatchObject({
      agentId: null,
      mode: "just-chat",
      routing: null,
    });
  });
});

describe("agent picker", () => {
  const picker = (chatMode: "auto" | "just-chat", open: boolean) =>
    renderToStaticMarkup(
      <ModePicker
        agents={[] as AgentDto[]}
        selectedAgentId={null}
        chatMode={chatMode}
        open={open}
        onOpenChange={() => undefined}
        onPickMode={() => undefined}
        onPickAgent={() => undefined}
      />,
    );

  test("shows Auto on the pill and as the first, checked item", () => {
    expect(picker("auto", false)).toContain("<span>Auto</span>");
    const menu = picker("auto", true);
    expect(menu.indexOf("Picks the best agent")).toBeLessThan(menu.indexOf("Just Chat"));
    expect(menu).toMatch(/aria-checked="true"[^>]*>.*?Auto/s);
  });

  test("Auto is unchecked when another mode is on", () => {
    expect(picker("just-chat", true)).toMatch(/aria-checked="false"[^>]*>.*?Auto/s);
  });
});
