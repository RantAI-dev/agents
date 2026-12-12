import { describe, expect, test } from "bun:test";
import type {
  AgentDto,
  ChatSessionDto,
  DesignSystemDto,
  KbDto,
  McpServerDto,
  PrismDto,
} from "@rantai/api-client";
import { PixelAgentTile } from "@rantai/ui";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { AttachModal } from "./AttachModal";
import { ChatThreadView } from "./ChatThreadView";
import { Composer } from "./Composer";
import { MessageActions } from "./MessageActions";
import { PlusMenu, type PlusMenuProps } from "./PlusMenu";
import { MAX_ATTACH_FILES, addAttachments, parseAttachments, withAttachments } from "./attachments";
import { type ContextCatalog, shortStamp } from "./chatContext";
import {
  type ChatThread,
  type ThreadAction,
  type ThreadMessage,
  emptyThread,
  threadReducer,
} from "./chatThread";
import { contextFields, runChatTurn } from "./chatTurn";
import { grownHeight, isUploadShortcut } from "./composerInput";
import { findPrismBlock } from "./openInPrism";
import { isNearBottom } from "./useStickToBottom";

const T = "2026-11-27T08:30:00.000Z";
const kb = (id: string, name: string, documentCount = 3): KbDto => ({
  id,
  name,
  description: "",
  documentCount,
  externalKbId: "",
  createdAt: T,
});
const prism = (id: string, title: string, kind: string): PrismDto => ({
  id,
  title,
  kind,
  latestVersion: 1,
  createdAt: T,
});
const CATALOG: ContextCatalog = {
  kbs: [kb("kb1", "Contracts", 12), kb("kb2", "HR policies", 1)],
  designSystems: [
    { id: "ds1", name: "Senja", designRulesMd: "", tokensJson: {}, createdAt: T, updatedAt: T },
  ] as DesignSystemDto[],
  mcpServers: [
    {
      id: "s1",
      name: "GitHub",
      endpointUrl: "https://mcp.example",
      credentialMode: "shared",
      isEnabled: true,
      createdAt: T,
      tools: [
        {
          id: "t1",
          toolName: "search_issues",
          description: "",
          approvalPolicy: "automatic",
          isDelegatedEnabled: true,
          pinnedParams: null,
          schemaSha256: "",
        },
        {
          id: "t2",
          toolName: "create_issue",
          description: "",
          approvalPolicy: "ask",
          isDelegatedEnabled: true,
          pinnedParams: null,
          schemaSha256: "",
        },
      ],
    },
  ] as McpServerDto[],
  prisms: [prism("p1", "Launch page", "html"), prism("p2", "Q3 review", "deck")],
};

function plus(over: Partial<PlusMenuProps> = {}): string {
  return renderToStaticMarkup(
    <PlusMenu
      incognito={false}
      catalog={CATALOG}
      loading={false}
      open
      onOpenChange={() => 0}
      onUpload={() => 0}
      kbIds={[]}
      onToggleKb={() => 0}
      designSystemId={null}
      onPickDesignSystem={() => 0}
      toolIds={[]}
      onToggleTool={() => 0}
      useMemory
      onToggleMemory={() => 0}
      {...over}
    />,
  );
}

describe("composer + menu", () => {
  test("lists Upload, Knowledge, Design system, Plugins and Memory, and nothing else", () => {
    const html = plus();
    for (const label of [
      "Upload or add files",
      "Knowledge",
      "Design system",
      "Plugins",
      "Memory",
    ]) {
      expect(html).toContain(`<span>${label}</span>`);
    }
    for (const absent of ["Devices", "Research", "Google Drive"])
      expect(html).not.toContain(absent);
    expect(html).toContain("Ctrl+U");
    // Plugins shows the available tool count quietly until some are picked.
    expect(html).toContain('class="plus__count is-quiet">2</span>');
    expect(html).toMatch(/role="menuitemcheckbox"[^>]*aria-checked="true"[^>]*>.*Memory/);
  });

  test("Knowledge and Memory are locked off in Incognito, with a quiet note", () => {
    const html = plus({ incognito: true, useMemory: true });
    expect(html).toContain("Off in Incognito");
    expect(html).toContain("Never used in Incognito");
    expect(html.match(/aria-disabled="true"/g)).toHaveLength(2);
    expect(html).not.toMatch(/aria-checked="true"[^>]*>.*Memory/);
  });

  test("submenus list knowledge bases, design systems and MCP tools with checks", () => {
    const k = plus({ defaultSub: "knowledge", kbIds: ["kb2"] });
    expect(k).toContain('aria-label="Knowledge"');
    expect(k).toContain("Contracts");
    expect(k).toContain("12 docs");
    expect(k).toMatch(/aria-checked="true"[^>]*>.*HR policies/);

    const d = plus({ defaultSub: "design", designSystemId: "ds1" });
    expect(d).toMatch(/role="menuitemradio"[^>]*aria-checked="false"[^>]*>.*None/);
    expect(d).toMatch(/role="menuitemradio"[^>]*aria-checked="true"[^>]*>.*Senja/);

    const p = plus({ defaultSub: "plugins", toolIds: ["t1"] });
    expect(p).toContain("search_issues");
    expect(p).toContain("create_issue");
    expect(p).toContain('class="plus__count">1</span>');
  });
});

describe("add context modal", () => {
  const modal = (over: Partial<Parameters<typeof AttachModal>[0]> = {}) =>
    renderToStaticMarkup(
      <AttachModal
        open
        onClose={() => 0}
        incognito={false}
        catalog={CATALOG}
        loading={false}
        files={[]}
        prismIds={[]}
        kbIds={[]}
        onAttach={() => 0}
        {...over}
      />,
    );

  test("has All | Prisms | Knowledge | Upload sources and no Google Drive", () => {
    const html = modal();
    const tabs = [...html.matchAll(/role="tab"[^>]*>(?:<svg.*?<\/svg>)?([A-Za-z]+)/g)].map(
      (m) => m[1],
    );
    expect(tabs).toEqual(["All", "Prisms", "Knowledge", "Upload"]);
    expect(html).not.toContain("Google Drive");
    expect(html).toContain("Drop files here or");
    expect(html).toContain("browse from computer");
    expect(html).toContain("multiple");
    expect(html).toContain(`${MAX_ATTACH_FILES} files · 15 MB each`);
    expect(html).toContain("Images, PDF, DOCX, XLSX, PPTX &amp; code/text · up to 15 MB");
    expect(html).toContain('accept=".png,.jpg,.jpeg,.webp,.gif,.pdf,.docx,.xlsx,.pptx,');
  });

  test("rows carry kind pills and mono stamps; the action bar counts the selection", () => {
    const html = modal({ prismIds: ["p2"], kbIds: ["kb1"] });
    expect(html).toContain('class="attach-row__kind">HTML</span>');
    expect(html).toContain('class="attach-row__kind">Deck</span>');
    expect(html).toContain('class="attach-row__kind">KB · 12 docs</span>');
    expect(html).toContain('class="attach-row__kind">KB · 1 doc</span>');
    expect(html).toContain(`class="attach-row__meta">${shortStamp(T)}</span>`);
    expect(html).toContain("2 selected");
    expect(html).toContain("Attach to chat");
    expect(html.match(/attach-row is-on/g)).toHaveLength(2);
  });

  test("Incognito keeps knowledge out of the modal", () => {
    const html = modal({ incognito: true, kbIds: ["kb1"] });
    expect(html).toContain("Knowledge is off in Incognito");
    expect(html).not.toContain("KB · 12 docs");
    expect(html).toContain("0 selected");
  });
});

describe("multi-file attachments", () => {
  const file = (name: string, text = "x") => ({ name, size: text.length, text: async () => text });

  test("adds up to five files, replaces same-name files, and reports rejects", async () => {
    const six = ["a", "b", "c", "d", "e", "f"].map((n) => file(`${n}.md`));
    const r = await addAttachments([], [...six, file("bad.pdf")]);
    expect(r.files.map((f) => f.name)).toEqual(["a.md", "b.md", "c.md", "d.md", "e.md"]);
    expect(r.errors).toHaveLength(2);
    const again = await addAttachments(r.files, [file("a.md", "new")]);
    expect(again.files).toHaveLength(5);
    expect(again.files[0]?.text).toBe("new");
  });

  test("several files round-trip through the sent message and parse back out", () => {
    const files = [
      { name: "q3.csv", size: 7, text: "a,b\n1,2" },
      { name: "notes.md", size: 12, text: "```js\nx\n```" },
      { name: "empty.txt", size: 0, text: "" },
    ];
    const sent = withAttachments("Compare these", files);
    const parsed = parseAttachments(sent);
    expect(parsed.prompt).toBe("Compare these");
    expect(parsed.files.map((f) => [f.name, f.lang, f.text])).toEqual([
      ["q3.csv", "csv", "a,b\n1,2"],
      ["notes.md", "markdown", "```js\nx\n```"],
      ["empty.txt", "text", ""],
    ]);
    expect(parseAttachments("Attached file: nope")).toEqual({
      files: [],
      prompt: "Attached file: nope",
    });
  });

  test("user turns show attached files as cards, never raw fences", () => {
    const content = withAttachments("Summarize", [{ name: "q3.csv", size: 7, text: "a,b\n1,2" }]);
    const html = renderToStaticMarkup(
      <ChatThreadView
        thread={{
          ...emptyThread(),
          messages: [{ id: "u1", role: "user", content, status: "done" }],
        }}
        onEdit={() => 0}
      />,
    );
    expect(html).toContain('class="msg-file__name">q3.csv</span>');
    expect(html).toContain("CSV · 7 B");
    expect(html).toContain('<div class="msg__body">Summarize</div>');
    expect(html).not.toContain("```");
    expect(html).toContain('aria-label="Copy prompt"');
    expect(html).toContain('aria-label="Edit prompt"');
  });
});

const user: ThreadMessage = { id: "u1", role: "user", content: "hi", status: "done" };
const thread = (messages: ThreadMessage[], over: Partial<ChatThread> = {}): ChatThread => ({
  ...emptyThread(),
  messages,
  ...over,
});

describe("stop generating", () => {
  test("while busy, Send becomes an active Stop button", () => {
    let stopped = 0;
    const html = renderToStaticMarkup(
      <Composer
        incognito={false}
        firstName="Ana"
        model="auto"
        onModelChange={() => 0}
        busy
        docked
        onStop={() => {
          stopped += 1;
        }}
      />,
    );
    expect(html).toContain('aria-label="Stop generating"');
    expect(html).not.toContain('aria-label="Send"');
    expect(stopped).toBe(0);
  });

  test("a stop keeps the partial answer, ends streaming, and shows no error", () => {
    const turn = { userId: "u1", assistantId: "a1" };
    const live = thread(
      [user, { id: "a1", role: "assistant", content: "Partial", status: "streaming" }],
      { streaming: true },
    );
    const next = threadReducer(live, { type: "stopped", turn });
    expect(next.streaming).toBe(false);
    expect(next.error).toBeNull();
    expect(next.messages[1]).toMatchObject({ content: "Partial", status: "done" });

    const empty = thread(
      [user, { id: "a1", role: "assistant", content: "", status: "streaming" }],
      { streaming: true },
    );
    expect(threadReducer(empty, { type: "stopped", turn }).messages.map((m) => m.id)).toEqual([
      "u1",
    ]);
    // A stop for a turn that is no longer in the thread changes nothing.
    const other = thread([user], { streaming: true });
    expect(threadReducer(other, { type: "stopped", turn })).toBe(other);
  });

  test("aborting a live stream dispatches a quiet stop that keeps streamed text", async () => {
    const controller = new AbortController();
    const enc = new TextEncoder();
    const chat: ChatSessionDto = {
      id: "c1",
      title: "x",
      isIncognito: false,
      routingMode: "fixed",
      createdAt: T,
      updatedAt: T,
      projectId: null,
      expiresAt: null,
    };
    const { api } = mockApi((req) => {
      if (req.path === "/v1/chats") return json(chat, 201);
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          c.enqueue(enc.encode('event: delta\ndata: {"kind":"message_delta","text":"hi"}\n\n'));
          c.enqueue(
            enc.encode('event: delta\ndata: {"kind":"message_delta","text":"Half an"}\n\n'),
          );
          controller.signal.addEventListener("abort", () =>
            c.error(new DOMException("Aborted", "AbortError")),
          );
        },
      });
      return new Response(body, { headers: { "Content-Type": "text/event-stream" } });
    });
    let state = emptyThread();
    const actions: ThreadAction["type"][] = [];
    const dispatch = (a: ThreadAction) => {
      actions.push(a.type);
      state = threadReducer(state, a);
      const last = state.messages[state.messages.length - 1];
      if (last?.content === "Half an") controller.abort();
    };
    await runChatTurn(
      api,
      { chatId: null, incognito: false, text: "hi", model: "auto" },
      dispatch,
      controller.signal,
    );
    expect(actions.at(-1)).toBe("stopped");
    expect(state.streaming).toBe(false);
    expect(state.error).toBeNull();
    expect(state.messages.map((m) => [m.role, m.content, m.status])).toEqual([
      ["user", "hi", "done"],
      ["assistant", "Half an", "done"],
    ]);
  });
});

describe("stop on a stream that ignores the abort", () => {
  test("Stop lands at once and later chunks are dropped", async () => {
    const controller = new AbortController();
    const enc = new TextEncoder();
    let push: (text: string) => void = () => undefined;
    const { api } = mockApi(() => {
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          push = (text) =>
            c.enqueue(
              enc.encode(
                `event: delta\ndata: ${JSON.stringify({ kind: "message_delta", text })}\n\n`,
              ),
            );
          push("hi");
          push("Half");
        },
      });
      return new Response(body, { headers: { "Content-Type": "text/event-stream" } });
    });
    let state = emptyThread();
    const dispatch = (a: ThreadAction) => {
      state = threadReducer(state, a);
    };
    void runChatTurn(
      api,
      { chatId: "c1", incognito: false, text: "hi", model: "auto" },
      dispatch,
      controller.signal,
    );
    for (let i = 0; i < 20 && state.messages[1]?.content !== "Half"; i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    controller.abort();
    expect(state.streaming).toBe(false);
    push(" more");
    await new Promise((r) => setTimeout(r, 20));
    expect(state.messages[1]).toMatchObject({ content: "Half", status: "done" });
    expect(state.error).toBeNull();
  });
});

describe("context forwarding", () => {
  test("PostMessageRequest carries designSystemId, prismIds, toolIds, kbIds and useMemory", async () => {
    const { api, seen } = mockApi((req) =>
      req.path === "/v1/chats"
        ? json({ id: "c1", title: "", isIncognito: false, createdAt: T, updatedAt: T }, 201)
        : new Response('event: done\ndata: {"kind":"run_completed"}\n\n', {
            headers: { "Content-Type": "text/event-stream" },
          }),
    );
    await runChatTurn(
      api,
      {
        chatId: null,
        incognito: false,
        text: "Build it",
        model: "auto",
        kbIds: ["kb1"],
        prismIds: ["p1"],
        toolIds: ["t1"],
        designSystemId: "ds1",
        useMemory: false,
      },
      () => undefined,
    );
    expect(seen[1]?.body).toMatchObject({
      content: "Build it",
      model: null,
      kbIds: ["kb1"],
      prismIds: ["p1"],
      toolIds: ["t1"],
      designSystemId: "ds1",
      useMemory: false,
    });
  });

  test("Incognito never sends knowledge or memory; empty lists are omitted", () => {
    expect(
      contextFields({
        chatId: null,
        incognito: true,
        text: "x",
        model: "auto",
        kbIds: ["kb1"],
        prismIds: [],
        useMemory: true,
      }),
    ).toEqual({ useMemory: false });
    expect(contextFields({ chatId: null, incognito: false, text: "x", model: "auto" })).toEqual({});
  });
});

describe("opening questions", () => {
  const agent = (openingQuestions: string[]): AgentDto => ({
    id: "ag1",
    name: "Contract reviewer",
    description: "",
    intendedPurpose: "",
    riskTier: "low",
    systemPrompt: "",
    modelId: "auto",
    openingQuestions,
    citeSources: false,
    onlyFromSources: false,
    memoryEnabled: true,
    answerLength: "balanced",
    refusedTopics: "",
    status: "published",
    kbIds: [],
    toolIds: [],
    version: 1,
    createdAt: T,
  });
  const home = (a: AgentDto) =>
    renderToStaticMarkup(
      <Composer
        incognito={false}
        firstName="Ana"
        model="auto"
        onModelChange={() => 0}
        agents={[a]}
        selectedAgentId="ag1"
      />,
    );

  test("home composer stays clean without suggestion chips even when an agent defines opening questions", () => {
    const html = home(agent(["Review this NDA", "Flag risky clauses"]));
    expect(html).not.toContain('class="sugg"');
    expect(html).not.toContain("Start a task");
    expect(html).not.toContain("Review this NDA");
  });
});

describe("thread polish", () => {
  const streaming = thread(
    [user, { id: "a1", role: "assistant", content: "", status: "streaming" }],
    { streaming: true },
  );

  test("before the first token a calm status replaces the caret", () => {
    const plain = renderToStaticMarkup(<ChatThreadView thread={streaming} />);
    expect(plain).toContain("Thinking…");
    expect(plain).not.toContain("msg__caret");
    const kbOn = renderToStaticMarkup(<ChatThreadView thread={streaming} knowledgeActive />);
    expect(kbOn).toContain("Searching knowledge…");
  });

  test("Answered by uses the agent's glyph, and the spy in Incognito", () => {
    const tile = (glyph: "globe" | "spy") =>
      renderToStaticMarkup(<PixelAgentTile glyph={glyph} size="sm" />);
    const done = thread([user, { id: "a1", role: "assistant", content: "ok", status: "done" }]);
    expect(renderToStaticMarkup(<ChatThreadView thread={done} agentGlyph="globe" />)).toContain(
      tile("globe"),
    );
    const incog = renderToStaticMarkup(
      <ChatThreadView thread={{ ...done, incognito: true }} agentGlyph="globe" />,
    );
    expect(incog).toContain(tile("spy"));
    expect(incog).toContain("Incognito · not saved");
  });

  test("the header bar shows the title and project badge", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread([user])} chatTitle="NDA review" projectName="Legal" />,
    );
    expect(html).toContain(
      '<header class="thread__head"><h2 class="thread__title">NDA review</h2>',
    );
    expect(html).toContain('aria-label="Project: Legal"');
    expect(renderToStaticMarkup(<ChatThreadView thread={thread([user])} />)).not.toContain(
      "thread__head",
    );
  });

  test("Open in Prism appears only for html, svg or mermaid blocks with a handler", () => {
    const md = "Here:\n\n```svg\n<svg/>\n```\n";
    expect(findPrismBlock(md)).toEqual({ kind: "svg", body: "<svg/>\n" });
    expect(findPrismBlock("```mermaid\nflowchart LR\n  A-->B\n```")?.kind).toBe("mermaid");
    expect(findPrismBlock("```ts\nconst x = 1;\n```")).toBeNull();
    const withBlock = renderToStaticMarkup(
      <MessageActions markdown={md} onSaveAsPrism={() => 0} />,
    );
    expect(withBlock).toContain('aria-label="Open in Prism"');
    expect(renderToStaticMarkup(<MessageActions markdown={md} />)).not.toContain("Open in Prism");
    expect(
      renderToStaticMarkup(<MessageActions markdown="plain" onSaveAsPrism={() => 0} />),
    ).not.toContain("Open in Prism");
  });

  test("small input helpers: shortcut, auto-grow clamp and near-bottom", () => {
    const key = { ctrlKey: false, metaKey: false, altKey: false, shiftKey: false };
    expect(isUploadShortcut({ ...key, key: "u", ctrlKey: true })).toBe(true);
    expect(isUploadShortcut({ ...key, key: "U", metaKey: true })).toBe(true);
    expect(isUploadShortcut({ ...key, key: "u" })).toBe(false);
    expect(isUploadShortcut({ ...key, key: "u", ctrlKey: true, shiftKey: true })).toBe(false);
    expect(grownHeight(10)).toBe(48);
    expect(grownHeight(120)).toBe(120);
    expect(grownHeight(900)).toBe(200);
    expect(isNearBottom({ scrollTop: 900, scrollHeight: 1500, clientHeight: 560 })).toBe(true);
    expect(isNearBottom({ scrollTop: 200, scrollHeight: 1500, clientHeight: 560 })).toBe(false);
  });
});
