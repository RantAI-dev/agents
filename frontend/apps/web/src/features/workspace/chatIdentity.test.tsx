// Which chat, agent and model a turn belongs to when the person moves faster than the server.
import { describe, expect, test } from "bun:test";
import type { AgentDto, ChatDetailDto, ChatSessionDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { ChatThreadView } from "./ChatThreadView";
import { ModePicker } from "./ComposerContext";
import {
  type ChatThread,
  type ThreadAction,
  emptyThread,
  threadFromDetail,
  threadReducer,
} from "./chatThread";
import { LEFT_CHAT, runChatTurn } from "./chatTurn";
import { agentModel } from "./useAgentModel";
import { ChatOpening, pendingChatId } from "./useRouteChat";

const CHAT: ChatSessionDto = {
  id: "0193b5c2-0000-7000-8000-0000000000d1",
  title: "Cuti",
  isIncognito: false,
  routingMode: "auto",
  createdAt: "2026-12-12T08:30:00.000Z",
  updatedAt: "2026-12-12T08:30:00.000Z",
  projectId: null,
  expiresAt: null,
};
const ANSWER = [
  'event: delta\ndata: {"kind":"message_delta","text":"hi"}\n\n',
  'event: delta\ndata: {"kind":"message_delta","text":"Answer"}\n\n',
  'event: done\ndata: {"kind":"run_completed"}\n\n',
];

/** Holds `POST /v1/chats` open until `release`, like a slow first send. */
function slowCreate() {
  let release = () => {};
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const server = mockApi(async (req) => {
    if (req.method === "POST" && req.path === "/v1/chats") {
      await gate;
      return json(CHAT, 201);
    }
    if (req.path.endsWith("/messages")) return sse(ANSWER);
    return errorEnvelope(404, "not_found", "Not found.");
  });
  return { ...server, release };
}

function thread(start = emptyThread()) {
  let state: ChatThread = start;
  return {
    dispatch: (action: ThreadAction) => {
      state = threadReducer(state, action);
    },
    current: () => state,
  };
}

const TURN = { chatId: null, incognito: false, text: "hi", model: "auto" };
const sentMessages = (seen: { path: string }[]) =>
  seen.filter((s) => s.path.endsWith("/messages")).length;

describe("a chat that is still being created", () => {
  test("does not take over the Incognito chat opened meanwhile, and is still asked", async () => {
    const { api, seen, release } = slowCreate();
    const t = thread();
    const controller = new AbortController();
    const left: boolean[] = [];
    const signals: (AbortSignal | undefined)[] = [];
    const watched: typeof api = {
      ...api,
      sendChatMessageStream: (id, body, onEvent, signal) => {
        signals.push(signal);
        return api.sendChatMessageStream(id, body, onEvent, signal);
      },
    };
    const run = runChatTurn(watched, TURN, t.dispatch, controller.signal, (_c, gone) =>
      left.push(gone),
    );
    controller.abort(LEFT_CHAT);
    t.dispatch({ type: "reset", incognito: true });
    release();
    await run;

    expect(t.current()).toEqual(emptyThread(true));
    expect(left).toEqual([true]);
    // With the aborted signal the request would be dropped before it reached the server.
    expect(signals).toEqual([undefined]);
    expect(sentMessages(seen)).toBe(1);
  });

  test("keeps its thread and address after Stop, and asks nothing", async () => {
    const { api, seen, release } = slowCreate();
    const t = thread();
    const controller = new AbortController();
    const left: boolean[] = [];
    const run = runChatTurn(api, TURN, t.dispatch, controller.signal, (_c, gone) =>
      left.push(gone),
    );
    controller.abort();
    release();
    await run;

    expect(t.current().chatId).toBe(CHAT.id);
    expect(t.current().streaming).toBe(false);
    expect(left).toEqual([false]);
    expect(sentMessages(seen)).toBe(0);
  });

  test("an old turn ending does not end the one running now", () => {
    const t = thread();
    t.dispatch({ type: "user-sent", turn: { userId: "u2", assistantId: "a2" }, text: "new" });
    t.dispatch({
      type: "stream-event",
      turn: { userId: "u1", assistantId: "a1" },
      event: { type: "done", id: null, userMessageId: null, assistantMessageId: null },
    });
    expect(t.current().streaming).toBe(true);
  });
});

describe("the chat on screen", () => {
  test("waits while the address names another chat", () => {
    const at = (routeChatId: string | null, threadChatId: string | null, onChatView = true) =>
      pendingChatId({ onChatView, routeChatId, threadChatId });
    expect(at("b", "a")).toBe("b");
    expect(at("b", null)).toBe("b");
    expect(at("a", "a")).toBeNull();
    expect(at(null, "a")).toBeNull();
    expect(at("b", "a", false)).toBeNull();
  });

  test("a chat that can't open says why and offers the way out", () => {
    const view = (missing: boolean) =>
      renderToStaticMarkup(
        <ChatOpening
          failure={{ reason: missing ? "failed" : "offline", missing }}
          onRetry={() => undefined}
          onNewChat={() => undefined}
        />,
      );
    expect(view(false)).toContain("Try again");
    expect(view(true)).toContain("This chat is gone");
    expect(view(true)).toContain("New chat");
  });

  test("a reopened answer still names its agent and offers switch", () => {
    const detail = {
      session: CHAT,
      messages: [
        { id: "m1", seq: 1, role: "user", content: "Cuti?", status: "active" },
        {
          id: "m2",
          seq: 2,
          role: "assistant",
          content: "12 hari.",
          status: "active",
          routedAgentId: "ag-hr",
          routedAgentName: "HR policy helper",
          routeStep: "decided",
        },
      ],
    } as unknown as ChatDetailDto;
    const opened = threadFromDetail(detail);
    const html = (t: ChatThread) =>
      renderToStaticMarkup(
        <ChatThreadView thread={t} agentName="Just Chat" onSwitchAgent={() => undefined} />,
      );
    expect(html(opened)).toContain("HR policy helper");
    expect(html(opened)).toContain(">switch</button>");
    // Switching asks again, which cannot happen until the running answer ends.
    expect(html({ ...opened, streaming: true })).not.toContain(">switch</button>");
  });
});

describe("the agent's model and version", () => {
  const agent = (over: Partial<AgentDto>) =>
    ({ id: "a", name: "Legal", modelId: "nano", publishedVersionId: "v1", ...over }) as AgentDto;

  test("the menu shows the published model, not an unpublished draft's", () => {
    expect(agentModel(agent({ publishedModelId: "prime" }))).toBe("prime");
    expect(agentModel(agent({ publishedModelId: "auto" }))).toBe("nano");
    expect(agentModel(null)).toBe("nano");
  });

  test("the picker leaves out agents that were never published", () => {
    const html = renderToStaticMarkup(
      <ModePicker
        agents={[agent({}), agent({ id: "b", name: "Half done", publishedVersionId: null })]}
        selectedAgentId={null}
        chatMode="auto"
        open
        onOpenChange={() => undefined}
        onPickMode={() => undefined}
        onPickAgent={() => undefined}
      />,
    );
    expect(html).toContain("Legal");
    expect(html).not.toContain("Half done");
  });
});
