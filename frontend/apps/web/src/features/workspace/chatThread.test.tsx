import { describe, expect, test } from "bun:test";
import type { ChatAttachmentDto, ChatSessionDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { ChatThreadView } from "./ChatThreadView";
import {
  type ChatThread,
  type ThreadAction,
  emptyThread,
  loadSidebar,
  threadFromDetail,
  threadReducer,
  withCreatedChat,
} from "./chatThread";
import { contextFields, runChatTurn, titleFrom } from "./chatTurn";
import { DEFAULT_CHAT_MODELS, MODEL_OPTIONS } from "./data";

/** A turn names its run, so it can be stopped or rejoined. */
const UUID_V7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const RUN = "0193b5c2-0000-7000-8000-0000000000f1";

function chat(over: Partial<ChatSessionDto> = {}): ChatSessionDto {
  return {
    id: "0193b5c2-0000-7000-8000-0000000000d1",
    title: "Summarize the NDA",
    isIncognito: false,
    routingMode: "fixed",
    createdAt: "2026-11-28T08:30:00.000Z",
    updatedAt: "2026-11-28T08:30:00.000Z",
    projectId: null,
    expiresAt: null,
    ...over,
  };
}

/** Backend shape: user echo delta, assistant delta(s) split across chunks, then `done`. */
const STREAM = [
  `id: ${RUN}:1\nevent: delta\ndata: {"kind":"message_delta","text":"Summarize the NDA"}\n\n`,
  `id: ${RUN}:2\nevent: delta\ndata: {"kind":"message_delta","text":"Echo: "}\n\nid: ${RUN}:3\nev`,
  'ent: delta\ndata: {"kind":"message_delta","text":"Summarize the NDA"}\n\n',
  'event: done\ndata: {"kind":"run_completed"}\n\n',
];

function recorder() {
  let state: ChatThread = emptyThread();
  const states: ChatThread[] = [];
  const dispatch = (action: ThreadAction) => {
    state = threadReducer(state, action);
    states.push(state);
  };
  return { dispatch, states, current: () => state };
}

function chatServer(
  created: ChatSessionDto,
  stream: () => Response = () => sse(STREAM, { "x-run-id": RUN }),
) {
  return mockApi((req) => {
    if (req.method === "POST" && req.path === "/v1/chats") return json(created, 201);
    if (req.method === "POST" && req.path.endsWith("/messages")) return stream();
    return errorEnvelope(404, "not_found", "Not found.");
  });
}

describe("live chat turn", () => {
  test("creates the chat, then streams assistant tokens live", async () => {
    const { api, seen } = chatServer(chat());
    const r = recorder();
    const createdChat = await runChatTurn(
      api,
      { chatId: null, incognito: false, text: "Summarize the NDA", model: "auto" },
      r.dispatch,
    );

    expect(createdChat?.id).toBe(chat().id);
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      "POST /v1/chats",
      `POST /v1/chats/${chat().id}/messages`,
    ]);
    expect(seen[0]?.body).toEqual({ title: "Summarize the NDA", isIncognito: false });
    expect(seen[1]?.body).toEqual({
      runId: expect.stringMatching(UUID_V7),
      content: "Summarize the NDA",
      model: null,
    });

    const partial = r.states.map((s) => s.messages.find((m) => m.role === "assistant")?.content);
    expect(partial).toContain("Echo: ");
    const done = r.current();
    expect(done.streaming).toBe(false);
    expect(done.chatId).toBe(chat().id);
    expect(done.messages.map((m) => [m.role, m.content, m.status])).toEqual([
      ["user", "Summarize the NDA", "done"],
      ["assistant", "Echo: Summarize the NDA", "done"],
    ]);
  });

  test("incognito chats are created incognito and never enter Recents", async () => {
    const incog = chat({ id: "0193b5c2-0000-7000-8000-0000000000e1", isIncognito: true });
    const { api, seen } = chatServer(incog);
    const r = recorder();
    const created = await runChatTurn(
      api,
      { chatId: null, incognito: true, text: "private question", model: "prime" },
      r.dispatch,
    );
    expect(seen[0]?.body).toEqual({ title: "private question", isIncognito: true });
    expect(seen[1]?.body).toEqual({
      runId: expect.stringMatching(UUID_V7),
      content: "private question",
      model: "prime",
    });
    expect(r.current().incognito).toBe(true);
    expect(created && withCreatedChat([], created)).toEqual([]);
    expect(withCreatedChat([], chat())).toEqual([{ id: chat().id, title: "Summarize the NDA" }]);

    const html = renderToStaticMarkup(<ChatThreadView thread={r.current()} />);
    expect(html).toContain("thread--incognito");
    expect(html).toContain('aria-label="Incognito conversation"');
  });

  test("a rejected send drops the empty assistant bubble and shows the error", async () => {
    const { api } = mockApi(() => errorEnvelope(401, "unauthenticated", "Sign in again."));
    const r = recorder();
    const created = await runChatTurn(
      api,
      { chatId: "c-1", incognito: false, text: "hi", model: "auto" },
      r.dispatch,
    );
    expect(created).toBeNull();
    expect(r.current().messages.map((m) => m.role)).toEqual(["user"]);
    expect(r.current().error).toBe("Sign in again.");
  });

  test("titles are one readable line", () => {
    expect(titleFrom("  first line\nsecond")).toBe("first line");
    expect(titleFrom("x".repeat(80))).toHaveLength(58);
  });
});

describe("sidebar hydration", () => {
  test("recents exclude incognito chats; projects come through", async () => {
    const { api } = mockApi((req) =>
      req.path.startsWith("/v1/chats")
        ? json({
            data: [chat(), chat({ id: "x", title: "secret", isIncognito: true })],
            nextCursor: null,
          })
        : json({
            data: [
              {
                id: "p1",
                name: "Vendor contracts",
                description: "",
                createdAt: "2026-11-28T08:30:00.000Z",
                updatedAt: "2026-11-28T08:30:00.000Z",
              },
            ],
            nextCursor: null,
          }),
    );
    const data = await loadSidebar(api);
    expect(data.recents).toEqual([{ id: chat().id, title: "Summarize the NDA" }]);
    expect(data.projects.map((p) => p.name)).toEqual(["Vendor contracts"]);
  });

  test("signed-out or offline sessions fall back to empty lists", async () => {
    const signedOut = mockApi(() => errorEnvelope(401, "unauthenticated", "Sign in."));
    expect(await loadSidebar(signedOut.api)).toEqual({ recents: [], projects: [] });
    const offline = mockApi(() => {
      throw new TypeError("offline");
    });
    expect(await loadSidebar(offline.api)).toEqual({ recents: [], projects: [] });
  });

  test("opening a chat rebuilds the thread in seq order", () => {
    const thread = threadFromDetail({
      session: chat(),
      messages: [
        {
          id: "m2",
          seq: 2,
          role: "assistant",
          content: "Echo: hi",
          excludeFromMemory: false,
          status: "active",
          createdAt: "2026-11-28T08:30:01.000Z",
        },
        {
          id: "m1",
          seq: 1,
          role: "user",
          content: "hi",
          excludeFromMemory: false,
          status: "active",
          createdAt: "2026-11-28T08:30:00.000Z",
        },
      ],
    });
    expect(thread.chatId).toBe(chat().id);
    expect(thread.messages.map((m) => m.role)).toEqual(["user", "assistant"]);
  });

  test("default chat modes always include Just Chat and Knowledge Chat, independent of LLM model", async () => {
    expect(DEFAULT_CHAT_MODELS.map((m) => m.id)).toEqual(["just-chat", "knowledge-chat"]);
    expect(MODEL_OPTIONS.map((m) => m.id)).toContain("prime");

    const { api, seen } = chatServer(chat());
    await runChatTurn(
      api,
      { chatId: null, incognito: false, text: "hi", model: "prime", mode: "knowledge-chat" },
      () => undefined,
    );
    expect(seen[1]?.body).toEqual({
      runId: expect.stringMatching(UUID_V7),
      content: "hi",
      model: "prime",
      mode: "knowledge-chat",
    });
  });
});

const PNG: ChatAttachmentDto = {
  id: "0193b5c2-0000-7000-8000-0000000000a1",
  filename: "whiteboard.png",
  mimeType: "image/png",
  kind: "image",
  byteSize: 182_000,
  pageCount: 0,
  visualPageCount: 0,
  contentUrl: "/v1/files/0193b5c2-0000-7000-8000-0000000000a1/content",
  createdAt: "2026-11-28T08:30:00.000Z",
};
const PDF: ChatAttachmentDto = {
  ...PNG,
  id: "0193b5c2-0000-7000-8000-0000000000a2",
  filename: "Scanned contract.pdf",
  mimeType: "application/pdf",
  kind: "pdf",
  pageCount: 12,
  visualPageCount: 2,
  contentUrl: "/v1/files/0193b5c2-0000-7000-8000-0000000000a2/content",
};

describe("multimodal turns", () => {
  test("attachment ids ride in PostMessageRequest, and are omitted when there are none", () => {
    const base = { chatId: null, incognito: false, text: "", model: "auto" };
    expect(contextFields({ ...base, attachments: [PNG, PDF] })).toEqual({
      attachmentIds: [PNG.id, PDF.id],
    });
    expect(contextFields({ ...base, attachmentIds: ["x"], attachments: [PNG] })).toEqual({
      attachmentIds: ["x"],
    });
    expect(contextFields({ ...base, attachments: [] })).toEqual({});
    // Incognito drops knowledge, never the files the user attached to this very turn.
    expect(contextFields({ ...base, incognito: true, attachments: [PNG] })).toEqual({
      attachmentIds: [PNG.id],
    });
  });

  test("a files-only first turn is titled after its first file", () => {
    expect(titleFrom("", [PDF, PNG])).toBe("Scanned contract.pdf");
    expect(titleFrom("  \n", [PNG])).toBe("whiteboard.png");
    expect(titleFrom("Compare these", [PNG])).toBe("Compare these");
    expect(titleFrom("")).toBe("");
    expect(titleFrom("", [{ filename: `${"x".repeat(70)}.pdf` }])).toHaveLength(58);
  });

  test("the user turn shows its files at once and keeps them after the server echo", async () => {
    const { api, seen } = chatServer(chat({ title: "whiteboard.png" }), () =>
      sse(
        [
          `id: ${RUN}:1\nevent: delta\ndata: {"kind":"message_delta","text":""}\n\n`,
          `id: ${RUN}:2\nevent: delta\ndata: {"kind":"message_delta","text":"A diagram."}\n\n`,
          'event: done\ndata: {"kind":"run_completed"}\n\n',
        ],
        { "x-run-id": RUN },
      ),
    );
    const r = recorder();
    await runChatTurn(
      api,
      { chatId: null, incognito: false, text: "", model: "auto", attachments: [PNG] },
      r.dispatch,
    );
    expect(seen[0]?.body).toEqual({ title: "whiteboard.png", isIncognito: false });
    expect(seen[1]?.body).toEqual({
      runId: expect.stringMatching(UUID_V7),
      content: "",
      model: null,
      attachmentIds: [PNG.id],
    });
    const optimistic = r.states[0]?.messages[0];
    expect(optimistic?.status).toBe("sending");
    expect(optimistic?.attachments).toEqual([PNG]);
    const [user, answer] = r.current().messages;
    expect(user?.attachments).toEqual([PNG]);
    expect(user?.content).toBe("");
    expect(answer?.content).toBe("A diagram.");
  });

  test("a turn without files carries no attachments key", () => {
    const next = threadReducer(emptyThread(), {
      type: "user-sent",
      turn: { userId: "u", assistantId: "a" },
      text: "hi",
      attachments: [],
    });
    expect(next.messages[0]).toEqual({ id: "u", role: "user", content: "hi", status: "sending" });
  });

  test("opening a chat hydrates each user turn's persisted attachments", () => {
    const at = "2026-11-28T08:30:00.000Z";
    const thread = threadFromDetail({
      session: chat(),
      messages: [
        {
          id: "m1",
          seq: 1,
          role: "user",
          content: "Read this",
          excludeFromMemory: false,
          status: "active",
          createdAt: at,
          attachments: [PDF, PNG],
        },
        {
          id: "m2",
          seq: 2,
          role: "assistant",
          content: "Done",
          excludeFromMemory: false,
          status: "active",
          createdAt: at,
          attachments: [],
        },
      ],
    });
    expect(thread.messages[0]?.attachments).toEqual([PDF, PNG]);
    expect(thread.messages[1]).not.toHaveProperty("attachments");
  });
});

test("reopening chat restores a Motion request without answer or retry controls", () => {
  const thread = threadFromDetail({
    session: chat(),
    messages: [
      {
        id: "proposal",
        seq: 1,
        role: "tool",
        motionPrismId: "film",
        content: "Preview edits from 1 selected note on v2.",
        status: "active",
        excludeFromMemory: true,
        createdAt: chat().createdAt,
      },
    ],
  });
  expect(thread.messages[0]?.motionPrismId).toBe("film");
  const html = renderToStaticMarkup(<ChatThreadView thread={thread} onRetry={() => {}} />);
  expect(html).toContain("Preview edits from 1 selected note on v2.");
  expect(html).not.toContain("Answered by");
  expect(html).not.toContain("Retry");
});

test("a proposal receipt belongs to one saved chat, only once", () => {
  const state = threadFromDetail({ session: chat(), messages: [] });
  const receipt = {
    type: "motion-preview",
    chatId: chat().id,
    id: "preview",
    prismId: "film",
    content: "Preview changes.",
  } as const;
  const next = threadReducer(state, receipt);
  expect(next.messages).toEqual([
    {
      role: "tool",
      id: "preview",
      content: "Preview changes.",
      motionPrismId: "film",
      status: "done",
    },
  ]);
  expect(threadReducer(next, receipt)).toBe(next);
  expect(threadReducer(state, { ...receipt, chatId: "other" })).toBe(state);
  const privateThread = { ...state, incognito: true };
  expect(threadReducer(privateThread, receipt)).toBe(privateThread);
});
