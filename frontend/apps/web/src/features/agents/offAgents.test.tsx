import { describe, expect, test } from "bun:test";
import type { AgentDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { mockApi } from "../../lib/testing";
import { AnsweredBy } from "../workspace/AnsweredBy";
import { ModePicker } from "../workspace/ComposerContext";
import { AgentsList } from "./AgentsList";
import { changed } from "./offAgentsStore";
import { type OffAgents, offSwitchFor } from "./useOffAgents";

const noop = () => undefined;

function agent(id: string, name: string, intendedPurpose = ""): AgentDto {
  return {
    id,
    name,
    description: `${name} helps.`,
    intendedPurpose,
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
    status: "published",
    publishedVersionId: `${id}-v1`,
    version: 1,
    createdAt: "2026-12-01T00:00:00.000Z",
  };
}

const JUST = agent("a-just", "Just Chat", "default:just-chat");
const KNOWLEDGE = agent("a-know", "Knowledge Chat", "default:knowledge-chat");
const DESK = agent("a-desk", "Support desk");
const AGENTS = [JUST, KNOWLEDGE, DESK];

function offAgents(ids: string[], failedId: string | null = null): OffAgents {
  return { isOff: (id) => ids.includes(id), set: noop, failedId };
}

describe("agents a person turned off", () => {
  test("the calls go to the person's own list", async () => {
    const { api, seen } = mockApi(() => new Response(null, { status: 204 }));
    await api.turnAgentOff(DESK.id);
    await api.turnAgentOn(DESK.id);
    expect(seen.map((r) => [r.method, r.path])).toEqual([
      ["PUT", "/v1/me/off-agents/a-desk"],
      ["DELETE", "/v1/me/off-agents/a-desk"],
    ]);
  });

  test("a change touches one agent and leaves the earlier list alone", () => {
    const before = new Set(["a-know"]);
    expect([...changed(before, "a-desk", true)]).toEqual(["a-know", "a-desk"]);
    expect([...changed(before, "a-know", false)]).toEqual([]);
    expect([...before]).toEqual(["a-know"]);
  });

  const list = (off?: OffAgents | null) =>
    renderToStaticMarkup(
      <AgentsList
        agents={{ kind: "ready", data: AGENTS }}
        onRetry={noop}
        onCreate={noop}
        onChat={noop}
        onEdit={noop}
        off={off}
      />,
    );

  test("the list has a switch for every agent but Just Chat, and no Chat on one that is off", () => {
    const html = list(offAgents([DESK.id]));
    expect(html.match(/role="switch"/g)).toHaveLength(2);
    expect(html).toContain("Always on");
    expect(html).toMatch(/aria-checked="false"[^>]*aria-label="Support desk on for me"/);
    expect(html).toMatch(/aria-checked="true"[^>]*aria-label="Knowledge Chat on for me"/);
    expect(html).not.toContain('aria-label="Chat with Support desk"');
    expect(html).toContain('aria-label="Chat with Knowledge Chat"');
  });

  test("without the person's choices there is no switch to show the wrong way round", () => {
    for (const html of [list(null), list()]) {
      expect(html).not.toContain('role="switch"');
      expect(html).toContain('aria-label="Chat with Support desk"');
    }
  });

  test("a change the server refused is said", () => {
    expect(list(offAgents([], DESK.id))).toContain("Support desk wasn&#x27;t changed. Try again.");
  });

  const picker = (selectedAgentId: string | null, locked = false) =>
    renderToStaticMarkup(
      <ModePicker
        agents={AGENTS}
        selectedAgentId={selectedAgentId}
        chatMode="auto"
        locked={locked}
        open
        onOpenChange={noop}
        onPickMode={noop}
        onPickAgent={noop}
        isOff={offAgents([DESK.id, KNOWLEDGE.id]).isOff}
        onManage={noop}
      />,
    );

  test("the agent menu leaves them out and links to the page that brings them back", () => {
    const html = picker(null);
    expect(html).toContain("Just Chat");
    expect(html).not.toContain("Knowledge Chat");
    expect(html).not.toContain("Support desk");
    expect(html).toContain("Manage my agents");
  });

  test("someone who cannot open the Agents page turns them on again from the menu", () => {
    const html = renderToStaticMarkup(
      <ModePicker
        agents={AGENTS}
        selectedAgentId={null}
        chatMode="auto"
        open
        onOpenChange={noop}
        onPickMode={noop}
        onPickAgent={noop}
        isOff={offAgents([DESK.id]).isOff}
        onTurnOn={noop}
      />,
    );
    expect(html).toMatch(/Support desk<\/span><small>Off for you. Turn on/);
    expect(html.match(/Off for you/g)).toHaveLength(1);
  });

  test("a chat that already runs on one still names it", () => {
    expect(picker(DESK.id, true)).toContain("Support desk");
  });

  test("an answer offers the switch, except for Just Chat", () => {
    const off = offAgents([DESK.id]);
    expect(offSwitchFor(off, JUST.id, JUST.id)).toEqual({});
    expect(offSwitchFor(null, DESK.id, JUST.id)).toEqual({});
    // Before the agents are loaded, Just Chat cannot be told apart.
    expect(offSwitchFor(off, JUST.id, undefined)).toEqual({});
    const html = renderToStaticMarkup(
      <AnsweredBy name="Support desk" glyph="mascot" {...offSwitchFor(off, DESK.id, JUST.id)} />,
    );
    expect(html).toContain("Off for you");
    expect(html).toContain('aria-expanded="false"');
  });
});
