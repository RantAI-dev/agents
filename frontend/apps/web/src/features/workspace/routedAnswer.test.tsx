import { describe, expect, test } from "bun:test";
import { decodeChatFrame } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatThreadView } from "./ChatThreadView";
import { type ChatThread, type ThreadAction, emptyThread, threadReducer } from "./chatThread";

const TURN = { userId: "u1", assistantId: "a1" };

function routed(step: string): ChatThread {
  const actions: ThreadAction[] = [
    { type: "user-sent", turn: TURN, text: "Apa kebijakan cuti kita?" },
    {
      type: "stream-event",
      turn: TURN,
      event: {
        type: "route",
        id: "r:1",
        agentId: "ag-hr",
        agentName: "HR policy helper",
        step,
        alternateAgentId: null,
      },
    },
    {
      type: "stream-event",
      turn: TURN,
      event: { type: "delta", id: "r:2", text: "Apa kebijakan cuti kita?" },
    },
    {
      type: "stream-event",
      turn: TURN,
      event: { type: "delta", id: "r:3", text: "Cuti tahunan 12 hari." },
    },
    {
      type: "stream-event",
      turn: TURN,
      event: { type: "done", id: null, userMessageId: null, assistantMessageId: null },
    },
  ];
  return actions.reduce(threadReducer, emptyThread());
}

describe("routed answers", () => {
  test("decode the route frame, and drop one without an agent", () => {
    expect(
      decodeChatFrame({
        id: "run:1",
        event: "route",
        data: JSON.stringify({
          kind: "route",
          agent_id: "ag-hr",
          agent_name: "HR policy helper",
          step: "decided",
          alternate_agent_id: "ag-legal",
        }),
      }),
    ).toEqual({
      type: "route",
      id: "run:1",
      agentId: "ag-hr",
      agentName: "HR policy helper",
      step: "decided",
      alternateAgentId: "ag-legal",
    });
    expect(decodeChatFrame({ id: null, event: "route", data: "{}" })).toBeNull();
  });

  test("each answer names the agent Auto picked, with a switch once it has finished", () => {
    const t = routed("decided");
    expect(t.messages.find((m) => m.id === TURN.assistantId)?.answeredBy?.agentName).toBe(
      "HR policy helper",
    );
    const html = renderToStaticMarkup(
      <ChatThreadView thread={t} agentName="Just Chat" onSwitchAgent={() => undefined} />,
    );
    expect(html).toContain("HR policy helper");
    expect(html).not.toContain("Just Chat");
    expect(html).toContain(">switch</button>");
  });

  test("an agent the person named themselves offers no switch", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView thread={routed("named")} onSwitchAgent={() => undefined} />,
    );
    expect(html).toContain("HR policy helper");
    expect(html).not.toContain(">switch</button>");
  });
});
