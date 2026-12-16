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
import { EMPTY_REGISTRY, saveArtifact } from "./artifactSync";
import { MAX_ATTACH_FILES, addAttachments, parseAttachments, withAttachments } from "./attachments";
import { type ContextCatalog, shortStamp } from "./chatContext";
import {
  type ChatThread,
  type ThreadMessage,
  emptyThread,
  intentOf,
  threadFromDetail,
  threadReducer,
  turnPrismsEnabled,
} from "./chatThread";
import { contextFields, persistedMessageId, retryExtras, runChatTurn } from "./chatTurn";
import { grownHeight, isUploadShortcut } from "./composerInput";
import { findPrismBlock } from "./openInPrism";
import {
  allowsFenceAutoSave,
  completedArtifacts,
  replaceSaveChoice,
  resolveOpenAction,
  streamingArtifact,
  turnPrismIntent,
} from "./useChatArtifacts";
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
const mcpTool = (id: string, toolName: string, approvalPolicy: "automatic" | "ask") => ({
  id,
  toolName,
  description: "",
  approvalPolicy,
  isDelegatedEnabled: true,
  pinnedParams: null,
  schemaSha256: "",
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
      tools: [mcpTool("t1", "search_issues", "automatic"), mcpTool("t2", "create_issue", "ask")],
    },
  ] as McpServerDto[],
  prisms: [prism("p1", "Launch page", "html"), prism("p2", "Q3 review", "deck")],
};

const noop = () => 0;
const PLUS_BASE: PlusMenuProps = {
  incognito: false,
  catalog: CATALOG,
  loading: false,
  open: true,
  onOpenChange: noop,
  onUpload: noop,
  kbIds: [],
  onToggleKb: noop,
  designSystemId: null,
  onPickDesignSystem: noop,
  toolIds: [],
  onToggleTool: noop,
  useMemory: true,
  onToggleMemory: noop,
};
const plus = (over: Partial<PlusMenuProps> = {}) =>
  renderToStaticMarkup(<PlusMenu {...PLUS_BASE} {...over} />);

describe("composer + menu", () => {
  test("lists Upload, Knowledge, Design system, Plugins and Memory, and nothing else", () => {
    const html = plus();
    const labels = ["Upload or add files", "Knowledge", "Design system", "Plugins", "Memory"];
    for (const label of labels) expect(html).toContain(`<span>${label}</span>`);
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
    const html = view({
      thread: thread([{ id: "u1", role: "user", content, status: "done" }]),
      onEdit: () => 0,
    });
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
const view = (p: Parameters<typeof ChatThreadView>[0]) =>
  renderToStaticMarkup(<ChatThreadView {...p} />);
const composer = (p: Partial<Parameters<typeof Composer>[0]> = {}) =>
  renderToStaticMarkup(
    <Composer incognito={false} firstName="Ana" model="auto" onModelChange={() => 0} {...p} />,
  );

describe("stop generating", () => {
  test("while busy, Send becomes an active Stop button", () => {
    let stopped = 0;
    const html = composer({
      busy: true,
      docked: true,
      onStop: () => {
        stopped += 1;
      },
    });
    expect(html).toContain('aria-label="Stop generating"');
    expect(html).not.toContain('aria-label="Send"');
    expect(stopped).toBe(0);
  });

  test("once pressed, Stop waits for the server", () => {
    const html = composer({ busy: true, stopping: true, docked: true, onStop: () => undefined });
    expect(html).toMatch(/<button[^>]*aria-label="Stopping"[^>]*disabled/);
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

  test("PostMessageRequest forwards focusPrism and retryOf, and rejects client-local ids", () => {
    const uid = "01950000-0000-7000-8000-000000000010";
    expect(persistedMessageId(uid)).toBe(uid);
    expect(persistedMessageId("u-local-1")).toBeNull();
    expect(persistedMessageId(undefined)).toBeNull();

    const body = contextFields({
      chatId: "c1",
      incognito: false,
      text: "Update title",
      model: "auto",
      focusPrism: { prismId: "p9", version: 2 },
      retryOf: uid,
    });
    expect(body.focusPrism).toEqual({ prismId: "p9", version: 2 });
    expect(body.retryOf).toBe(uid);
  });

  test("A4: turnPrismsEnabled honors per-turn requestContext.prismsEnabled over global default", () => {
    const base = { excludeFromMemory: false, status: "active", createdAt: T };
    const page = `\`\`\`html\n<!doctype html><html><body><h1>Page</h1><p>${"x".repeat(200)}</p></body></html>\n\`\`\``;
    const uMsg = (id: string, seq: number, content: string, prismsEnabled: boolean) => ({
      ...base,
      id,
      seq,
      role: "user",
      content,
      requestContext: { prismRefs: [], prismsEnabled },
    });
    const detail = threadFromDetail({
      session: {
        id: "c1",
        title: "T",
        isIncognito: false,
        routingMode: "fixed",
        createdAt: T,
        updatedAt: T,
      },
      messages: [
        uMsg("u1", 1, "No prism please", false),
        { ...base, id: "a1", seq: 2, role: "assistant", content: page },
        uMsg("u2", 3, "With prism", true),
        { ...base, id: "a2", seq: 4, role: "assistant", content: page },
      ],
    });
    expect(turnPrismsEnabled(detail.messages, "a1", true)).toBe(false);
    expect(turnPrismsEnabled(detail.messages, "a2", false)).toBe(true);
    const msgs: ThreadMessage[] = [
      { ...user, id: "u3", prismsEnabled: false, prismIntent: { create: {} } },
      { id: "a3", role: "assistant", content: "", status: "done" },
    ];
    expect(turnPrismsEnabled(msgs, "a3", false)).toBe(true);
    const cards = renderToStaticMarkup(<ChatThreadView thread={detail} />).match(
      /class="art-card"/g,
    );
    expect(cards).toHaveLength(1);
  });

  test("what a button asked for goes out, and stays on the question for Retry", async () => {
    const uid = "01950000-0000-7000-8000-000000000042";
    const prismIntent = { edit: { prismId: "p1", version: 3 } };
    const sseBody = `event: done\ndata: {"user_message_id":"${uid}","assistant_message_id":"a"}\n\n`;
    const { api, seen } = mockApi(
      () => new Response(sseBody, { headers: { "Content-Type": "text/event-stream" } }),
    );
    let t = { ...emptyThread(false), chatId: "c1" };
    const turnIn = {
      chatId: "c1",
      incognito: false,
      text: "Fix it",
      model: "auto",
      prismIntent,
      prismsEnabled: false,
    };
    await runChatTurn(api, turnIn, (a) => {
      t = threadReducer(t, a) as typeof t;
    });
    expect(seen[0]?.body).toMatchObject({ content: "Fix it", prismIntent });
    expect(intentOf(t.messages, "Fix it")).toEqual(prismIntent);
    const asked = t.messages[0] as ThreadMessage;
    expect(asked.storedId).toBe(uid);
    const retried = retryExtras(t.messages, "Fix it", [], asked.storedId ?? asked.id, true);
    expect(retried).toMatchObject({ retryOf: uid, prismIntent, prismsEnabled: false });
    const ref = { prismId: "p1", version: 2 };
    const ctx = { prismIds: ["p1"], prismRefs: [ref], focusPrism: ref };
    const local: ThreadMessage = { ...user, id: "u-local-9", ...ctx, prismsEnabled: false };
    // Local-only retry (no persisted UUID) uses current Prisms preference, not stale local false.
    expect(retryExtras([local], "hi", [], "u-local-9", true)).toMatchObject({
      retryOf: null,
      ...ctx,
      prismsEnabled: true,
    });
    expect(retryExtras([local], "hi", [], "u-local-9")).not.toHaveProperty("prismsEnabled");
  });

  test("explicit fenced creation lifecycle honors create intent only, not edit intent", () => {
    const openFence = "```html\n<!doctype html><html><body><h1>Draft</h1>";
    const closedFence = `${openFence}</body></html>\n\`\`\``;
    const createIntent = { create: { kind: "html" as const } };
    const createMsgs: ThreadMessage[] = [
      { ...user, id: "u-c", prismsEnabled: false, prismIntent: createIntent },
      { id: "a-c", role: "assistant", content: closedFence, status: "done" },
    ];
    const editMsgs: ThreadMessage[] = [
      {
        ...user,
        id: "u-e",
        prismsEnabled: false,
        prismIntent: { edit: { prismId: "p1", version: 1 } },
      },
      { id: "a-e", role: "assistant", content: closedFence, status: "done" },
    ];
    const createOn = allowsFenceAutoSave(createMsgs, "a-c");
    const editOn = allowsFenceAutoSave(editMsgs, "a-e");
    expect(turnPrismIntent(createMsgs, "a-c")).toEqual(createIntent);
    expect([createOn, editOn]).toEqual([true, false]);
    expect(streamingArtifact(openFence, { fences: editOn })).toBeNull();
    expect(completedArtifacts("m1", closedFence, { fences: editOn })).toHaveLength(0);
    expect(streamingArtifact(openFence, { fences: createOn })?.kind).toBe("html");
    expect(completedArtifacts("m1", closedFence, { fences: createOn })).toHaveLength(1);
    expect(completedArtifacts("m1", `${closedFence}\n${closedFence}`, { fences: true })).toEqual(
      [],
    );
  });

  test("cut-off conflict replacement preserves keepIncomplete; reloaded saved fence replays saveChatPrism", async () => {
    const occ = {
      messageId: "m1",
      ordinal: 0,
      slug: "dash",
      bindingKey: "dash",
      prismId: "p1",
      version: 4,
      contentSha256: "abc",
      outcome: "saved",
    };
    const { api, seen } = mockApi(() => json({ prismId: "p1", occurrence: occ }));
    const choice = replaceSaveChoice(3, true);
    expect(choice).toEqual({ replace: 3, keepIncomplete: true });
    expect(replaceSaveChoice(3, false)).toEqual({ replace: 3 });
    const art = {
      slug: "dash",
      kind: "html" as const,
      title: "Dash",
      body: "<h1>Hi</h1>",
      streaming: false,
      origin: "tag" as const,
      language: null,
    };
    await saveArtifact(api, EMPTY_REGISTRY, "c1", "m1", 0, art, choice);
    expect(seen[0]?.body).toMatchObject({
      messageId: "m1",
      ordinal: 0,
      replaceNewer: true,
      expectedVersion: 3,
      keepIncomplete: true,
    });
    const fence = { ...art, slug: "fence-html-1", origin: "fence" as const };
    const saved = { prismId: "p1", version: 4 };
    const id = { kind: "html", slug: "fence-html-1", contentSha256: "abc" };
    expect(resolveOpenAction(saved, id, fence, "done", false, "cut-off")).toEqual({
      kind: "persist",
    });
    expect(resolveOpenAction(undefined, undefined, fence, "done", false, "cut-off")).toEqual({
      kind: "draft",
      unsaved: true,
    });
    const replayed = await saveArtifact(api, EMPTY_REGISTRY, "c1", "m1", 0, fence);
    expect(seen[1]?.path).toBe("/v1/chats/c1/prisms/save");
    expect(replayed.occurrence).toMatchObject(saved);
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
  const agent = (openingQuestions: string[]) =>
    ({ id: "ag1", name: "Contract reviewer", openingQuestions, createdAt: T }) as AgentDto;

  test("home composer stays clean without suggestion chips even when an agent defines opening questions", () => {
    const html = composer({
      agents: [agent(["Review this NDA", "Flag risky clauses"])],
      selectedAgentId: "ag1",
    });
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
    const plain = view({ thread: streaming });
    expect(plain).toContain("Thinking…");
    expect(plain).not.toContain("msg__caret");
    expect(view({ thread: streaming, knowledgeActive: true })).toContain("Searching knowledge…");
  });

  test("Answered by uses the agent's glyph, and the spy in Incognito", () => {
    const tile = (glyph: "globe" | "spy") =>
      renderToStaticMarkup(<PixelAgentTile glyph={glyph} size="sm" />);
    const done = thread([user, { id: "a1", role: "assistant", content: "ok", status: "done" }]);
    expect(view({ thread: done, agentGlyph: "globe" })).toContain(tile("globe"));
    const incog = view({ thread: { ...done, incognito: true }, agentGlyph: "globe" });
    expect(incog).toContain(tile("spy"));
    expect(incog).toContain("Incognito · not saved");
  });

  test("the header bar shows the title and project badge", () => {
    const html = view({ thread: thread([user]), chatTitle: "NDA review", projectName: "Legal" });
    expect(html).toContain(
      '<header class="thread__head"><h2 class="thread__title">NDA review</h2>',
    );
    expect(html).toContain('aria-label="Project: Legal"');
    expect(view({ thread: thread([user]) })).not.toContain("thread__head");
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
