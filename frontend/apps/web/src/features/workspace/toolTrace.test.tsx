import { describe, expect, test } from "bun:test";
import type { ChatStreamEvent } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi, sse } from "../../lib/testing";
import { ChatThreadView } from "./ChatThreadView";
import { ToolTrace } from "./ToolTrace";
import { type ChatThread, type Turn, emptyThread, threadReducer } from "./chatThread";
import { runChatTurn } from "./chatTurn";
import { type ToolCallTrace, applyToolEvent, toolLabel, traceSummary } from "./toolCalls";

const TURN: Turn = { userId: "u-1", assistantId: "a-1" };

const call = (callId: string, name: string): ChatStreamEvent => ({
  type: "tool_call",
  id: null,
  callId,
  name,
});
const result = (callId: string, over: Partial<ChatStreamEvent & { type: "tool_result" }> = {}) =>
  ({ type: "tool_result", id: null, callId, ...over }) as ChatStreamEvent;

function streamed(events: ChatStreamEvent[]): ChatThread {
  let state = threadReducer(emptyThread(), { type: "user-sent", turn: TURN, text: "Terms?" });
  for (const event of events)
    state = threadReducer(state, { type: "stream-event", turn: TURN, event });
  return state;
}

const answer = (s: ChatThread) => s.messages.find((m) => m.id === TURN.assistantId);

describe("tool trace reducer", () => {
  test("tool_call starts a running step; tool_result settles it with summary and time", () => {
    const running = streamed([call("c1", "kb_search")]);
    expect(answer(running)?.toolCalls).toEqual([
      { callId: "c1", name: "kb_search", status: "running" },
    ]);
    const done = streamed([
      call("c1", "kb_search"),
      result("c1", { name: "kb_search", summary: "4 passages", ok: true, elapsedMs: 180 }),
      call("c2", "kb_query_table"),
      result("c2", { ok: false, summary: "table not found", elapsedMs: 40 }),
    ]);
    expect(answer(done)?.toolCalls).toEqual([
      { callId: "c1", name: "kb_search", status: "ok", summary: "4 passages", elapsedMs: 180 },
      {
        callId: "c2",
        name: "kb_query_table",
        status: "error",
        summary: "table not found",
        elapsedMs: 40,
      },
    ]);
    // The user turn is untouched by tool events.
    expect(done.messages.find((m) => m.id === TURN.userId)?.toolCalls).toBeUndefined();
  });

  test("a duplicate call is ignored and a result without its call still lands", () => {
    const calls = applyToolEvent(applyToolEvent([], call("c1", "kb_read")), call("c1", "kb_read"));
    expect(calls).toHaveLength(1);
    expect(applyToolEvent([], result("c9", { name: "kb_outline", ok: true }))).toEqual([
      { callId: "c9", name: "kb_outline", status: "ok" },
    ]);
    const same: readonly ToolCallTrace[] = [];
    expect(applyToolEvent(same, { type: "heartbeat", id: null })).toBe(same);
  });

  test("a turn that ends mid-call leaves no step spinning", () => {
    const open = streamed([call("c1", "kb_read")]);
    const done = threadReducer(open, {
      type: "stream-event",
      turn: TURN,
      event: { type: "done", id: null, userMessageId: null, assistantMessageId: null },
    });
    expect(answer(done)?.toolCalls?.[0]?.status).toBe("stopped");
    const failed = threadReducer(open, {
      type: "stream-event",
      turn: TURN,
      event: { type: "failed", id: null, reason: "x" },
    });
    expect(answer(failed)?.toolCalls?.[0]?.status).toBe("stopped");
  });

  test("runChatTurn decodes tool frames off the wire into the answer", async () => {
    const { api } = mockApi((req) =>
      req.path.endsWith("/messages")
        ? sse([
            'event: delta\ndata: {"text":"Terms?"}\n\n',
            'event: tool_call\ndata: {"call_id":"c1","name":"kb_search"}\n\n',
            'event: tool_result\ndata: {"call_id":"c1","name":"kb_search","summary":"2 hits","ok":true,"elapsed_ms":95}\n\n',
            'event: delta\ndata: {"text":"Net 30."}\n\n',
            "event: done\ndata: {}\n\n",
          ])
        : json({}),
    );
    let state = emptyThread();
    await runChatTurn(
      api,
      { chatId: "chat-1", incognito: false, text: "Terms?", model: "auto" },
      (a) => {
        state = threadReducer(state, a);
      },
    );
    const reply = state.messages.find((m) => m.role === "assistant");
    expect(reply?.content).toBe("Net 30.");
    expect(reply?.toolCalls).toEqual([
      { callId: "c1", name: "kb_search", status: "ok", summary: "2 hits", elapsedMs: 95 },
    ]);
  });
});

describe("ToolTrace", () => {
  const calls: ToolCallTrace[] = [
    { callId: "c1", name: "kb_search", status: "ok", summary: "4 passages", elapsedMs: 180 },
    { callId: "c2", name: "kb_outline", status: "ok", elapsedMs: 60 },
    { callId: "c3", name: "kb_read", status: "error", summary: "section gone", elapsedMs: 180 },
  ];

  test("collapsed, the pill summarises calls and total time; expanded, each step", () => {
    const closed = renderToStaticMarkup(<ToolTrace calls={calls} />);
    expect(closed).toContain("Knowledge tools · 3 calls · 420ms");
    expect(closed).toContain('aria-expanded="false"');
    expect(closed).toContain("1 failed");
    expect(closed).not.toContain("Search knowledge");
    const open = renderToStaticMarkup(<ToolTrace calls={calls} defaultOpen />);
    for (const label of ["Search knowledge", "Inspect outline", "Read passage"]) {
      expect(open).toContain(label);
    }
    expect(open).toContain("4 passages");
    expect(open).toContain("tool-step--error");
    expect(open).toContain("180ms");
    expect(renderToStaticMarkup(<ToolTrace calls={[]} />)).toBe("");
  });

  test("while a step runs the pill pulses and names it", () => {
    const html = renderToStaticMarkup(
      <ToolTrace calls={[{ callId: "c1", name: "kb_query_table", status: "running" }]} />,
    );
    expect(html).toContain("is-running");
    expect(html).toContain("Query table…");
    expect(toolLabel("kb_list_documents")).toBe("List documents");
    expect(toolLabel("web.fetch_page")).toBe("Web fetch page");
    expect(traceSummary([{ callId: "x", name: "web_fetch", status: "ok", elapsedMs: 1500 }])).toBe(
      "Tools · 1 call · 1.5s",
    );
  });

  test("the chat thread renders the trace above the assistant answer", () => {
    const thread = streamed([call("c1", "kb_search"), result("c1", { ok: true, elapsedMs: 90 })]);
    const html = renderToStaticMarkup(<ChatThreadView thread={thread} />);
    expect(html).toContain("Knowledge tools · 1 call · 90ms");
    expect(html.indexOf("tool-trace")).toBeLessThan(html.indexOf("msg__status"));
  });
});
